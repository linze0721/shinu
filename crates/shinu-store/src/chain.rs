use crate::state;
use shinu_core::{Error, Result};
use uuid::Uuid;

/// Resolves a space by name or uuid within one project's namespace.
///
/// Scoping the lookup rather than filtering afterwards keeps project names
/// private: a miss in another project is indistinguishable from a missing row.
pub fn find<'a>(st: &'a state::State, name: &str, project: &str) -> Result<&'a state::Space> {
    let mine = || st.spaces.iter().filter(|space| space.project == project);
    if let Some(space) = mine().find(|space| space.name == name) {
        return Ok(space);
    }
    if let Ok(id) = Uuid::parse_str(name)
        && let Some(space) = mine().find(|space| space.id == id)
    {
        return Ok(space);
    }
    Err(Error::NotFound(name.to_owned()))
}

/// Minimum length for a checkpoint ID prefix.
pub const MIN_CKPT_PREFIX_LEN: usize = 8;

/// A validated checkpoint reference: either a full UUID or a canonical
/// lowercase hyphenated UUID prefix of at least 8 characters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CkptRef {
    Exact(Uuid),
    Prefix(String),
}

impl CkptRef {
    /// Parses either a full UUID or a lowercase hex prefix of at least 8 characters.
    ///
    /// Both raw lowercase hex prefixes (e.g. `01234567`, `0123456789ab`) and
    /// canonical lowercase hyphenated prefixes (e.g. `01234567-89ab`) are
    /// accepted and normalized into canonical hyphenated prefix form.
    pub fn parse(raw: &str) -> Result<Self> {
        if let Ok(id) = Uuid::parse_str(raw) {
            return Ok(Self::Exact(id));
        }
        if raw.len() < MIN_CKPT_PREFIX_LEN {
            return Err(Error::Invalid(format!(
                "invalid checkpoint id {raw:?}: expected a full UUID or a lowercase hex prefix of at least {MIN_CKPT_PREFIX_LEN} characters"
            )));
        }
        if raw.len() <= 32 && raw.bytes().all(is_lower_hex) {
            return Ok(Self::Prefix(hyphenate_hex_prefix(raw)));
        }
        if raw.len() < 36 && is_canonical_lower_uuid_prefix(raw) {
            return Ok(Self::Prefix(raw.to_owned()));
        }
        Err(Error::Invalid(format!(
            "invalid checkpoint id {raw:?}: expected a full UUID or a lowercase hex prefix of at least {MIN_CKPT_PREFIX_LEN} characters"
        )))
    }
}

fn is_lower_hex(byte: u8) -> bool {
    matches!(byte, b'0'..=b'9' | b'a'..=b'f')
}

fn is_canonical_lower_uuid_prefix(raw: &str) -> bool {
    raw.bytes().enumerate().all(|(index, byte)| {
        if matches!(index, 8 | 13 | 18 | 23) {
            byte == b'-'
        } else {
            is_lower_hex(byte)
        }
    })
}

fn hyphenate_hex_prefix(hex: &str) -> String {
    let mut out = String::with_capacity(hex.len() + 4);
    for (index, ch) in hex.chars().enumerate() {
        if matches!(index, 8 | 12 | 16 | 20) {
            out.push('-');
        }
        out.push(ch);
    }
    out
}

pub(crate) fn ambiguous_ckpt_error(raw: &str, matches: &[Uuid]) -> Error {
    const MAX_SHOWN: usize = 5;
    let mut ids = matches.iter().map(Uuid::to_string).collect::<Vec<_>>();
    ids.sort();
    let shown = if ids.len() > MAX_SHOWN {
        format!(
            "{} (and {} more)",
            ids[..MAX_SHOWN].join(", "),
            ids.len() - MAX_SHOWN
        )
    } else {
        ids.join(", ")
    };
    Error::Invalid(format!(
        "ambiguous checkpoint prefix {raw:?} matches multiple checkpoints ({shown}); provide a longer prefix"
    ))
}

/// Same project-scoped lookup rule for commits; see [`find`].
pub fn find_ckpt<'a>(st: &'a state::State, id: Uuid, project: &str) -> Result<&'a state::Ckpt> {
    st.ckpts
        .iter()
        .find(|ckpt| ckpt.id == id && ckpt.project == project)
        .ok_or_else(|| Error::NotFound(format!("checkpoint not found: {id}")))
}

/// Resolves a checkpoint by full UUID or lowercase hex prefix within one
/// project's namespace.
///
/// Project filtering happens before ID matching so checkpoints in other
/// projects remain invisible and return the same `NotFound` error as
/// nonexistent checkpoints.
pub fn find_ckpt_ref<'a>(
    st: &'a state::State,
    raw: &str,
    project: &str,
) -> Result<&'a state::Ckpt> {
    match CkptRef::parse(raw)? {
        CkptRef::Exact(id) => find_ckpt(st, id, project),
        CkptRef::Prefix(prefix) => {
            let matches = st
                .ckpts
                .iter()
                .filter(|ckpt| ckpt.project == project)
                .filter(|ckpt| ckpt.id.to_string().starts_with(&prefix))
                .collect::<Vec<_>>();
            match matches.as_slice() {
                [] => Err(Error::NotFound(format!("checkpoint not found: {raw}"))),
                [only] => Ok(only),
                many => {
                    let ids = many.iter().map(|ckpt| ckpt.id).collect::<Vec<_>>();
                    Err(ambiguous_ckpt_error(raw, &ids))
                }
            }
        }
    }
}

/// Returns the commits reachable from a space's head, newest first.
///
/// A malformed state file may contain a missing parent or a cycle; stopping at
/// either keeps inspection safe without inventing history.
pub fn log_chain<'a>(st: &'a state::State, space: &state::Space) -> Vec<&'a state::Ckpt> {
    let mut chain = Vec::new();
    let mut current = space.head;
    let mut seen = std::collections::HashSet::new();
    while let Some(id) = current {
        if !seen.insert(id) {
            break;
        }
        let Some(ckpt) = st.ckpts.iter().find(|ckpt| ckpt.id == id) else {
            break;
        };
        chain.push(ckpt);
        current = ckpt.parent;
    }
    chain
}
/// Returns every checkpoint archived for a space, newest first.
///
/// Unlike [`log_chain`], which follows the space's head backwards like `git
/// log`, this is the `git reflog` view: it includes checkpoints from branches
/// discarded by checkout. This is the only way to recover a state that checkout
/// discarded.
///
/// Persisted timestamps may only have second-level resolution, so the UUID is
/// used as a deterministic secondary sort key.
pub fn reflog_entries<'a>(st: &'a state::State, space: &state::Space) -> Vec<&'a state::Ckpt> {
    let mut entries = st
        .ckpts
        .iter()
        .filter(|ckpt| ckpt.space == space.id)
        .filter(|ckpt| ckpt.project == space.project)
        .collect::<Vec<_>>();
    entries.sort_by(|left, right| {
        right
            .created_at
            .cmp(&left.created_at)
            .then_with(|| right.id.cmp(&left.id))
    });
    entries
}

fn short_id(id: Uuid) -> String {
    let text = id.simple().to_string();
    text[..8].to_owned()
}

/// Returns the names or short ids that keep a commit reachable.
pub fn is_referenced(st: &state::State, ckpt: Uuid) -> Vec<String> {
    let mut references = Vec::new();
    for space in &st.spaces {
        // A space that both derives from a commit and still points its head at
        // it is one reason to refuse the delete, not two; naming it twice only
        // makes the error message look confused.
        if space.parent == Some(ckpt) || space.head == Some(ckpt) {
            references.push(space.name.clone());
        }
    }
    for template in &st.templates {
        if template.checkpoint == ckpt {
            references.push(template.name.clone());
        }
    }
    for other in &st.ckpts {
        if other.id != ckpt && (other.parent == Some(ckpt) || other.base == Some(ckpt)) {
            references.push(short_id(other.id));
        }
    }
    references
}

/// Returns the references that still need a commit's bytes: a space head, a
/// template, or a diff checkpoint's memory base. `parent` edges are lineage
/// only and are left out, so a detaching delete can clear them instead.
pub fn blocking_references(st: &state::State, ckpt: Uuid) -> Vec<String> {
    let mut references = Vec::new();
    for space in &st.spaces {
        if space.head == Some(ckpt) {
            references.push(space.name.clone());
        }
    }
    for template in &st.templates {
        if template.checkpoint == ckpt {
            references.push(template.name.clone());
        }
    }
    for other in &st.ckpts {
        if other.id != ckpt && other.base == Some(ckpt) {
            references.push(short_id(other.id));
        }
    }
    references
}

/// Clears every space and other checkpoint `parent` edge that points at a
/// commit and returns the detached names or short ids.
pub fn detach_children(st: &mut state::State, ckpt: Uuid) -> Vec<String> {
    let mut detached = Vec::new();
    for space in &mut st.spaces {
        if space.parent == Some(ckpt) {
            space.parent = None;
            detached.push(space.name.clone());
        }
    }
    for other in &mut st.ckpts {
        if other.id != ckpt && other.parent == Some(ckpt) {
            other.parent = None;
            detached.push(short_id(other.id));
        }
    }
    detached
}

#[cfg(test)]
mod chain_tests {
    use super::{
        CkptRef, blocking_references, detach_children, find_ckpt_ref, is_referenced, log_chain,
        reflog_entries,
    };
    use crate::state::{Ckpt, Space, State};
    use chrono::{TimeZone, Utc};
    use shinu_core::Error;
    use uuid::Uuid;

    fn id(value: u128) -> Uuid {
        Uuid::from_u128(value)
    }

    fn space(id: Uuid, name: &str, parent: Option<Uuid>, head: Option<Uuid>) -> Space {
        Space {
            id,
            name: name.to_owned(),
            project: "project".to_owned(),
            image: shinu_core::Image::Void,
            parent,
            head,
            vcpus: None,
            mem_mib: None,
            disk_mib: None,
            network: None,
            expires_at: None,

            created_at: Utc::now(),
            write_cap_mib: 0,
            stopped_reason: None,
            readiness: None,
        }
    }

    fn ckpt(id: Uuid, space: Uuid, parent: Option<Uuid>) -> Ckpt {
        Ckpt {
            id,
            space,
            project: "project".to_owned(),
            parent,
            auto: false,
            full: false,
            base: None,
            vcpus: None,
            mem_mib: None,
            disk_mib: None,
            snapshot_version: None,
            readiness: None,
            note: "note".to_owned(),
            created_at: Utc::now(),
        }
    }

    #[test]
    fn log_chain_returns_linear_history_newest_first() {
        let space_id = id(1);
        let first = id(2);
        let second = id(3);
        let third = id(4);
        let space = space(space_id, "linear", None, Some(third));
        let state = State {
            spaces: vec![space.clone()],
            ckpts: vec![
                ckpt(first, space_id, None),
                ckpt(second, space_id, Some(first)),
                ckpt(third, space_id, Some(second)),
            ],
            templates: Vec::new(),
        };

        let chain = log_chain(&state, &space);
        assert_eq!(
            chain.iter().map(|commit| commit.id).collect::<Vec<_>>(),
            vec![third, second, first]
        );
    }

    #[test]
    fn log_chain_follows_each_fork_independently() {
        let source_space = id(10);
        let first = id(11);
        let left = id(12);
        let right = id(13);
        let left_space = space(id(14), "left", None, Some(left));
        let right_space = space(id(15), "right", None, Some(right));
        let state = State {
            spaces: vec![left_space.clone(), right_space.clone()],
            ckpts: vec![
                ckpt(first, source_space, None),
                ckpt(left, source_space, Some(first)),
                ckpt(right, source_space, Some(first)),
            ],
            templates: Vec::new(),
        };

        assert_eq!(
            log_chain(&state, &left_space)
                .iter()
                .map(|commit| commit.id)
                .collect::<Vec<_>>(),
            vec![left, first]
        );
        assert_eq!(
            log_chain(&state, &right_space)
                .iter()
                .map(|commit| commit.id)
                .collect::<Vec<_>>(),
            vec![right, first]
        );
    }

    #[test]
    fn log_chain_stops_on_a_cycle() {
        let space_id = id(20);
        let first = id(21);
        let second = id(22);
        let space = space(space_id, "cyclic", None, Some(first));
        let state = State {
            spaces: vec![space.clone()],
            ckpts: vec![
                ckpt(first, space_id, Some(second)),
                ckpt(second, space_id, Some(first)),
            ],
            templates: Vec::new(),
        };

        let chain = log_chain(&state, &space);
        assert_eq!(
            chain.iter().map(|commit| commit.id).collect::<Vec<_>>(),
            vec![first, second]
        );
    }

    #[test]
    fn reflog_includes_discarded_commits_scopes_and_sorts_stably() {
        let space_id = id(40);
        let other_space_id = id(41);
        let first = id(42);
        let auto = id(43);
        let same_second = id(44);
        let foreign = id(45);
        let other_space = space(other_space_id, "other", None, None);
        let space = space(space_id, "web", None, Some(first));

        let mut first_checkpoint = ckpt(first, space_id, None);
        first_checkpoint.created_at = Utc
            .timestamp_opt(10, 0)
            .single()
            .expect("valid first timestamp");
        let mut auto_checkpoint = ckpt(auto, space_id, Some(first));
        auto_checkpoint.auto = true;
        auto_checkpoint.created_at = Utc
            .timestamp_opt(20, 0)
            .single()
            .expect("valid automatic timestamp");
        let mut same_second_checkpoint = ckpt(same_second, space_id, None);
        same_second_checkpoint.created_at = Utc
            .timestamp_opt(20, 0)
            .single()
            .expect("valid tie timestamp");

        let state = State {
            spaces: vec![space.clone(), other_space],
            ckpts: vec![
                auto_checkpoint,
                first_checkpoint,
                ckpt(foreign, other_space_id, None),
                same_second_checkpoint,
            ],
            templates: Vec::new(),
        };

        assert_eq!(
            log_chain(&state, &space)
                .iter()
                .map(|checkpoint| checkpoint.id)
                .collect::<Vec<_>>(),
            vec![first]
        );
        assert_eq!(
            reflog_entries(&state, &space)
                .iter()
                .map(|checkpoint| checkpoint.id)
                .collect::<Vec<_>>(),
            vec![same_second, auto, first]
        );
        assert!(
            reflog_entries(&state, &space)
                .iter()
                .any(|checkpoint| checkpoint.id == auto && checkpoint.auto)
        );
        assert!(
            reflog_entries(&state, &space)
                .iter()
                .all(|checkpoint| checkpoint.space == space_id)
        );
    }

    #[test]
    fn is_referenced_reports_space_and_commit_edges() {
        let target = id(0x1000_0000_0000_0000_0000_0000_0000_0001);
        let child = id(0x2000_0000_0000_0000_0000_0000_0000_0002);
        let state = State {
            spaces: vec![
                space(id(31), "derived", Some(target), None),
                space(id(32), "checked-out", None, Some(target)),
            ],
            ckpts: vec![ckpt(target, id(33), None), {
                let mut diff = ckpt(child, id(33), None);
                diff.base = Some(target);
                diff
            }],
            templates: vec![crate::state::Template {
                project: "project".to_owned(),
                name: "release".to_owned(),
                checkpoint: target,
                created_at: Utc::now(),
            }],
        };

        let references = is_referenced(&state, target);
        assert_eq!(references.len(), 4);
        assert!(references.contains(&"derived".to_owned()));
        assert!(references.contains(&"checked-out".to_owned()));
        assert!(references.contains(&"20000000".to_owned()));
        assert!(references.contains(&"release".to_owned()));
    }

    #[test]
    fn detach_splits_lineage_from_blocking_references() {
        let target = id(0x1000_0000_0000_0000_0000_0000_0000_0001);
        let child = id(0x2000_0000_0000_0000_0000_0000_0000_0002);
        let diff = id(0x3000_0000_0000_0000_0000_0000_0000_0003);
        let mut state = State {
            spaces: vec![
                space(id(41), "derived", Some(target), None),
                space(id(42), "checked-out", None, Some(target)),
            ],
            ckpts: vec![
                ckpt(target, id(43), None),
                ckpt(child, id(43), Some(target)),
                {
                    let mut entry = ckpt(diff, id(43), None);
                    entry.base = Some(target);
                    entry
                },
            ],
            templates: Vec::new(),
        };

        assert_eq!(
            blocking_references(&state, target),
            vec!["checked-out".to_owned(), "30000000".to_owned()]
        );
        assert_eq!(
            detach_children(&mut state, target),
            vec!["derived".to_owned(), "20000000".to_owned()]
        );
        assert_eq!(state.spaces[0].parent, None);
        assert_eq!(state.spaces[1].head, Some(target));
        assert_eq!(state.ckpts[1].parent, None);
        assert_eq!(state.ckpts[2].base, Some(target));
        assert_eq!(
            is_referenced(&state, target),
            vec!["checked-out".to_owned(), "30000000".to_owned()]
        );
    }

    #[test]
    fn ckpt_ref_parses_full_uuids_and_valid_prefixes() {
        let full = id(0x0123_4567_89ab_cdef_0123_4567_89ab_cdef);
        assert_eq!(
            CkptRef::parse(&full.to_string()).expect("full uuid"),
            CkptRef::Exact(full)
        );
        assert_eq!(
            CkptRef::parse("01234567").expect("8-char hex prefix"),
            CkptRef::Prefix("01234567".to_owned())
        );
        assert_eq!(
            CkptRef::parse("0123456789ab").expect("12-char hex prefix"),
            CkptRef::Prefix("01234567-89ab".to_owned())
        );
        assert_eq!(
            CkptRef::parse("01234567-89ab").expect("hyphenated prefix"),
            CkptRef::Prefix("01234567-89ab".to_owned())
        );

        for bad in [
            "",
            "0123456",
            "0123ABCD",
            "not-a-uuid",
            "01234567%",
            "01234567_",
            "0123-4567",
            "01234567--89",
            "01234567-89ab-cdef-0123-456789abcdef0",
        ] {
            assert!(
                matches!(CkptRef::parse(bad), Err(Error::Invalid(_))),
                "expected invalid checkpoint ref for {bad:?}"
            );
        }
    }

    #[test]
    fn find_ckpt_ref_handles_exact_prefix_ambiguity_and_project_isolation() {
        let first = id(0xabcd_ef01_1111_0000_0000_0000_0000_0001);
        let second = id(0xabcd_ef01_2222_0000_0000_0000_0000_0002);
        let unique = id(0xdead_beef_0000_0000_0000_0000_0000_0003);
        let foreign = id(0xfeed_face_0000_0000_0000_0000_0000_0004);
        let mut foreign_ckpt = ckpt(foreign, id(51), None);
        foreign_ckpt.project = "other".to_owned();

        let state = State {
            spaces: Vec::new(),
            ckpts: vec![
                ckpt(first, id(50), None),
                ckpt(second, id(50), None),
                ckpt(unique, id(50), None),
                foreign_ckpt,
            ],
            templates: Vec::new(),
        };

        // Full UUID exact match
        assert_eq!(
            find_ckpt_ref(&state, &unique.to_string(), "project")
                .expect("exact match")
                .id,
            unique
        );
        // Unique 8-char prefix
        assert_eq!(
            find_ckpt_ref(&state, "deadbeef", "project")
                .expect("unique prefix")
                .id,
            unique
        );
        // Ambiguous 8-char prefix reports ambiguity and asks for a longer prefix
        let err = find_ckpt_ref(&state, "abcdef01", "project").expect_err("ambiguous");
        match err {
            Error::Invalid(message) => {
                assert!(message.contains("ambiguous"), "unexpected: {message}");
                assert!(message.contains(&first.to_string()), "missing first id");
                assert!(message.contains(&second.to_string()), "missing second id");
                assert!(message.contains("longer prefix"), "missing hint");
            }
            other => panic!("expected Invalid error, got {other:?}"),
        }
        // Longer prefix resolves ambiguity (both pure hex and hyphenated)
        assert_eq!(
            find_ckpt_ref(&state, "abcdef011111", "project")
                .expect("disambiguated hex")
                .id,
            first
        );
        assert_eq!(
            find_ckpt_ref(&state, "abcdef01-2222", "project")
                .expect("disambiguated hyphenated")
                .id,
            second
        );
        // Cross-project prefix returns same NotFound as nonexistent prefix
        let foreign_err = find_ckpt_ref(&state, "feedface", "project").expect_err("foreign hidden");
        let missing_err = find_ckpt_ref(&state, "11112222", "project").expect_err("missing");
        assert!(matches!(foreign_err, Error::NotFound(_)));
        assert!(matches!(missing_err, Error::NotFound(_)));
        assert_eq!(
            foreign_err.to_string().replace("feedface", "<ref>"),
            missing_err.to_string().replace("11112222", "<ref>")
        );
    }
}
