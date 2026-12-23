use chrono::{DateTime, Utc};
use rusqlite::types::Type;
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};
use serde::{Deserialize, Serialize};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use uuid::Uuid;

use shinu_core::{Error, Image, ReadySpec, Result};

fn default_image() -> Image {
    Image::Void
}

/// Pre-project state files (before multi-tenancy) carried no project field;
/// their spaces belong to the implicit "default" project so existing tokens
/// minted for it keep seeing them after migration.
fn default_project() -> String {
    "default".to_string()
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Space {
    pub id: Uuid,
    pub name: String,
    #[serde(default = "default_project")]
    pub project: String,
    #[serde(default = "default_image")]
    pub image: Image,
    pub parent: Option<Uuid>,
    #[serde(default)]
    pub head: Option<Uuid>,
    #[serde(default)]
    pub vcpus: Option<u32>,
    #[serde(default)]
    pub mem_mib: Option<u32>,
    #[serde(default)]
    pub disk_mib: Option<u64>,
    #[serde(default)]
    pub network: Option<String>,
    #[serde(default)]
    pub expires_at: Option<DateTime<Utc>>,
    /// Zero means uncapped; existing rows migrate to zero.
    #[serde(default)]
    pub write_cap_mib: u64,
    #[serde(default)]
    pub stopped_reason: Option<String>,
    #[serde(default)]
    pub readiness: Option<ReadySpec>,
    pub created_at: DateTime<Utc>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Ckpt {
    pub id: Uuid,
    pub space: Uuid,
    #[serde(default = "default_project")]
    pub project: String,
    #[serde(default)]
    pub parent: Option<Uuid>,
    #[serde(default)]
    pub auto: bool,
    /// True when memory and vCPU state files accompany the disk image.
    #[serde(default)]
    pub full: bool,
    /// Memory state this checkpoint overlays; `None` means no memory base is required.
    #[serde(default)]
    pub base: Option<Uuid>,
    #[serde(default)]
    pub vcpus: Option<u32>,
    #[serde(default)]
    pub mem_mib: Option<u32>,
    #[serde(default)]
    pub disk_mib: Option<u64>,
    /// Firecracker snapshot data format version the memory state was captured
    /// with; `None` for disk-only checkpoints and for checkpoints written before
    /// this was recorded.
    #[serde(default)]
    pub snapshot_version: Option<String>,
    #[serde(default)]
    pub readiness: Option<ReadySpec>,
    pub note: String,
    pub created_at: DateTime<Utc>,
}

/// An immutable, project-scoped name for a checkpoint.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Template {
    pub project: String,
    pub name: String,
    pub checkpoint: Uuid,
    pub created_at: DateTime<Utc>,
}

/// Persistent lifecycle states for detached jobs.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum JobState {
    Starting,
    Running,
    Canceling,
    Exited,
    Canceled,
    Lost,
}

impl JobState {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Starting | Self::Running | Self::Canceling)
    }

    pub fn is_terminal(self) -> bool {
        !self.is_active()
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Canceling => "canceling",
            Self::Exited => "exited",
            Self::Canceled => "canceled",
            Self::Lost => "lost",
        }
    }
}

/// Durable metadata for one detached command. Log bytes are retained on the
/// host in the root jobs directory; this row stores only bounded accounting.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Job {
    pub id: Uuid,
    pub project: String,
    pub space: Uuid,
    pub command: Vec<String>,
    pub state: JobState,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    pub exit_code: Option<i32>,
    pub error: Option<String>,
    pub log_bytes: u64,
    pub log_truncated: bool,
}

/// One terminal outcome and its bounded combined-log accounting.
#[derive(Clone, Copy, Debug)]
pub struct JobCompletion<'a> {
    pub state: JobState,
    pub exit_code: Option<i32>,
    pub error: Option<&'a str>,
    pub log_bytes: u64,
    pub log_truncated: bool,
}

#[derive(Serialize, Deserialize, Clone, Default, Debug, PartialEq, Eq)]
pub struct State {
    pub spaces: Vec<Space>,
    pub ckpts: Vec<Ckpt>,
    #[serde(default)]
    pub templates: Vec<Template>,
}

const SCHEMA: &str = r#"
    CREATE TABLE IF NOT EXISTS spaces (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        project TEXT NOT NULL,
        image TEXT NOT NULL DEFAULT 'void',
        parent TEXT,
        head TEXT,
        vcpus INTEGER,
        mem_mib INTEGER,
        disk_mib INTEGER,
        network TEXT,
        expires_at TEXT,
        write_cap_mib INTEGER NOT NULL DEFAULT 0,
        stopped_reason TEXT,
        readiness TEXT,
        created_at TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS ckpts (
        id TEXT PRIMARY KEY,
        space TEXT NOT NULL,
        project TEXT NOT NULL,
        parent TEXT,
        auto INTEGER NOT NULL,
        note TEXT NOT NULL,
        created_at TEXT NOT NULL,
        full INTEGER NOT NULL DEFAULT 0,
        base TEXT,
        snapshot_version TEXT,
        vcpus INTEGER,
        mem_mib INTEGER,
        disk_mib INTEGER,
        readiness TEXT
    );
    CREATE TABLE IF NOT EXISTS templates (
        project TEXT NOT NULL,
        name TEXT NOT NULL,
        checkpoint TEXT NOT NULL,
        created_at TEXT NOT NULL,
        PRIMARY KEY (project, name)
    );
    CREATE TABLE IF NOT EXISTS jobs (
        id TEXT PRIMARY KEY,
        project TEXT NOT NULL,
        space TEXT NOT NULL,
        command TEXT NOT NULL,
        state TEXT NOT NULL,
        created_at TEXT NOT NULL,
        started_at TEXT,
        finished_at TEXT,
        exit_code INTEGER,
        error TEXT,
        log_bytes INTEGER NOT NULL DEFAULT 0,
        log_truncated INTEGER NOT NULL DEFAULT 0
    );
    CREATE TABLE IF NOT EXISTS projects (
        project TEXT PRIMARY KEY,
        max_spaces INTEGER,
        max_disk_mib INTEGER,
        max_running INTEGER,
        api_per_min INTEGER
    );
    CREATE TABLE IF NOT EXISTS usage_events (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        project TEXT NOT NULL,
        kind TEXT NOT NULL,
        space TEXT,
        amount INTEGER NOT NULL,
        "at" INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS users (
        id TEXT PRIMARY KEY,
        email TEXT NOT NULL UNIQUE,
        password_hash TEXT NOT NULL,
        created_at TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS memberships (
        user_id TEXT NOT NULL,
        project TEXT NOT NULL,
        role TEXT NOT NULL,
        created_at TEXT NOT NULL,
        PRIMARY KEY (user_id, project)
    );
    CREATE TABLE IF NOT EXISTS sessions (
        id TEXT PRIMARY KEY,
        user_id TEXT NOT NULL,
        created_at TEXT NOT NULL,
        expires_at TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS device_codes (
        device_code_hash TEXT PRIMARY KEY,
        user_code TEXT NOT NULL UNIQUE,
        status TEXT NOT NULL,
        user_id TEXT,
        project TEXT,
        created_at TEXT NOT NULL,
        expires_at TEXT NOT NULL,
        last_polled_at TEXT
    );
    CREATE TABLE IF NOT EXISTS cli_tokens (
        id TEXT PRIMARY KEY,
        user_id TEXT NOT NULL,
        project TEXT NOT NULL,
        access_token_hash TEXT NOT NULL UNIQUE,
        refresh_token_hash TEXT NOT NULL UNIQUE,
        access_expires_at TEXT NOT NULL,
        refresh_expires_at TEXT NOT NULL,
        created_at TEXT NOT NULL,
        revoked_at TEXT
    );
    CREATE INDEX IF NOT EXISTS spaces_project_name ON spaces(project, name);
    CREATE INDEX IF NOT EXISTS ckpts_project ON ckpts(project);
    CREATE INDEX IF NOT EXISTS ckpts_space ON ckpts(space);
    CREATE INDEX IF NOT EXISTS templates_project_checkpoint ON templates(project, checkpoint);
    CREATE INDEX IF NOT EXISTS jobs_project_created ON jobs(project, created_at DESC, id DESC);
    CREATE INDEX IF NOT EXISTS jobs_project_space_state ON jobs(project, space, state);
    CREATE INDEX IF NOT EXISTS jobs_project_state ON jobs(project, state);
    CREATE INDEX IF NOT EXISTS usage_events_project_at ON usage_events(project, "at");
    CREATE INDEX IF NOT EXISTS sessions_user ON sessions(user_id);
    CREATE INDEX IF NOT EXISTS memberships_project ON memberships(project);
    CREATE INDEX IF NOT EXISTS device_codes_expires ON device_codes(expires_at);
    CREATE INDEX IF NOT EXISTS cli_tokens_user ON cli_tokens(user_id);
    CREATE INDEX IF NOT EXISTS cli_tokens_access ON cli_tokens(access_token_hash);
    CREATE INDEX IF NOT EXISTS cli_tokens_refresh ON cli_tokens(refresh_token_hash);
"#;

fn migrate_space_columns(conn: &Connection) -> Result<()> {
    // SQLite has no IF NOT EXISTS for columns, so inspect before each ALTER.
    for (name, definition) in [
        ("image", "TEXT NOT NULL DEFAULT 'void'"),
        ("vcpus", "INTEGER"),
        ("mem_mib", "INTEGER"),
        ("disk_mib", "INTEGER"),
        ("network", "TEXT"),
        ("expires_at", "TEXT"),
        ("write_cap_mib", "INTEGER NOT NULL DEFAULT 0"),
        ("stopped_reason", "TEXT"),
        ("readiness", "TEXT"),
    ] {
        let present: i64 = conn.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('spaces') WHERE name = ?1",
            params![name],
            |row| row.get(0),
        )?;
        if present == 0 {
            conn.execute_batch(&format!(
                "ALTER TABLE spaces ADD COLUMN {name} {definition}"
            ))?;
        }
    }
    Ok(())
}

/// Validates the optional project-scoped segment name assigned to a space.
///
/// The value is copied into guest name-resolution files, so keeping the
/// alphabet narrow also keeps it safe at that trust boundary.
pub fn validate_network_name(network: Option<&str>) -> Result<()> {
    let Some(network) = network else {
        return Ok(());
    };
    if network.is_empty()
        || network.len() > 32
        || !network
            .bytes()
            .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-'))
    {
        return Err(Error::Invalid(
            "network name must be non-empty, at most 32 bytes, and contain only [a-z0-9-]".into(),
        ));
    }
    Ok(())
}

/// Validates an immutable project-scoped template name.
pub fn validate_template_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 64
        || !name
            .bytes()
            .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-'))
    {
        return Err(Error::Invalid(
            "template name must be non-empty, at most 64 bytes, and contain only [a-z0-9-]".into(),
        ));
    }
    Ok(())
}

fn migrate_ckpt_columns(conn: &Connection) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    for (name, definition) in [
        ("full", "INTEGER NOT NULL DEFAULT 0"),
        ("base", "TEXT"),
        ("snapshot_version", "TEXT"),
        ("vcpus", "INTEGER"),
        ("mem_mib", "INTEGER"),
        ("disk_mib", "INTEGER"),
        ("readiness", "TEXT"),
    ] {
        let present: i64 = tx.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('ckpts') WHERE name = ?1",
            params![name],
            |row| row.get(0),
        )?;
        if present == 0 {
            tx.execute_batch(&format!("ALTER TABLE ckpts ADD COLUMN {name} {definition}"))?;
            if matches!(name, "vcpus" | "mem_mib" | "disk_mib") {
                tx.execute_batch(&format!(
                    "UPDATE ckpts SET {name} = (SELECT {name} FROM spaces WHERE spaces.id = ckpts.space)"
                ))?;
            }
        }
    }
    tx.commit()?;
    Ok(())
}

fn init_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(SCHEMA)?;
    migrate_space_columns(conn)?;
    migrate_ckpt_columns(conn)?;
    // This index references a column that older databases may receive above;
    // creating it here keeps the ALTER and index creation ordered safely.
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS spaces_project_expires ON spaces(project, expires_at)",
    )?;
    Ok(())
}

/// Opens the per-root database and applies the settings needed by the
/// daemon's concurrent readers and serialized state transactions.
pub fn open(root: &Path) -> Result<Connection> {
    std::fs::create_dir_all(root)?;
    let path = root.join("shinu.db");
    let conn = Connection::open(&path)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")?;
    restrict_sqlite_sidecars(root)?;
    init_schema(&conn)?;
    // Schema writes can create -shm after the WAL pragma, so tighten
    // again rather than leaving a umask-mode sidecar behind.
    restrict_sqlite_sidecars(root)?;
    Ok(conn)
}

fn restrict_sqlite_sidecars(root: &Path) -> Result<()> {
    // WAL/SHM are created at umask mode and hold committed pages, so
    // 0600 on shinu.db is meaningless unless the sidecars match.
    for name in ["shinu.db-wal", "shinu.db-shm"] {
        if let Err(error) =
            std::fs::set_permissions(root.join(name), std::fs::Permissions::from_mode(0o600))
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(error.into());
        }
    }
    Ok(())
}

fn parse_uuid(value: String, column: usize) -> rusqlite::Result<Uuid> {
    Uuid::parse_str(&value).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(column, Type::Text, Box::new(error))
    })
}

fn parse_optional_uuid(value: Option<String>, column: usize) -> rusqlite::Result<Option<Uuid>> {
    value.map(|value| parse_uuid(value, column)).transpose()
}

fn parse_datetime(value: String, column: usize) -> rusqlite::Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(&value)
        .map(|value| value.with_timezone(&Utc))
        .map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(column, Type::Text, Box::new(error))
        })
}

fn parse_optional_datetime(
    value: Option<String>,
    column: usize,
) -> rusqlite::Result<Option<DateTime<Utc>>> {
    value.map(|value| parse_datetime(value, column)).transpose()
}

fn parse_image(value: String) -> rusqlite::Result<Image> {
    value.parse::<Image>().map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            3,
            Type::Text,
            Box::new(std::io::Error::other(format!(
                "invalid image {value}: {error}"
            ))),
        )
    })
}

fn parse_job_state(value: String, column: usize) -> rusqlite::Result<JobState> {
    let state = match value.as_str() {
        "starting" => JobState::Starting,
        "running" => JobState::Running,
        "canceling" => JobState::Canceling,
        "exited" => JobState::Exited,
        "canceled" => JobState::Canceled,
        "lost" => JobState::Lost,
        _ => {
            return Err(rusqlite::Error::FromSqlConversionFailure(
                column,
                Type::Text,
                Box::new(std::io::Error::other(format!(
                    "invalid persisted job state {value:?}"
                ))),
            ));
        }
    };
    Ok(state)
}

fn parse_optional_i32(value: Option<i64>, column: usize) -> rusqlite::Result<Option<i32>> {
    value
        .map(|value| {
            i32::try_from(value).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(column, Type::Integer, Box::new(error))
            })
        })
        .transpose()
}

fn parse_u64(value: i64, column: usize) -> rusqlite::Result<u64> {
    u64::try_from(value).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(column, Type::Integer, Box::new(error))
    })
}

fn readiness_from_row(row: &Row<'_>, column: usize) -> rusqlite::Result<Option<ReadySpec>> {
    row.get::<_, Option<String>>(column)?
        .map(|json| {
            serde_json::from_str(&json).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(column, Type::Text, Box::new(error))
            })
        })
        .transpose()
}

fn readiness_json(spec: Option<&ReadySpec>) -> rusqlite::Result<Option<String>> {
    spec.map(|spec| {
        spec.validate()
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
        serde_json::to_string(spec)
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))
    })
    .transpose()
}
fn space_from_row(row: &Row<'_>) -> rusqlite::Result<Space> {
    Ok(Space {
        id: parse_uuid(row.get(0)?, 0)?,
        name: row.get(1)?,
        project: row.get(2)?,
        image: parse_image(row.get(3)?)?,
        parent: parse_optional_uuid(row.get(4)?, 4)?,
        head: parse_optional_uuid(row.get(5)?, 5)?,
        vcpus: row.get(6)?,
        mem_mib: row.get(7)?,
        disk_mib: row.get(8)?,
        network: row.get(9)?,
        expires_at: parse_optional_datetime(row.get(10)?, 10)?,
        created_at: parse_datetime(row.get(11)?, 11)?,
        write_cap_mib: row.get(12)?,
        stopped_reason: row.get(13)?,
        readiness: readiness_from_row(row, 14)?,
    })
}

fn ckpt_from_row(row: &Row<'_>) -> rusqlite::Result<Ckpt> {
    Ok(Ckpt {
        id: parse_uuid(row.get(0)?, 0)?,
        space: parse_uuid(row.get(1)?, 1)?,
        project: row.get(2)?,
        parent: parse_optional_uuid(row.get(3)?, 3)?,
        auto: row.get::<_, i64>(4)? != 0,
        full: row.get::<_, i64>(5)? != 0,
        base: parse_optional_uuid(row.get(6)?, 6)?,
        snapshot_version: row.get(7)?,
        note: row.get(8)?,
        created_at: parse_datetime(row.get(9)?, 9)?,
        vcpus: row.get(10)?,
        mem_mib: row.get(11)?,
        disk_mib: row.get(12)?,
        readiness: readiness_from_row(row, 13)?,
    })
}

fn template_from_row(row: &Row<'_>) -> rusqlite::Result<Template> {
    Ok(Template {
        project: row.get(0)?,
        name: row.get(1)?,
        checkpoint: parse_uuid(row.get(2)?, 2)?,
        created_at: parse_datetime(row.get(3)?, 3)?,
    })
}

fn job_from_row(row: &Row<'_>) -> rusqlite::Result<Job> {
    let command_json: String = row.get(3)?;
    let command = serde_json::from_str(&command_json).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(3, Type::Text, Box::new(error))
    })?;
    Ok(Job {
        id: parse_uuid(row.get(0)?, 0)?,
        project: row.get(1)?,
        space: parse_uuid(row.get(2)?, 2)?,
        command,
        state: parse_job_state(row.get(4)?, 4)?,
        created_at: parse_datetime(row.get(5)?, 5)?,
        started_at: parse_optional_datetime(row.get(6)?, 6)?,
        finished_at: parse_optional_datetime(row.get(7)?, 7)?,
        exit_code: parse_optional_i32(row.get(8)?, 8)?,
        error: row.get(9)?,
        log_bytes: parse_u64(row.get(10)?, 10)?,
        log_truncated: row.get::<_, i64>(11)? != 0,
    })
}

fn insert_space(tx: &Transaction<'_>, space: &Space) -> rusqlite::Result<usize> {
    tx.execute(
        "INSERT INTO spaces (id, name, project, image, parent, head, vcpus, mem_mib, disk_mib, network, expires_at, created_at, write_cap_mib, stopped_reason, readiness) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
        params![
            space.id.to_string(),
            space.name,
            space.project,
            space.image.to_string(),
            space.parent.map(|id| id.to_string()),
            space.head.map(|id| id.to_string()),
            space.vcpus,
            space.mem_mib,
            space.disk_mib,
            space.network,
            space.expires_at.map(|at| at.to_rfc3339()),
            space.created_at.to_rfc3339(),
            space.write_cap_mib,
            space.stopped_reason,
            readiness_json(space.readiness.as_ref())?,
        ],
    )
}

fn insert_ckpt(tx: &Transaction<'_>, ckpt: &Ckpt) -> rusqlite::Result<usize> {
    tx.execute(
        "INSERT INTO ckpts (id, space, project, parent, auto, full, base, snapshot_version, note, created_at, vcpus, mem_mib, disk_mib, readiness) VALUES (?1, ?2, ?3, NULLIF(?4, ''), ?5, ?6, NULLIF(?7, ''), NULLIF(?8, ''), ?9, ?10, ?11, ?12, ?13, ?14)",
        params![
            ckpt.id.to_string(),
            ckpt.space.to_string(),
            ckpt.project.as_str(),
            ckpt.parent.map(|id| id.to_string()).unwrap_or_default(),
            if ckpt.auto { "1" } else { "0" },
            if ckpt.full { "1" } else { "0" },
            ckpt.base.map(|id| id.to_string()).unwrap_or_default(),
            ckpt.snapshot_version.as_deref().unwrap_or_default(),
            ckpt.note.as_str(),
            ckpt.created_at.to_rfc3339(),
            ckpt.vcpus,
            ckpt.mem_mib,
            ckpt.disk_mib,
            readiness_json(ckpt.readiness.as_ref())?,
        ],
    )
}

fn insert_template(tx: &Transaction<'_>, template: &Template) -> rusqlite::Result<usize> {
    tx.execute(
        "INSERT INTO templates (project, name, checkpoint, created_at) VALUES (?1, ?2, ?3, ?4)",
        params![
            template.project.as_str(),
            template.name.as_str(),
            template.checkpoint.to_string(),
            template.created_at.to_rfc3339(),
        ],
    )
}

impl State {
    pub fn load(root: &Path) -> Result<State> {
        let conn = open(root)?;
        migrate_from_json(root, &conn)?;
        crate::state::load(&conn)
    }

    pub fn store(&self, root: &Path) -> Result<()> {
        let conn = open(root)?;
        migrate_from_json(root, &conn)?;
        crate::state::store(&conn, self)
    }
}

/// Imports the legacy JSON file once, preserving it as an explicit backup.
pub fn migrate_from_json(root: &Path, conn: &Connection) -> Result<bool> {
    let spaces: i64 = conn.query_row("SELECT COUNT(*) FROM spaces", [], |row| row.get(0))?;
    let ckpts: i64 = conn.query_row("SELECT COUNT(*) FROM ckpts", [], |row| row.get(0))?;
    let templates: i64 = conn.query_row("SELECT COUNT(*) FROM templates", [], |row| row.get(0))?;
    if spaces != 0 || ckpts != 0 || templates != 0 {
        return Ok(false);
    }

    let path = root.join("state.json");
    let contents = match std::fs::read_to_string(&path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    let state: State = serde_json::from_str(&contents)?;
    for space in &state.spaces {
        validate_network_name(space.network.as_deref())?;
    }
    validate_templates(&state)?;
    let tx = conn.unchecked_transaction()?;
    for space in &state.spaces {
        insert_space(&tx, space)?;
    }
    for ckpt in &state.ckpts {
        insert_ckpt(&tx, ckpt)?;
    }
    for template in &state.templates {
        insert_template(&tx, template)?;
    }
    tx.commit()?;
    std::fs::rename(path, root.join("state.json.migrated"))?;
    Ok(true)
}

/// Loads the complete in-memory snapshot for listing and history operations.
pub fn load(conn: &Connection) -> Result<State> {
    let spaces = {
        let mut statement = conn.prepare(
            "SELECT id, name, project, image, parent, head, vcpus, mem_mib, disk_mib, network, expires_at, created_at, write_cap_mib, stopped_reason, readiness FROM spaces ORDER BY rowid",
        )?;
        statement
            .query_map([], space_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    let ckpts = {
        let mut statement = conn.prepare(
            "SELECT id, space, project, parent, auto, full, base, snapshot_version, note, created_at, vcpus, mem_mib, disk_mib, readiness FROM ckpts ORDER BY rowid",
        )?;
        statement
            .query_map([], ckpt_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    let templates = {
        let mut statement = conn.prepare(
            "SELECT project, name, checkpoint, created_at FROM templates ORDER BY rowid",
        )?;
        statement
            .query_map([], template_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    Ok(State {
        spaces,
        ckpts,
        templates,
    })
}

fn validate_templates(state: &State) -> Result<()> {
    for template in &state.templates {
        validate_template_name(&template.name)?;
        let target = state
            .ckpts
            .iter()
            .find(|ckpt| ckpt.id == template.checkpoint);
        let valid_target = target.is_some_and(|ckpt| ckpt.project == template.project);
        if !valid_target {
            return Err(Error::Invalid(format!(
                "template {} points to a missing checkpoint {}",
                template.name, template.checkpoint
            )));
        }
    }
    Ok(())
}

/// Replaces persisted spaces, checkpoints, and template refs atomically.
pub fn store(conn: &Connection, state: &State) -> Result<()> {
    for space in &state.spaces {
        validate_network_name(space.network.as_deref())?;
    }
    validate_templates(state)?;
    let tx = conn.unchecked_transaction()?;
    // Refs must disappear before their checkpoint targets so a full replacement
    // remains valid even when foreign keys are enabled by a future schema.
    tx.execute("DELETE FROM templates", [])?;
    tx.execute("DELETE FROM ckpts", [])?;
    tx.execute("DELETE FROM spaces", [])?;
    for space in &state.spaces {
        insert_space(&tx, space)?;
    }
    for ckpt in &state.ckpts {
        insert_ckpt(&tx, ckpt)?;
    }
    for template in &state.templates {
        insert_template(&tx, template)?;
    }
    tx.commit()?;
    Ok(())
}

pub fn find_space(conn: &Connection, name: &str, project: &str) -> Result<Option<Space>> {
    let by_name = conn
        .query_row(
            "SELECT id, name, project, image, parent, head, vcpus, mem_mib, disk_mib, network, expires_at, created_at, write_cap_mib, stopped_reason, readiness FROM spaces WHERE project = ?1 AND name = ?2 LIMIT 1",
            params![project, name],
            space_from_row,
        )
        .optional()?;
    if by_name.is_some() {
        return Ok(by_name);
    }
    let Ok(id) = Uuid::parse_str(name) else {
        return Ok(None);
    };
    find_space_by_id(conn, id, project)
}

pub fn find_space_by_id(conn: &Connection, id: Uuid, project: &str) -> Result<Option<Space>> {
    conn.query_row(
        "SELECT id, name, project, image, parent, head, vcpus, mem_mib, disk_mib, network, expires_at, created_at, write_cap_mib, stopped_reason, readiness FROM spaces WHERE project = ?1 AND id = ?2 LIMIT 1",
        params![project, id.to_string()],
        space_from_row,
    )
    .optional()
    .map_err(Into::into)
}

pub fn find_ckpt(conn: &Connection, id: Uuid, project: &str) -> Result<Option<Ckpt>> {
    conn.query_row(
        "SELECT id, space, project, parent, auto, full, base, snapshot_version, note, created_at, vcpus, mem_mib, disk_mib, readiness FROM ckpts WHERE project = ?1 AND id = ?2 LIMIT 1",
        params![project, id.to_string()],
        ckpt_from_row,
    )
    .optional()
    .map_err(Into::into)
}

pub fn count_spaces(conn: &Connection, project: &str) -> Result<u32> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM spaces WHERE project = ?1",
        params![project],
        |row| row.get(0),
    )?;
    u32::try_from(count)
        .map_err(|error| Error::Invalid(format!("space count out of range: {error}")))
}

/// Calculates the absolute lease deadline from an authoritative timestamp.
///
/// `None` means the space does not expire. A zero duration is not a lease,
/// while values that cannot be represented by `DateTime<Utc>` are rejected
/// instead of wrapping into an already-expired deadline.
pub fn lease_expiry(now: DateTime<Utc>, ttl_seconds: Option<u64>) -> Result<Option<DateTime<Utc>>> {
    let Some(ttl_seconds) = ttl_seconds else {
        return Ok(None);
    };
    let seconds = i64::try_from(ttl_seconds)
        .map_err(|error| Error::Invalid(format!("ttl_seconds is out of range: {error}")))?;
    if seconds == 0 {
        return Err(Error::Invalid(
            "ttl_seconds must be greater than zero".into(),
        ));
    }
    let duration = chrono::Duration::try_seconds(seconds)
        .ok_or_else(|| Error::Invalid("ttl_seconds overflows expires_at".into()))?;
    now.checked_add_signed(duration)
        .ok_or_else(|| Error::Invalid("ttl_seconds overflows expires_at".into()))
        .map(Some)
}

/// Atomically claims one expired space for destructive cleanup.
///
/// The caller must hold the space lock. The database transaction re-reads the
/// complete row, verifies the advisory expiry timestamp, and rejects spaces
/// with active detached jobs before deleting only the Space row. Checkpoints,
/// templates, and terminal job rows remain for the caller's existing cleanup
/// path; host files must be removed only after this function returns.
pub fn claim_expired_space(
    conn: &Connection,
    id: Uuid,
    project: &str,
    expected_expires_at: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<Option<Space>> {
    let tx = conn.unchecked_transaction()?;
    let space = tx
        .query_row(
            "SELECT id, name, project, image, parent, head, vcpus, mem_mib, disk_mib, network, expires_at, created_at, write_cap_mib, stopped_reason, readiness FROM spaces WHERE project = ?1 AND id = ?2 LIMIT 1",
            params![project, id.to_string()],
            space_from_row,
        )
        .optional()?;
    let Some(space) = space else {
        tx.commit()?;
        return Ok(None);
    };
    let expires_at = Some(expected_expires_at);
    if space.expires_at != expires_at || space.expires_at.is_none_or(|value| value > now) {
        tx.commit()?;
        return Ok(None);
    }
    let active: i64 = tx.query_row(
        "SELECT COUNT(*) FROM jobs WHERE project = ?1 AND space = ?2 AND state IN ('starting', 'running', 'canceling')",
        params![project, id.to_string()],
        |row| row.get(0),
    )?;
    if active != 0 {
        tx.commit()?;
        return Ok(None);
    }
    let deleted = tx.execute(
        "DELETE FROM spaces WHERE project = ?1 AND id = ?2 AND expires_at = ?3",
        params![project, id.to_string(), expected_expires_at.to_rfc3339()],
    )?;
    if deleted != 1 {
        tx.commit()?;
        return Ok(None);
    }
    tx.commit()?;
    Ok(Some(space))
}
const MAX_PROJECT_JOB_ROWS: i64 = 1024;
const MAX_GLOBAL_JOB_ROWS: i64 = 8192;
const MAX_JOB_LIST_ROWS: usize = 64;

fn sqlite_i64(value: u64, field: &str) -> Result<i64> {
    i64::try_from(value)
        .map_err(|error| Error::Invalid(format!("{field} out of range for SQLite: {error}")))
}
/// Inserts one detached job row without persisting command input or log data.
pub fn insert_job(conn: &Connection, job: &Job) -> Result<()> {
    let command = serde_json::to_string(&job.command)?;
    let log_bytes = sqlite_i64(job.log_bytes, "log_bytes")?;
    conn.execute(
        "INSERT INTO jobs (id, project, space, command, state, created_at, started_at, finished_at, exit_code, error, log_bytes, log_truncated) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            job.id.to_string(),
            job.project.as_str(),
            job.space.to_string(),
            command,
            job.state.as_str(),
            job.created_at.to_rfc3339(),
            job.started_at.map(|at| at.to_rfc3339()),
            job.finished_at.map(|at| at.to_rfc3339()),
            job.exit_code.map(i64::from),
            job.error.as_deref(),
            log_bytes,
            i32::from(job.log_truncated),
        ],
    )?;
    Ok(())
}
/// Inserts a starting job only when active and retained-row limits permit it.
/// The count and insert share one `SQLite` transaction so concurrent
/// submissions cannot pass any cap together.
pub fn insert_job_if_capacity(conn: &Connection, job: &Job, max_active: u32) -> Result<bool> {
    insert_job_if_capacity_with_limits(
        conn,
        job,
        max_active,
        MAX_PROJECT_JOB_ROWS,
        MAX_GLOBAL_JOB_ROWS,
    )
}

/// Variant with explicit caps used by hermetic store tests.
pub fn insert_job_if_capacity_with_limits(
    conn: &Connection,
    job: &Job,
    max_active: u32,
    max_project_rows: i64,
    max_global_rows: i64,
) -> Result<bool> {
    let tx = conn.unchecked_transaction()?;
    let active: i64 = tx.query_row(
        "SELECT COUNT(*) FROM jobs WHERE project = ?1 AND state IN ('starting', 'running', 'canceling')",
        params![job.project.as_str()],
        |row| row.get(0),
    )?;
    let project_rows: i64 = tx.query_row(
        "SELECT COUNT(*) FROM jobs WHERE project = ?1",
        params![job.project.as_str()],
        |row| row.get(0),
    )?;
    let global_rows: i64 = tx.query_row("SELECT COUNT(*) FROM jobs", [], |row| row.get(0))?;
    if active >= i64::from(max_active)
        || project_rows >= max_project_rows
        || global_rows >= max_global_rows
    {
        return Ok(false);
    }
    let command = serde_json::to_string(&job.command)?;
    let log_bytes = sqlite_i64(job.log_bytes, "log_bytes")?;
    tx.execute(
        "INSERT INTO jobs (id, project, space, command, state, created_at, started_at, finished_at, exit_code, error, log_bytes, log_truncated) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            job.id.to_string(),
            job.project.as_str(),
            job.space.to_string(),
            command,
            job.state.as_str(),
            job.created_at.to_rfc3339(),
            job.started_at.map(|at| at.to_rfc3339()),
            job.finished_at.map(|at| at.to_rfc3339()),
            job.exit_code.map(i64::from),
            job.error.as_deref(),
            log_bytes,
            i32::from(job.log_truncated),
        ],
    )?;
    tx.commit()?;
    Ok(true)
}

/// Lists every active job during daemon startup recovery.
pub fn all_active_jobs(conn: &Connection) -> Result<Vec<Job>> {
    let mut statement = conn.prepare(
        "SELECT id, project, space, command, state, created_at, started_at, finished_at, exit_code, error, log_bytes, log_truncated FROM jobs WHERE state IN ('starting', 'running', 'canceling') ORDER BY created_at DESC, id DESC LIMIT 8192",
    )?;
    statement
        .query_map([], job_from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
}

/// Atomically claims and removes terminal rows older than the retention cutoff.
///
/// Returned rows identify the host log files that the caller must remove after
/// releasing the database lock. Active rows are never claimed.
pub fn claim_terminal_jobs_before(
    conn: &Connection,
    project: Option<&str>,
    before: DateTime<Utc>,
) -> Result<Vec<Job>> {
    let tx = conn.unchecked_transaction()?;
    let cutoff = before.to_rfc3339();
    let mut jobs = Vec::new();
    {
        let mut statement = if project.is_some() {
            tx.prepare(
                "SELECT id, project, space, command, state, created_at, started_at, finished_at, exit_code, error, log_bytes, log_truncated FROM jobs WHERE project = ?1 AND state IN ('exited', 'canceled', 'lost') AND finished_at IS NOT NULL AND finished_at < ?2 ORDER BY finished_at, id LIMIT 8192",
            )?
        } else {
            tx.prepare(
                "SELECT id, project, space, command, state, created_at, started_at, finished_at, exit_code, error, log_bytes, log_truncated FROM jobs WHERE state IN ('exited', 'canceled', 'lost') AND finished_at IS NOT NULL AND finished_at < ?1 ORDER BY finished_at, id LIMIT 8192",
            )?
        };
        let rows = if let Some(project) = project {
            statement.query_map(params![project, cutoff], job_from_row)?
        } else {
            statement.query_map(params![cutoff], job_from_row)?
        };
        for row in rows {
            jobs.push(row?);
        }
    }
    for job in &jobs {
        tx.execute(
            "DELETE FROM jobs WHERE id = ?1 AND project = ?2 AND state IN ('exited', 'canceled', 'lost')",
            params![job.id.to_string(), job.project.as_str()],
        )?;
    }
    tx.commit()?;
    Ok(jobs)
}

/// Atomically claims all terminal rows belonging to one space.
///
/// The caller must hold the space lock and separately reject active rows. Host
/// log deletion happens after this transaction, never while the DB is locked.
pub fn claim_terminal_jobs_by_space(
    conn: &Connection,
    space: Uuid,
    project: &str,
) -> Result<Vec<Job>> {
    claim_terminal_jobs_where(conn, Some(space), Some(project))
}

fn claim_terminal_jobs_where(
    conn: &Connection,
    space: Option<Uuid>,
    project: Option<&str>,
) -> Result<Vec<Job>> {
    let tx = conn.unchecked_transaction()?;
    let mut jobs = Vec::new();
    {
        let (space, project) = match (space, project) {
            (Some(space), Some(project)) => (space, project),
            _ => {
                return Err(Error::Invalid(
                    "terminal job claim requires a space and project".into(),
                ));
            }
        };
        let mut statement = tx.prepare(
            "SELECT id, project, space, command, state, created_at, started_at, finished_at, exit_code, error, log_bytes, log_truncated FROM jobs WHERE space = ?1 AND project = ?2 AND state IN ('exited', 'canceled', 'lost') ORDER BY created_at, id",
        )?;
        for row in statement.query_map(params![space.to_string(), project], job_from_row)? {
            jobs.push(row?);
        }
    }
    for job in &jobs {
        tx.execute(
            "DELETE FROM jobs WHERE id = ?1 AND project = ?2 AND state IN ('exited', 'canceled', 'lost')",
            params![job.id.to_string(), job.project.as_str()],
        )?;
    }
    tx.commit()?;
    Ok(jobs)
}

/// Retrieves one job only within the requested project's namespace.
pub fn get_job(conn: &Connection, id: Uuid, project: &str) -> Result<Option<Job>> {
    conn.query_row(
        "SELECT id, project, space, command, state, created_at, started_at, finished_at, exit_code, error, log_bytes, log_truncated FROM jobs WHERE project = ?1 AND id = ?2 LIMIT 1",
        params![project, id.to_string()],
        job_from_row,
    )
    .optional()
    .map_err(Into::into)
}

/// Lists jobs newest first without disclosing another project's rows.
pub fn list_jobs(conn: &Connection, project: &str) -> Result<Vec<Job>> {
    let mut statement = conn.prepare(
        "SELECT id, project, space, command, state, created_at, started_at, finished_at, exit_code, error, log_bytes, log_truncated FROM jobs WHERE project = ?1 ORDER BY created_at DESC, id DESC",
    )?;
    statement
        .query_map(params![project], job_from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
}

/// Returns only the newest bounded page and whether more rows exist.
pub fn list_jobs_page(
    conn: &Connection,
    project: &str,
    requested_limit: usize,
) -> Result<(Vec<Job>, bool)> {
    let limit = requested_limit.min(MAX_JOB_LIST_ROWS);
    let query_limit = sqlite_i64((limit.saturating_add(1)) as u64, "job list limit")?;
    let mut statement = conn.prepare(
        "SELECT id, project, space, command, state, created_at, started_at, finished_at, exit_code, error, log_bytes, log_truncated FROM jobs WHERE project = ?1 ORDER BY created_at DESC, id DESC LIMIT ?2",
    )?;
    let mut jobs = statement
        .query_map(params![project, query_limit], job_from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let truncated = jobs.len() > limit;
    if truncated {
        jobs.truncate(limit);
    }
    Ok((jobs, truncated))
}

/// Lists active jobs for one space and project. Active means starting,
/// running, or canceling; terminal rows are never returned.
pub fn active_jobs_by_space(conn: &Connection, space: Uuid, project: &str) -> Result<Vec<Job>> {
    let mut statement = conn.prepare(
        "SELECT id, project, space, command, state, created_at, started_at, finished_at, exit_code, error, log_bytes, log_truncated FROM jobs WHERE project = ?1 AND space = ?2 AND state IN ('starting', 'running', 'canceling') ORDER BY created_at DESC, id DESC",
    )?;
    statement
        .query_map(params![project, space.to_string()], job_from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
}

/// Lists all active jobs in one project without exposing other projects.
pub fn active_jobs_by_project(conn: &Connection, project: &str) -> Result<Vec<Job>> {
    let mut statement = conn.prepare(
        "SELECT id, project, space, command, state, created_at, started_at, finished_at, exit_code, error, log_bytes, log_truncated FROM jobs WHERE project = ?1 AND state IN ('starting', 'running', 'canceling') ORDER BY created_at DESC, id DESC",
    )?;
    statement
        .query_map(params![project], job_from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
}

/// Updates bounded combined-log accounting without storing log contents.
pub fn set_job_log_metadata(
    conn: &Connection,
    id: Uuid,
    project: &str,
    log_bytes: u64,
    log_truncated: bool,
) -> Result<Option<Job>> {
    let log_bytes = sqlite_i64(log_bytes, "log_bytes")?;
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "UPDATE jobs SET log_bytes = ?3, log_truncated = ?4 WHERE project = ?1 AND id = ?2",
        params![project, id.to_string(), log_bytes, i32::from(log_truncated),],
    )?;
    let result = tx
        .query_row(
            "SELECT id, project, space, command, state, created_at, started_at, finished_at, exit_code, error, log_bytes, log_truncated FROM jobs WHERE project = ?1 AND id = ?2 LIMIT 1",
            params![project, id.to_string()],
            job_from_row,
        )
        .optional()?;
    tx.commit()?;
    Ok(result)
}

/// Moves a starting job to running. A later or terminal state is returned
/// unchanged so recovery callers can safely repeat this operation.
pub fn set_job_running(conn: &Connection, id: Uuid, project: &str) -> Result<Option<Job>> {
    let tx = conn.unchecked_transaction()?;
    let now = Utc::now().to_rfc3339();
    tx.execute(
        "UPDATE jobs SET state = 'running', started_at = COALESCE(started_at, ?3) WHERE project = ?1 AND id = ?2 AND state = 'starting'",
        params![project, id.to_string(), now],
    )?;
    let result = tx
        .query_row(
            "SELECT id, project, space, command, state, created_at, started_at, finished_at, exit_code, error, log_bytes, log_truncated FROM jobs WHERE project = ?1 AND id = ?2 LIMIT 1",
            params![project, id.to_string()],
            job_from_row,
        )
        .optional()?;
    tx.commit()?;
    Ok(result)
}

/// Requests cancellation with a compare-and-set transition. Repeating the
/// request for a canceling or terminal job returns its authoritative row.
pub fn request_job_cancel(
    conn: &Connection,
    id: Uuid,
    project: &str,
    reason: Option<&str>,
) -> Result<Option<Job>> {
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "UPDATE jobs SET state = 'canceling', error = ?3 WHERE project = ?1 AND id = ?2 AND state IN ('starting', 'running')",
        params![project, id.to_string(), reason],
    )?;
    let result = tx
        .query_row(
            "SELECT id, project, space, command, state, created_at, started_at, finished_at, exit_code, error, log_bytes, log_truncated FROM jobs WHERE project = ?1 AND id = ?2 LIMIT 1",
            params![project, id.to_string()],
            job_from_row,
        )
        .optional()?;
    tx.commit()?;
    Ok(result)
}

/// Commits one terminal outcome only while the row is active. This makes the
/// first terminal observer authoritative when cancellation and natural exit
/// race; the losing caller receives that committed row.
pub fn finish_job(
    conn: &Connection,
    id: Uuid,
    project: &str,
    state: JobState,
    exit_code: Option<i32>,
    error: Option<&str>,
) -> Result<Option<Job>> {
    if state.is_active() {
        return Err(Error::Invalid(
            "job terminal transition requires exited, canceled, or lost state".into(),
        ));
    }
    let tx = conn.unchecked_transaction()?;
    let now = Utc::now().to_rfc3339();
    tx.execute(
        "UPDATE jobs SET state = ?3, finished_at = ?4, exit_code = ?5, error = ?6 WHERE project = ?1 AND id = ?2 AND state IN ('starting', 'running', 'canceling')",
        params![
            project,
            id.to_string(),
            state.as_str(),
            now,
            exit_code.map(i64::from),
            error,
        ],
    )?;
    let result = tx
        .query_row(
            "SELECT id, project, space, command, state, created_at, started_at, finished_at, exit_code, error, log_bytes, log_truncated FROM jobs WHERE project = ?1 AND id = ?2 LIMIT 1",
            params![project, id.to_string()],
            job_from_row,
        )
        .optional()?;
    tx.commit()?;
    Ok(result)
}

/// Atomically commits a terminal outcome and its bounded log metadata only
/// while the row is active. This keeps a terminal row from advertising log
/// accounting that was written by a losing cancellation/natural-exit race.
pub fn finish_job_with_log_metadata(
    conn: &Connection,
    id: Uuid,
    project: &str,
    completion: JobCompletion<'_>,
) -> Result<Option<Job>> {
    if completion.state.is_active() {
        return Err(Error::Invalid(
            "job terminal transition requires exited, canceled, or lost state".into(),
        ));
    }
    let log_bytes = sqlite_i64(completion.log_bytes, "log_bytes")?;
    let tx = conn.unchecked_transaction()?;
    let now = Utc::now().to_rfc3339();
    tx.execute(
        "UPDATE jobs SET state = ?3, finished_at = ?4, exit_code = ?5, error = ?6, log_bytes = ?7, log_truncated = ?8 WHERE project = ?1 AND id = ?2 AND state IN ('starting', 'running', 'canceling')",
        params![
            project,
            id.to_string(),
            completion.state.as_str(),
            now,
            completion.exit_code.map(i64::from),
            completion.error,
            log_bytes,
            i32::from(completion.log_truncated),
        ],
    )?;
    let result = tx
        .query_row(
            "SELECT id, project, space, command, state, created_at, started_at, finished_at, exit_code, error, log_bytes, log_truncated FROM jobs WHERE project = ?1 AND id = ?2 LIMIT 1",
            params![project, id.to_string()],
            job_from_row,
        )
        .optional()?;
    tx.commit()?;
    Ok(result)
}

fn normalize_email(email: &str) -> String {
    email.trim().to_lowercase()
}

pub fn create_user(
    conn: &Connection,
    email: &str,
    password_hash: &str,
) -> Result<(String, String)> {
    let email = normalize_email(email);
    let user_uuid = Uuid::new_v4();
    let user_id = user_uuid.to_string();
    // A random UUID-derived project keeps email identity and user-controlled
    // characters out of project paths.
    let project = user_uuid.simple().to_string()[..12].to_owned();
    let created_at = Utc::now().to_rfc3339();
    let tx = conn.unchecked_transaction()?;

    if let Err(error) = tx.execute(
        "INSERT INTO users (id, email, password_hash, created_at) VALUES (?1, ?2, ?3, ?4)",
        params![user_id, email, password_hash, created_at],
    ) {
        if error.sqlite_error_code() == Some(rusqlite::ErrorCode::ConstraintViolation) {
            return Err(Error::Invalid(
                "an account with this email already exists".into(),
            ));
        }
        return Err(error.into());
    }
    tx.execute(
        "INSERT INTO memberships (user_id, project, role, created_at) VALUES (?1, ?2, 'owner', ?3)",
        params![user_id, project, created_at],
    )?;
    tx.commit()?;
    Ok((user_id, project))
}

pub fn find_user_by_email(conn: &Connection, email: &str) -> Result<Option<(String, String)>> {
    let email = normalize_email(email);
    conn.query_row(
        "SELECT id, password_hash FROM users WHERE email = ?1 LIMIT 1",
        params![email],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()
    .map_err(Into::into)
}

pub fn user_project(conn: &Connection, user_id: &str) -> Result<Option<String>> {
    conn.query_row(
        "SELECT project FROM memberships WHERE user_id = ?1 ORDER BY created_at LIMIT 1",
        params![user_id],
        |row| row.get(0),
    )
    .optional()
    .map_err(Into::into)
}

pub fn user_email(conn: &Connection, user_id: &str) -> Result<Option<String>> {
    conn.query_row(
        "SELECT email FROM users WHERE id = ?1 LIMIT 1",
        params![user_id],
        |row| row.get(0),
    )
    .optional()
    .map_err(Into::into)
}

pub fn create_session(conn: &Connection, token_hash: &str, user_id: &str, days: i64) -> Result<()> {
    let created_at = Utc::now();
    let expires_at = created_at + chrono::Duration::days(days);
    conn.execute(
        "INSERT INTO sessions (id, user_id, created_at, expires_at) VALUES (?1, ?2, ?3, ?4)",
        params![
            token_hash,
            user_id,
            created_at.to_rfc3339(),
            expires_at.to_rfc3339()
        ],
    )?;
    Ok(())
}

pub fn lookup_session(conn: &Connection, token_hash: &str) -> Result<Option<String>> {
    // Both timestamps use UTC's RFC3339 representation, whose fields are
    // ordered from most to least significant, so lexical order is time order.
    let now = Utc::now().to_rfc3339();
    conn.query_row(
        "SELECT user_id FROM sessions WHERE id = ?1 AND expires_at > ?2 LIMIT 1",
        params![token_hash, now],
        |row| row.get(0),
    )
    .optional()
    .map_err(Into::into)
}

pub fn delete_session(conn: &Connection, token_hash: &str) -> Result<()> {
    conn.execute("DELETE FROM sessions WHERE id = ?1", params![token_hash])?;
    Ok(())
}

pub fn purge_expired_sessions(conn: &Connection) -> Result<usize> {
    let now = Utc::now().to_rfc3339();
    Ok(conn.execute("DELETE FROM sessions WHERE expires_at <= ?1", params![now])?)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceCodeInfo {
    pub user_code: String,
    pub status: String,
    pub expires_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DevicePollOutcome {
    Pending,
    SlowDown,
    Denied,
    Expired,
    Consumed,
    NotFound,
    Approved { user_id: String, project: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CliTokenIdentity {
    pub id: String,
    pub user_id: String,
    pub project: String,
}

pub fn create_device_code(
    conn: &Connection,
    device_code_hash: &str,
    user_code: &str,
    ttl_secs: i64,
) -> Result<DateTime<Utc>> {
    let created_at = Utc::now();
    let expires_at = created_at + chrono::Duration::seconds(ttl_secs);
    conn.execute(
        "INSERT INTO device_codes (device_code_hash, user_code, status, created_at, expires_at) VALUES (?1, ?2, 'pending', ?3, ?4)",
        params![
            device_code_hash,
            user_code,
            created_at.to_rfc3339(),
            expires_at.to_rfc3339()
        ],
    )?;
    Ok(expires_at)
}

pub fn lookup_device_code_by_user_code(
    conn: &Connection,
    user_code: &str,
) -> Result<Option<DeviceCodeInfo>> {
    let row = conn
        .query_row(
            "SELECT user_code, status, expires_at FROM device_codes WHERE user_code = ?1 LIMIT 1",
            params![user_code],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?;
    let Some((user_code, status, expires_raw)) = row else {
        return Ok(None);
    };
    let expires_at = DateTime::parse_from_rfc3339(&expires_raw)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|error| Error::Internal(format!("invalid device_code expires_at: {error}")))?;
    let effective_status = if status == "pending" && expires_at <= Utc::now() {
        "expired".to_owned()
    } else {
        status
    };
    Ok(Some(DeviceCodeInfo {
        user_code,
        status: effective_status,
        expires_at,
    }))
}

pub fn approve_device_code(
    conn: &Connection,
    user_code: &str,
    user_id: &str,
    project: &str,
) -> Result<()> {
    let now = Utc::now().to_rfc3339();
    let updated = conn.execute(
        "UPDATE device_codes SET status = 'approved', user_id = ?1, project = ?2 WHERE user_code = ?3 AND status = 'pending' AND expires_at > ?4",
        params![user_id, project, user_code, now],
    )?;
    if updated == 0 {
        return Err(Error::Invalid(
            "verification code is invalid, expired, or already used".into(),
        ));
    }
    Ok(())
}

pub fn deny_device_code(conn: &Connection, user_code: &str) -> Result<()> {
    let now = Utc::now().to_rfc3339();
    let updated = conn.execute(
        "UPDATE device_codes SET status = 'denied' WHERE user_code = ?1 AND status = 'pending' AND expires_at > ?2",
        params![user_code, now],
    )?;
    if updated == 0 {
        return Err(Error::Invalid(
            "verification code is invalid, expired, or already used".into(),
        ));
    }
    Ok(())
}

pub fn poll_device_code(
    conn: &Connection,
    device_code_hash: &str,
    now: DateTime<Utc>,
    min_interval_secs: i64,
) -> Result<DevicePollOutcome> {
    let tx = conn.unchecked_transaction()?;
    let row = tx
        .query_row(
            "SELECT status, user_id, project, expires_at, last_polled_at FROM device_codes WHERE device_code_hash = ?1 LIMIT 1",
            params![device_code_hash],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<String>>(4)?,
                ))
            },
        )
        .optional()?;
    let Some((status, user_id, project, expires_raw, last_polled_raw)) = row else {
        return Ok(DevicePollOutcome::NotFound);
    };
    if status == "consumed" {
        return Ok(DevicePollOutcome::Consumed);
    }
    if status == "denied" {
        return Ok(DevicePollOutcome::Denied);
    }
    let expires_at = DateTime::parse_from_rfc3339(&expires_raw)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|error| Error::Internal(format!("invalid device_code expires_at: {error}")))?;
    if expires_at <= now {
        return Ok(DevicePollOutcome::Expired);
    }

    if let Some(last_raw) = last_polled_raw
        && let Ok(last) = DateTime::parse_from_rfc3339(&last_raw)
        && now.signed_duration_since(last.with_timezone(&Utc))
            < chrono::Duration::seconds(min_interval_secs)
    {
        return Ok(DevicePollOutcome::SlowDown);
    }

    let now_rfc3339 = now.to_rfc3339();
    if status == "pending" {
        tx.execute(
            "UPDATE device_codes SET last_polled_at = ?1 WHERE device_code_hash = ?2",
            params![now_rfc3339, device_code_hash],
        )?;
        tx.commit()?;
        return Ok(DevicePollOutcome::Pending);
    }
    if status == "approved" {
        let updated = tx.execute(
            "UPDATE device_codes SET status = 'consumed', last_polled_at = ?1 WHERE device_code_hash = ?2 AND status = 'approved'",
            params![now_rfc3339, device_code_hash],
        )?;
        if updated == 0 {
            return Ok(DevicePollOutcome::Consumed);
        }
        tx.commit()?;
        let Some(user_id) = user_id else {
            return Err(Error::Internal(
                "approved device_code missing user_id".into(),
            ));
        };
        let Some(project) = project else {
            return Err(Error::Internal(
                "approved device_code missing project".into(),
            ));
        };
        return Ok(DevicePollOutcome::Approved { user_id, project });
    }
    Ok(DevicePollOutcome::NotFound)
}

pub fn purge_expired_device_codes(conn: &Connection) -> Result<usize> {
    let now = Utc::now().to_rfc3339();
    Ok(conn.execute(
        "DELETE FROM device_codes WHERE expires_at <= ?1",
        params![now],
    )?)
}

#[allow(clippy::too_many_arguments)]
pub fn create_cli_token(
    conn: &Connection,
    id: &str,
    user_id: &str,
    project: &str,
    access_token_hash: &str,
    refresh_token_hash: &str,
    access_ttl_secs: i64,
    refresh_ttl_days: i64,
) -> Result<DateTime<Utc>> {
    let created_at = Utc::now();
    let access_expires_at = created_at + chrono::Duration::seconds(access_ttl_secs);
    let refresh_expires_at = created_at + chrono::Duration::days(refresh_ttl_days);
    conn.execute(
        "INSERT INTO cli_tokens (id, user_id, project, access_token_hash, refresh_token_hash, access_expires_at, refresh_expires_at, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            id,
            user_id,
            project,
            access_token_hash,
            refresh_token_hash,
            access_expires_at.to_rfc3339(),
            refresh_expires_at.to_rfc3339(),
            created_at.to_rfc3339()
        ],
    )?;
    Ok(access_expires_at)
}

pub fn lookup_cli_access_token(
    conn: &Connection,
    access_token_hash: &str,
) -> Result<Option<CliTokenIdentity>> {
    let now = Utc::now().to_rfc3339();
    conn.query_row(
        "SELECT id, user_id, project FROM cli_tokens WHERE access_token_hash = ?1 AND revoked_at IS NULL AND access_expires_at > ?2 LIMIT 1",
        params![access_token_hash, now],
        |row| {
            Ok(CliTokenIdentity {
                id: row.get(0)?,
                user_id: row.get(1)?,
                project: row.get(2)?,
            })
        },
    )
    .optional()
    .map_err(Into::into)
}

pub fn rotate_cli_refresh_token(
    conn: &Connection,
    old_refresh_hash: &str,
    new_access_hash: &str,
    new_refresh_hash: &str,
    access_ttl_secs: i64,
    refresh_ttl_days: i64,
) -> Result<Option<(CliTokenIdentity, DateTime<Utc>)>> {
    let now = Utc::now();
    let now_rfc3339 = now.to_rfc3339();
    let new_access_expires_at = now + chrono::Duration::seconds(access_ttl_secs);
    let new_refresh_expires_at = now + chrono::Duration::days(refresh_ttl_days);

    let tx = conn.unchecked_transaction()?;
    let identity = tx
        .query_row(
            "SELECT id, user_id, project FROM cli_tokens WHERE refresh_token_hash = ?1 AND revoked_at IS NULL AND refresh_expires_at > ?2 LIMIT 1",
            params![old_refresh_hash, now_rfc3339],
            |row| {
                Ok(CliTokenIdentity {
                    id: row.get(0)?,
                    user_id: row.get(1)?,
                    project: row.get(2)?,
                })
            },
        )
        .optional()?;
    let Some(identity) = identity else {
        return Ok(None);
    };
    let updated = tx.execute(
        "UPDATE cli_tokens SET access_token_hash = ?1, refresh_token_hash = ?2, access_expires_at = ?3, refresh_expires_at = ?4 WHERE id = ?5 AND refresh_token_hash = ?6 AND revoked_at IS NULL",
        params![
            new_access_hash,
            new_refresh_hash,
            new_access_expires_at.to_rfc3339(),
            new_refresh_expires_at.to_rfc3339(),
            identity.id,
            old_refresh_hash
        ],
    )?;
    if updated == 0 {
        return Ok(None);
    }
    tx.commit()?;
    Ok(Some((identity, new_access_expires_at)))
}

pub fn revoke_cli_token(conn: &Connection, token_hash: &str) -> Result<usize> {
    let now = Utc::now().to_rfc3339();
    Ok(conn.execute(
        "UPDATE cli_tokens SET revoked_at = ?1 WHERE (refresh_token_hash = ?2 OR access_token_hash = ?2) AND revoked_at IS NULL",
        params![now, token_hash],
    )?)
}

pub fn record_usage(
    conn: &Connection,
    project: &str,
    kind: &str,
    space: Option<Uuid>,
    amount: i64,
) -> Result<()> {
    conn.execute(
        "INSERT INTO usage_events (project, kind, space, amount, \"at\") VALUES (?1, ?2, ?3, ?4, ?5)",
        params![project, kind, space.map(|id| id.to_string()), amount, Utc::now().timestamp()],
    )?;
    Ok(())
}

pub fn usage_summary(
    conn: &Connection,
    project: &str,
    from: Option<i64>,
    to: Option<i64>,
) -> Result<serde_json::Value> {
    let mut statement = conn.prepare(
        "SELECT kind, COALESCE(SUM(amount), 0) FROM usage_events WHERE project = ?1 AND (?2 IS NULL OR \"at\" >= ?2) AND (?3 IS NULL OR \"at\" <= ?3) GROUP BY kind",
    )?;
    let mut rows = statement.query(params![project, from, to])?;
    let mut spaces_created = 0i64;
    let mut vm_seconds = 0i64;
    let mut disk_mib_samples = 0i64;
    let mut api_calls = 0i64;
    while let Some(row) = rows.next()? {
        let kind: String = row.get(0)?;
        let amount: i64 = row.get(1)?;
        match kind.as_str() {
            "space_created" => spaces_created = amount,
            "vm_seconds" => vm_seconds = amount,
            "disk_mib_hour" => disk_mib_samples = amount,
            "api_call" => api_calls = amount,
            _ => {}
        }
    }
    // The sweep records one MiB reading per pass rather than a duration,
    // so the raw sum is a sample count scaled by size. Billing wants an
    // integral, so convert here: each sample stands for one sweep period.
    #[expect(
        clippy::cast_precision_loss,
        reason = "Billing converts integer samples to fractional MiB-hours."
    )]
    let disk_mib_hour = disk_mib_samples as f64 * (shinu_core::USAGE_SAMPLE_SECS as f64 / 3600.0);
    Ok(serde_json::json!({
        "project": project,
        "spaces_created": spaces_created,
        "vm_seconds": vm_seconds,
        "disk_mib_hour": disk_mib_hour,
        "disk_mib_samples": disk_mib_samples,
        "api_calls": api_calls,
    }))
}

type ProjectLimitRow = (Option<i64>, Option<i64>, Option<i64>, Option<i64>);

pub type ProjectLimitOverrides = (Option<u32>, Option<u64>, Option<u32>, Option<u32>);

fn project_optional_u32(value: Option<i64>, field: &str) -> Result<Option<u32>> {
    value
        .map(|value| {
            u32::try_from(value)
                .map_err(|error| Error::Invalid(format!("{field} limit out of range: {error}")))
        })
        .transpose()
}

fn project_optional_u64(value: Option<i64>, field: &str) -> Result<Option<u64>> {
    value
        .map(|value| {
            u64::try_from(value)
                .map_err(|error| Error::Invalid(format!("{field} limit out of range: {error}")))
        })
        .transpose()
}

fn project_u32(value: Option<i64>, fallback: u32, field: &str) -> Result<u32> {
    Ok(project_optional_u32(value, field)?.unwrap_or(fallback))
}

fn project_u64(value: Option<i64>, fallback: u64, field: &str) -> Result<u64> {
    Ok(project_optional_u64(value, field)?.unwrap_or(fallback))
}

fn project_limit_row(conn: &Connection, project: &str) -> Result<Option<ProjectLimitRow>> {
    Ok(conn
        .query_row(
            "SELECT max_spaces, max_disk_mib, max_running, api_per_min FROM projects WHERE project = ?1",
            params![project],
            |row| {
                Ok((
                    row.get::<_, Option<i64>>(0)?,
                    row.get::<_, Option<i64>>(1)?,
                    row.get::<_, Option<i64>>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                ))
            },
        )
        .optional()?)
}

/// Returns the nullable values stored for a project without applying defaults.
pub fn project_limit_overrides(
    conn: &Connection,
    project: &str,
) -> Result<Option<ProjectLimitOverrides>> {
    let Some((max_spaces, max_disk_mib, max_running, api_per_min)) =
        project_limit_row(conn, project)?
    else {
        return Ok(None);
    };
    Ok(Some((
        project_optional_u32(max_spaces, "max_spaces")?,
        project_optional_u64(max_disk_mib, "max_disk_mib")?,
        project_optional_u32(max_running, "max_running")?,
        project_optional_u32(api_per_min, "api_per_min")?,
    )))
}

/// Upserts nullable project overrides. `Some(0)` is an explicit unlimited
/// grant; `None` stores SQL NULL so the project inherits the environment.
pub fn set_project_limits(
    conn: &Connection,
    project: &str,
    max_spaces: Option<u32>,
    max_disk_mib: Option<u64>,
    max_running: Option<u32>,
    api_per_min: Option<u32>,
) -> Result<()> {
    let max_disk_mib = max_disk_mib
        .map(|value| {
            i64::try_from(value).map_err(|error| {
                Error::Invalid(format!("max_disk_mib limit out of range: {error}"))
            })
        })
        .transpose()?;
    conn.execute(
        "INSERT INTO projects (project, max_spaces, max_disk_mib, max_running, api_per_min)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(project) DO UPDATE SET
             max_spaces = excluded.max_spaces,
             max_disk_mib = excluded.max_disk_mib,
             max_running = excluded.max_running,
             api_per_min = excluded.api_per_min",
        params![
            project,
            max_spaces.map(i64::from),
            max_disk_mib,
            max_running.map(i64::from),
            api_per_min.map(i64::from),
        ],
    )?;
    Ok(())
}

pub fn clear_project_limits(conn: &Connection, project: &str) -> Result<()> {
    conn.execute("DELETE FROM projects WHERE project = ?1", params![project])?;
    Ok(())
}

pub fn project_limits(conn: &Connection, project: &str) -> Result<Option<(u32, u64, u32, u32)>> {
    let Some((max_spaces, max_disk_mib, max_running, api_per_min)) =
        project_limit_row(conn, project)?
    else {
        return Ok(None);
    };
    let defaults = crate::quota::Limits::from_env();
    Ok(Some((
        project_u32(max_spaces, defaults.max_spaces, "max_spaces")?,
        project_u64(max_disk_mib, defaults.max_disk_mib, "max_disk_mib")?,
        project_u32(max_running, defaults.max_running, "max_running")?,
        project_u32(api_per_min, defaults.api_per_min, "api_per_min")?,
    )))
}

#[cfg(test)]
mod db_tests {
    use super::*;
    use chrono::TimeZone;
    use rusqlite::Connection;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    fn db() -> Connection {
        let conn = Connection::open_in_memory().expect("open memory database");
        init_schema(&conn).expect("create schema");
        conn
    }

    fn root() -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("shinu-state-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).expect("create temporary root");
        root
    }

    #[test]
    fn readiness_policy_round_trips_and_outlives_its_source_space() {
        let root = root();
        let conn = open(&root).unwrap();
        let (mut state, _, checkpoint) = sample_state("project");
        let policy = ReadySpec {
            command: vec!["/usr/local/bin/ready".into(), "one argument".into()],
            timeout_seconds: 90,
        };
        state.spaces[0].readiness = Some(policy.clone());
        state.ckpts[0].readiness = Some(policy.clone());
        store(&conn, &state).unwrap();
        assert_eq!(
            find_space(&conn, "demo", "project")
                .unwrap()
                .unwrap()
                .readiness,
            Some(policy.clone())
        );
        state.spaces.clear();
        store(&conn, &state).unwrap();
        drop(conn);
        let reopened = open(&root).unwrap();
        assert_eq!(
            find_ckpt(&reopened, checkpoint.id, "project")
                .unwrap()
                .unwrap()
                .readiness,
            Some(policy)
        );
        assert!(load(&reopened).unwrap().spaces.is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn old_json_and_nullable_sql_rows_remain_nonconfigured() {
        let (state, _, _) = sample_state("project");
        let mut json = serde_json::to_value(&state).unwrap();
        json["spaces"][0]
            .as_object_mut()
            .unwrap()
            .remove("readiness");
        json["ckpts"][0]
            .as_object_mut()
            .unwrap()
            .remove("readiness");
        let legacy: State = serde_json::from_value(json).unwrap();
        assert!(legacy.spaces[0].readiness.is_none());
        assert!(legacy.ckpts[0].readiness.is_none());
        let conn = db();
        store(&conn, &legacy).unwrap();
        assert_eq!(load(&conn).unwrap(), legacy);
    }

    #[test]
    fn readiness_columns_migrate_idempotently_and_invalid_json_fails_closed() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE spaces (id TEXT PRIMARY KEY, name TEXT NOT NULL, project TEXT NOT NULL, parent TEXT, head TEXT, created_at TEXT NOT NULL); CREATE TABLE ckpts (id TEXT PRIMARY KEY, space TEXT NOT NULL, project TEXT NOT NULL, parent TEXT, auto INTEGER NOT NULL, note TEXT NOT NULL, created_at TEXT NOT NULL);").unwrap();
        init_schema(&conn).unwrap();
        init_schema(&conn).unwrap();
        let (state, space, checkpoint) = sample_state("project");
        store(&conn, &state).unwrap();
        assert!(
            find_space_by_id(&conn, space.id, "project")
                .unwrap()
                .unwrap()
                .readiness
                .is_none()
        );
        assert!(
            find_ckpt(&conn, checkpoint.id, "project")
                .unwrap()
                .unwrap()
                .readiness
                .is_none()
        );
        conn.execute("UPDATE ckpts SET readiness = '{}'", [])
            .unwrap();
        assert!(find_ckpt(&conn, checkpoint.id, "project").is_err());
    }

    #[test]
    fn storage_metadata_migrates_and_survives_reopen_and_state_updates() {
        let root = root();
        let conn = open(&root).unwrap();
        let (mut state, space, _) = sample_state("project-a");
        store(&conn, &state).unwrap();
        conn.execute_batch("ALTER TABLE spaces DROP COLUMN write_cap_mib; ALTER TABLE spaces DROP COLUMN stopped_reason;").unwrap();
        drop(conn);
        let conn = open(&root).unwrap();
        let migrated = find_space_by_id(&conn, space.id, "project-a")
            .unwrap()
            .unwrap();
        assert_eq!(migrated.write_cap_mib, 0);
        assert_eq!(migrated.stopped_reason, None);
        state.spaces[0].write_cap_mib = 20_480;
        state.spaces[0].stopped_reason = Some("write_cap_exceeded".into());
        store(&conn, &state).unwrap();
        drop(conn);
        let conn = open(&root).unwrap();
        assert_eq!(load(&conn).unwrap(), state);
        assert_eq!(find_space_by_id(&conn, space.id, "foreign").unwrap(), None);
        fs::remove_dir_all(root).unwrap();
    }

    fn sample_state(project: &str) -> (State, Space, Ckpt) {
        let space_id = Uuid::new_v4();
        let ckpt_id = Uuid::new_v4();
        let created_at = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let space = Space {
            id: space_id,
            name: "demo".into(),
            project: project.into(),
            image: Image::Void,
            parent: None,
            head: Some(ckpt_id),
            vcpus: None,
            mem_mib: None,
            disk_mib: None,
            network: Some("lan".into()),
            expires_at: None,

            created_at,
            write_cap_mib: 0,
            stopped_reason: None,
            readiness: None,
        };
        let ckpt = Ckpt {
            id: ckpt_id,
            space: space_id,
            project: project.into(),
            parent: None,
            auto: false,
            full: false,
            base: None,
            vcpus: space.vcpus,
            mem_mib: space.mem_mib,
            disk_mib: space.disk_mib,
            snapshot_version: None,
            readiness: None,
            note: "initial".into(),
            created_at,
        };
        let state = State {
            spaces: vec![space.clone()],
            ckpts: vec![ckpt.clone()],
            templates: Vec::new(),
        };
        (state, space, ckpt)
    }

    fn sample_job(project: &str, space: Uuid, id: Uuid, state: JobState) -> Job {
        Job {
            id,
            project: project.into(),
            space,
            command: vec!["printf".into(), "hello".into()],
            state,
            created_at: Utc.timestamp_opt(1_700_000_000, 0).single().unwrap(),
            started_at: None,
            finished_at: None,
            exit_code: None,
            error: None,
            log_bytes: 5,
            log_truncated: false,
        }
    }
    #[test]
    fn user_schema_is_idempotent_in_memory() {
        let conn = Connection::open_in_memory().expect("open memory database");
        init_schema(&conn).expect("create schema");
        init_schema(&conn).expect("reapply schema");
        for table in ["users", "memberships", "sessions", "templates", "jobs"] {
            let count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                    params![table],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(count, 1, "table {table} should exist once");
        }
    }

    #[test]
    fn network_name_validation_enforces_guest_identifier_rule() {
        for accepted in ["web", "web-01", "a", "a".repeat(32).as_str()] {
            validate_network_name(Some(accepted)).expect("accepted network name");
        }
        for rejected in [
            "",
            "A",
            "web_name",
            "web name",
            "a".repeat(33).as_str(),
            "é",
        ] {
            assert!(matches!(
                validate_network_name(Some(rejected)),
                Err(Error::Invalid(message))
                    if message == "network name must be non-empty, at most 32 bytes, and contain only [a-z0-9-]"
            ));
        }
        validate_network_name(None).expect("networkless spaces are valid");
    }

    #[test]
    fn legacy_space_rows_gain_void_image_and_inherited_sizes() {
        let conn = Connection::open_in_memory().expect("open legacy database");
        conn.execute_batch(
            "CREATE TABLE spaces (id TEXT PRIMARY KEY, name TEXT NOT NULL, project TEXT NOT NULL, parent TEXT, head TEXT, created_at TEXT NOT NULL);",
        )
        .expect("create legacy spaces table");
        conn.execute(
            "INSERT INTO spaces (id, name, project, parent, head, created_at) VALUES (?1, 'legacy', 'project', NULL, NULL, ?2)",
            params![Uuid::new_v4().to_string(), Utc::now().to_rfc3339()],
        )
        .expect("insert legacy space");

        migrate_space_columns(&conn).expect("apply sizing migration");
        let (image, vcpus, mem_mib, disk_mib, network, expires_at) = conn
            .query_row(
                "SELECT image, vcpus, mem_mib, disk_mib, network, expires_at FROM spaces",
                [],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<i64>>(1)?,
                        row.get::<_, Option<i64>>(2)?,
                        row.get::<_, Option<i64>>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, Option<String>>(5)?,
                    ))
                },
            )
            .expect("read migrated space");
        assert_eq!(image, "void");
        assert_eq!(vcpus, None);
        assert_eq!(mem_mib, None);
        assert_eq!(disk_mib, None);
        assert_eq!(network, None);
        assert_eq!(expires_at, None);
    }

    #[test]
    fn old_schema_migration_is_idempotent_and_indexes_expiry_after_alter() {
        let conn = Connection::open_in_memory().expect("open legacy database");
        conn.execute_batch(
            "CREATE TABLE spaces (id TEXT PRIMARY KEY, name TEXT NOT NULL, project TEXT NOT NULL, parent TEXT, head TEXT, created_at TEXT NOT NULL);
             CREATE TABLE ckpts (id TEXT PRIMARY KEY, space TEXT NOT NULL, project TEXT NOT NULL, parent TEXT, auto INTEGER NOT NULL, note TEXT NOT NULL, created_at TEXT NOT NULL);",
        )
        .expect("create legacy tables");

        init_schema(&conn).expect("apply first migration");
        init_schema(&conn).expect("apply second migration");

        let expiry_columns: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('spaces') WHERE name = 'expires_at'",
                [],
                |row| row.get(0),
            )
            .expect("inspect expiry column");
        assert_eq!(expiry_columns, 1);
        let expiry_indexes: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'spaces_project_expires'",
                [],
                |row| row.get(0),
            )
            .expect("inspect expiry index");
        assert_eq!(expiry_indexes, 1);
    }
    #[test]
    fn legacy_checkpoint_rows_gain_snapshot_columns() {
        let conn = Connection::open_in_memory().expect("open legacy database");
        conn.execute_batch(
            "CREATE TABLE ckpts (id TEXT PRIMARY KEY, space TEXT NOT NULL, project TEXT NOT NULL, parent TEXT, auto INTEGER NOT NULL, note TEXT NOT NULL, created_at TEXT NOT NULL);",
        )
        .expect("create legacy ckpts table");
        let id = Uuid::new_v4();
        conn.execute(
            "INSERT INTO ckpts (id, space, project, parent, auto, note, created_at) VALUES (?1, ?2, 'legacy', NULL, 0, 'initial', ?3)",
            params![id.to_string(), Uuid::new_v4().to_string(), Utc::now().to_rfc3339()],
        )
        .expect("insert legacy checkpoint");

        init_schema(&conn).expect("apply complete schema");
        for name in ["full", "base", "snapshot_version"] {
            let columns: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM pragma_table_info('ckpts') WHERE name = ?1",
                    params![name],
                    |row| row.get(0),
                )
                .expect("inspect migrated schema");
            assert_eq!(columns, 1, "migrated column {name}");
        }
        let state = load(&conn).expect("load migrated checkpoint");
        assert_eq!(state.ckpts.len(), 1);
        assert!(!state.ckpts[0].full);
        assert_eq!(state.ckpts[0].base, None);
        assert_eq!(state.ckpts[0].snapshot_version, None);
    }

    #[test]
    fn legacy_checkpoint_sizing_is_backfilled_once_and_outlives_source_space() {
        let root = root();
        let space_id = Uuid::new_v4();
        let checkpoint_id = Uuid::new_v4();
        let orphan_id = Uuid::new_v4();
        let now = Utc::now().to_rfc3339();
        let legacy = Connection::open(root.join("shinu.db")).expect("open legacy database");
        legacy.execute_batch(
            "CREATE TABLE spaces (id TEXT PRIMARY KEY, name TEXT NOT NULL, project TEXT NOT NULL, parent TEXT, head TEXT, vcpus INTEGER, mem_mib INTEGER, disk_mib INTEGER, created_at TEXT NOT NULL);
             CREATE TABLE ckpts (id TEXT PRIMARY KEY, space TEXT NOT NULL, project TEXT NOT NULL, parent TEXT, auto INTEGER NOT NULL, note TEXT NOT NULL, created_at TEXT NOT NULL);",
        ).expect("create old schema");
        legacy.execute(
            "INSERT INTO spaces VALUES (?1, 'source', 'project', NULL, NULL, 4, 2048, 8192, ?2)",
            params![space_id.to_string(), now],
        ).expect("insert sized source");
        for (id, source) in [(checkpoint_id, space_id), (orphan_id, Uuid::new_v4())] {
            legacy
                .execute(
                    "INSERT INTO ckpts VALUES (?1, ?2, 'project', NULL, 0, 'retained', ?3)",
                    params![id.to_string(), source.to_string(), now],
                )
                .expect("insert legacy checkpoint");
        }
        drop(legacy);

        let conn = open(&root).expect("migrate real database");
        let checkpoint = find_ckpt(&conn, checkpoint_id, "project").unwrap().unwrap();
        assert_eq!(
            (checkpoint.vcpus, checkpoint.mem_mib, checkpoint.disk_mib),
            (Some(4), Some(2048), Some(8192))
        );
        let orphan = find_ckpt(&conn, orphan_id, "project").unwrap().unwrap();
        assert_eq!(
            (orphan.vcpus, orphan.mem_mib, orphan.disk_mib),
            (None, None, None)
        );
        conn.execute(
            "UPDATE spaces SET vcpus = 8, mem_mib = 4096, disk_mib = 16384",
            [],
        )
        .unwrap();
        drop(conn);

        let conn = open(&root).expect("reapply migration without overwriting captured sizing");
        assert_eq!(
            find_ckpt(&conn, checkpoint_id, "project").unwrap(),
            Some(checkpoint.clone())
        );
        conn.execute("DELETE FROM spaces", []).unwrap();
        drop(conn);
        let conn = open(&root).expect("reopen without source");
        assert_eq!(
            find_ckpt(&conn, checkpoint_id, "project").unwrap(),
            Some(checkpoint)
        );
        assert_eq!(
            find_ckpt(&conn, orphan_id, "project").unwrap(),
            Some(orphan)
        );
        assert_eq!(find_ckpt(&conn, checkpoint_id, "foreign").unwrap(), None);
        drop(conn);
        fs::remove_dir_all(root).expect("remove migration root");
    }

    #[test]
    fn deadline_cancellation_reason_survives_repeated_cancel_and_reopen() {
        let root = root();
        let conn = open(&root).unwrap();
        let job = sample_job("project", Uuid::new_v4(), Uuid::new_v4(), JobState::Running);
        insert_job(&conn, &job).unwrap();
        let canceling = request_job_cancel(&conn, job.id, "project", Some("deadline exceeded"))
            .unwrap()
            .unwrap();
        assert_eq!(canceling.state, JobState::Canceling);
        assert_eq!(
            request_job_cancel(&conn, job.id, "project", None).unwrap(),
            Some(canceling.clone())
        );
        drop(conn);
        let conn = open(&root).unwrap();
        assert_eq!(get_job(&conn, job.id, "project").unwrap(), Some(canceling));
        drop(conn);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn create_user_round_trips_identity_and_membership() {
        let conn = db();
        let (user_id, project) =
            create_user(&conn, "  Alice@Example.COM ", "password-hash").expect("create user");
        assert_eq!(
            user_email(&conn, &user_id).unwrap().as_deref(),
            Some("alice@example.com")
        );
        assert_eq!(
            user_project(&conn, &user_id).unwrap(),
            Some(project.clone())
        );
        assert_eq!(
            find_user_by_email(&conn, "alice@example.com").unwrap(),
            Some((user_id.clone(), "password-hash".into()))
        );
        assert_eq!(project.len(), 12);
        assert!(project.bytes().all(|byte| byte.is_ascii_hexdigit()));
        let role: String = conn
            .query_row(
                "SELECT role FROM memberships WHERE user_id = ?1 AND project = ?2",
                params![user_id, project],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(role, "owner");
    }

    #[test]
    fn create_user_rejects_duplicate_email() {
        let conn = db();
        create_user(&conn, "duplicate@example.com", "first-hash").expect("first user");
        let result = create_user(&conn, "duplicate@example.com", "second-hash");
        assert!(matches!(
            result,
            Err(Error::Invalid(message))
                if message == "an account with this email already exists"
        ));
    }

    #[test]
    fn create_user_treats_case_variants_as_duplicate() {
        let conn = db();
        create_user(&conn, "Case@Example.com", "first-hash").expect("first user");
        assert!(create_user(&conn, " case@example.COM ", "second-hash").is_err());
    }

    #[test]
    fn find_user_by_email_is_case_insensitive() {
        let conn = db();
        let (user_id, _) =
            create_user(&conn, "Find@Example.com", "password-hash").expect("create user");
        let found = find_user_by_email(&conn, "  fInD@eXAMPLE.COM ")
            .expect("find user")
            .expect("user exists");
        assert_eq!(found, (user_id, "password-hash".into()));
    }

    #[test]
    fn lookup_session_returns_user_for_active_session() {
        let conn = db();
        let (user_id, _) =
            create_user(&conn, "session@example.com", "password-hash").expect("create user");
        create_session(&conn, "active-session", &user_id, 7).expect("create session");
        assert_eq!(
            lookup_session(&conn, "active-session").unwrap(),
            Some(user_id)
        );
        delete_session(&conn, "active-session").expect("delete session");
        assert!(lookup_session(&conn, "active-session").unwrap().is_none());
    }

    #[test]
    fn lookup_session_rejects_expired_session() {
        let conn = db();
        let (user_id, _) =
            create_user(&conn, "expired@example.com", "password-hash").expect("create user");
        let past = (Utc::now() - chrono::Duration::days(1)).to_rfc3339();
        conn.execute(
            "INSERT INTO sessions (id, user_id, created_at, expires_at) VALUES (?1, ?2, ?3, ?4)",
            params!["expired-session", user_id, past, past],
        )
        .unwrap();
        assert!(lookup_session(&conn, "expired-session").unwrap().is_none());
    }

    #[test]
    fn purge_expired_sessions_keeps_active_sessions() {
        let conn = db();
        let (user_id, _) =
            create_user(&conn, "purge@example.com", "password-hash").expect("create user");
        let now = Utc::now();
        let past = (now - chrono::Duration::days(1)).to_rfc3339();
        let future = (now + chrono::Duration::days(1)).to_rfc3339();
        conn.execute(
            "INSERT INTO sessions (id, user_id, created_at, expires_at) VALUES (?1, ?2, ?3, ?4)",
            params!["expired-session", user_id, past, past],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions (id, user_id, created_at, expires_at) VALUES (?1, ?2, ?3, ?4)",
            params!["active-session", user_id, now.to_rfc3339(), future],
        )
        .unwrap();
        assert_eq!(purge_expired_sessions(&conn).unwrap(), 1);
        assert!(lookup_session(&conn, "expired-session").unwrap().is_none());
        assert!(lookup_session(&conn, "active-session").unwrap().is_some());
    }

    #[test]
    fn create_user_rolls_back_when_membership_insert_fails() {
        let conn = db();
        conn.execute_batch(
            "CREATE TRIGGER reject_membership BEFORE INSERT ON memberships BEGIN SELECT RAISE(ABORT, 'membership insert blocked'); END;",
        )
        .unwrap();
        assert!(create_user(&conn, "rollback@example.com", "password-hash").is_err());
        let users: i64 = conn
            .query_row("SELECT COUNT(*) FROM users", [], |row| row.get(0))
            .unwrap();
        let memberships: i64 = conn
            .query_row("SELECT COUNT(*) FROM memberships", [], |row| row.get(0))
            .unwrap();
        assert_eq!(users, 0);
        assert_eq!(memberships, 0);
    }

    #[test]
    fn open_is_idempotent_and_restricts_database_permissions() {
        let root = root();
        drop(open(&root).expect("first open"));
        let conn = open(&root).expect("second open");
        let tables: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN ('spaces', 'ckpts', 'templates', 'jobs', 'projects', 'usage_events', 'users', 'memberships', 'sessions')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(tables, 9);
        let journal_mode: String = conn
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .unwrap();
        assert_eq!(journal_mode.to_ascii_lowercase(), "wal");
        let foreign_keys: i64 = conn
            .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
            .unwrap();
        assert_eq!(foreign_keys, 1);
        let mode = fs::metadata(root.join("shinu.db"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        for sidecar in ["shinu.db-wal", "shinu.db-shm"] {
            let sidecar_path = root.join(sidecar);
            if !sidecar_path.exists() {
                continue;
            }
            let sidecar_mode = fs::metadata(&sidecar_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(sidecar_mode, 0o600, "{sidecar}");
        }
        drop(conn);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn spaces_and_checkpoints_round_trip() {
        let conn = db();
        let (mut state, _, ckpt) = sample_state("alpha");
        state.spaces[0].expires_at = Some(Utc.timestamp_opt(1_800_000_000, 0).single().unwrap());
        let space = state.spaces[0].clone();
        store(&conn, &state).unwrap();
        assert_eq!(load(&conn).unwrap(), state);
        assert_eq!(find_space(&conn, "demo", "alpha").unwrap(), Some(space));
        assert_eq!(find_ckpt(&conn, ckpt.id, "alpha").unwrap(), Some(ckpt));
    }

    #[test]
    fn lease_expiry_rejects_zero_and_unrepresentable_ttl() {
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        assert!(matches!(
            lease_expiry(now, Some(0)),
            Err(Error::Invalid(message)) if message == "ttl_seconds must be greater than zero"
        ));
        assert!(matches!(
            lease_expiry(now, Some(u64::MAX)),
            Err(Error::Invalid(message)) if message.contains("out of range")
        ));
        assert_eq!(
            lease_expiry(now, Some(60)).unwrap(),
            Some(now + chrono::Duration::seconds(60))
        );
        assert_eq!(lease_expiry(now, None).unwrap(), None);
    }

    #[test]
    fn expired_space_claim_preserves_checkpoints_and_templates() {
        let conn = db();
        let now = Utc.timestamp_opt(1_700_000_100, 0).single().unwrap();
        let (mut state, space, checkpoint) = sample_state("alpha");
        let expires_at = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        state.spaces[0].expires_at = Some(expires_at);
        state.templates.push(Template {
            project: "alpha".into(),
            name: "release".into(),
            checkpoint: checkpoint.id,
            created_at: now,
        });
        store(&conn, &state).unwrap();

        let removed = claim_expired_space(&conn, space.id, "alpha", expires_at, now)
            .unwrap()
            .expect("expired space should be claimed");
        assert_eq!(removed.id, space.id);
        let remaining = load(&conn).unwrap();
        assert!(remaining.spaces.is_empty());
        assert_eq!(remaining.ckpts, vec![checkpoint]);
        assert_eq!(remaining.templates.len(), 1);
    }

    #[test]
    fn expired_space_claim_skips_active_jobs_and_changed_leases() {
        let now = Utc.timestamp_opt(1_700_000_100, 0).single().unwrap();
        let expires_at = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();

        let conn = db();
        let (mut state, space, _) = sample_state("alpha");
        state.spaces[0].expires_at = Some(expires_at);
        store(&conn, &state).unwrap();
        let active = sample_job("alpha", space.id, Uuid::new_v4(), JobState::Running);
        insert_job(&conn, &active).unwrap();
        assert!(
            claim_expired_space(&conn, space.id, "alpha", expires_at, now)
                .unwrap()
                .is_none()
        );
        assert!(find_space(&conn, "demo", "alpha").unwrap().is_some());

        let conn = db();
        let (mut state, space, _) = sample_state("alpha");
        let renewed = now + chrono::Duration::hours(1);
        state.spaces[0].expires_at = Some(renewed);
        store(&conn, &state).unwrap();
        assert!(
            claim_expired_space(&conn, space.id, "alpha", expires_at, now)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            find_space(&conn, "demo", "alpha")
                .unwrap()
                .and_then(|space| space.expires_at),
            Some(renewed)
        );
    }

    #[test]
    fn templates_round_trip_with_project_scoped_names_and_full_replacement() {
        let conn = db();
        let (alpha, alpha_space, alpha_ckpt) = sample_state("alpha");
        let (beta, beta_space, beta_ckpt) = sample_state("beta");
        let created_at = Utc.timestamp_opt(1_700_000_123, 0).single().unwrap();
        let state = State {
            spaces: vec![alpha_space, beta_space],
            ckpts: vec![alpha_ckpt.clone(), beta_ckpt.clone()],
            templates: vec![
                Template {
                    project: "alpha".into(),
                    name: "release".into(),
                    checkpoint: alpha_ckpt.id,
                    created_at,
                },
                Template {
                    project: "beta".into(),
                    name: "release".into(),
                    checkpoint: beta_ckpt.id,
                    created_at,
                },
            ],
        };
        assert_eq!(alpha.templates, Vec::<Template>::new());
        assert_eq!(beta.templates, Vec::<Template>::new());
        store(&conn, &state).expect("store templates");
        assert_eq!(load(&conn).expect("load templates"), state);

        let mut duplicate = state.clone();
        let duplicate_template = duplicate.templates[0].clone();
        duplicate.templates.push(duplicate_template);
        assert!(store(&conn, &duplicate).is_err());
        assert_eq!(load(&conn).expect("load after duplicate"), state);

        let mut replacement = state;
        replacement.templates.clear();
        store(&conn, &replacement).expect("replace templates");
        assert!(load(&conn).expect("load replacement").templates.is_empty());
    }

    #[test]
    fn template_name_validation_is_strict_and_byte_bounded() {
        let valid_long = "a".repeat(64);
        for name in ["a", "release-01", valid_long.as_str()] {
            validate_template_name(name).expect("valid template name");
        }
        let invalid_long = "a".repeat(65);
        for name in [
            "",
            "A",
            "release_name",
            "release name",
            "é",
            invalid_long.as_str(),
        ] {
            assert!(matches!(
                validate_template_name(name),
                Err(Error::Invalid(_))
            ));
        }
    }

    #[test]
    fn jobs_round_trip_and_project_lookup_is_private() {
        let conn = db();
        let space = Uuid::new_v4();
        let job = sample_job("alpha", space, Uuid::new_v4(), JobState::Starting);
        insert_job(&conn, &job).expect("insert job");

        assert_eq!(
            get_job(&conn, job.id, "alpha").expect("get job"),
            Some(job.clone())
        );
        assert!(
            get_job(&conn, job.id, "other")
                .expect("foreign get")
                .is_none()
        );
        assert_eq!(list_jobs(&conn, "alpha").expect("list jobs"), vec![job]);
        assert!(list_jobs(&conn, "other").expect("foreign list").is_empty());
    }

    #[test]
    fn jobs_transition_once_and_active_filters_are_strict() {
        let conn = db();
        let space = Uuid::new_v4();
        let starting = sample_job("alpha", space, Uuid::new_v4(), JobState::Starting);
        let running = sample_job("alpha", space, Uuid::new_v4(), JobState::Running);
        let canceling = sample_job("alpha", space, Uuid::new_v4(), JobState::Canceling);
        let exited = sample_job("alpha", space, Uuid::new_v4(), JobState::Exited);
        for job in [&starting, &running, &canceling, &exited] {
            insert_job(&conn, job).expect("insert active-filter job");
        }

        let active = active_jobs_by_space(&conn, space, "alpha").expect("space active jobs");
        assert_eq!(active.len(), 3);
        assert!(active.iter().all(|job| job.state.is_active()));
        assert_eq!(active_jobs_by_project(&conn, "alpha").unwrap().len(), 3);
        assert!(
            active_jobs_by_space(&conn, space, "other")
                .unwrap()
                .is_empty()
        );

        let transition = sample_job("alpha", space, Uuid::new_v4(), JobState::Starting);
        insert_job(&conn, &transition).expect("insert transition job");
        let running = set_job_running(&conn, transition.id, "alpha")
            .expect("set running")
            .expect("transition job");
        assert_eq!(running.state, JobState::Running);
        assert!(running.started_at.is_some());
        assert!(finish_job(&conn, transition.id, "alpha", JobState::Running, None, None).is_err());
        let canceling = request_job_cancel(&conn, transition.id, "alpha", None)
            .expect("request cancellation")
            .expect("transition job");
        assert_eq!(canceling.state, JobState::Canceling);
        let canceled = finish_job(
            &conn,
            transition.id,
            "alpha",
            JobState::Canceled,
            Some(130),
            Some("cancelled"),
        )
        .expect("finish canceled")
        .expect("transition job");
        assert_eq!(canceled.state, JobState::Canceled);
        assert_eq!(canceled.exit_code, Some(130));

        let loser = finish_job(
            &conn,
            transition.id,
            "alpha",
            JobState::Exited,
            Some(0),
            None,
        )
        .expect("losing terminal transition")
        .expect("transition job");
        assert_eq!(loser.state, JobState::Canceled);
        assert_eq!(loser.exit_code, Some(130));
        assert!(
            active_jobs_by_space(&conn, space, "alpha")
                .unwrap()
                .iter()
                .all(|job| job.id != transition.id)
        );
    }

    #[test]
    fn corrupt_persisted_job_state_is_a_conversion_error() {
        let conn = db();
        let space = Uuid::new_v4();
        let job = sample_job("alpha", space, Uuid::new_v4(), JobState::Starting);
        insert_job(&conn, &job).expect("insert job");
        conn.execute(
            "UPDATE jobs SET state = 'not-a-job-state' WHERE id = ?1",
            params![job.id.to_string()],
        )
        .expect("corrupt persisted state");

        assert!(get_job(&conn, job.id, "alpha").is_err());
    }

    #[test]
    fn checkpoint_snapshot_versions_round_trip() {
        let conn = db();
        let (mut state, _, unversioned) = sample_state("alpha");
        let mut versioned = unversioned.clone();
        versioned.id = Uuid::new_v4();
        versioned.snapshot_version = Some("10.0.0".into());
        versioned.note = "versioned".into();
        let versioned_id = versioned.id;
        state.ckpts.push(versioned);

        store(&conn, &state).unwrap();
        let loaded = load(&conn).unwrap();
        assert_eq!(loaded, state);
        assert_eq!(
            loaded
                .ckpts
                .iter()
                .find(|ckpt| ckpt.id == unversioned.id)
                .and_then(|ckpt| ckpt.snapshot_version.as_deref()),
            None
        );
        assert_eq!(
            loaded
                .ckpts
                .iter()
                .find(|ckpt| ckpt.id == versioned_id)
                .and_then(|ckpt| ckpt.snapshot_version.as_deref()),
            Some("10.0.0")
        );
    }

    #[test]
    fn lookups_hide_rows_from_other_projects() {
        let conn = db();
        let (state, _, ckpt) = sample_state("alpha");
        store(&conn, &state).unwrap();
        assert!(find_space(&conn, "demo", "other").unwrap().is_none());
        assert!(
            find_space(&conn, &state.spaces[0].id.to_string(), "other")
                .unwrap()
                .is_none()
        );
        assert!(find_ckpt(&conn, ckpt.id, "other").unwrap().is_none());
    }

    #[test]
    fn counts_spaces_are_project_scoped() {
        let conn = db();
        let (mut state, _, _) = sample_state("alpha");
        let (other, _, _) = sample_state("other");
        state.spaces.extend(other.spaces);
        store(&conn, &state).unwrap();
        assert_eq!(count_spaces(&conn, "alpha").unwrap(), 1);
        assert_eq!(count_spaces(&conn, "other").unwrap(), 1);
        assert_eq!(count_spaces(&conn, "missing").unwrap(), 0);
    }

    #[test]
    fn usage_summary_aggregates_known_kinds() {
        let conn = db();
        record_usage(&conn, "alpha", "space_created", None, 2).unwrap();
        record_usage(&conn, "alpha", "vm_seconds", None, 30).unwrap();
        record_usage(&conn, "alpha", "disk_mib_hour", None, 64).unwrap();
        record_usage(&conn, "alpha", "api_call", None, 5).unwrap();
        record_usage(&conn, "alpha", "future_kind", None, 1000).unwrap();
        let usage = usage_summary(&conn, "alpha", None, None).unwrap();
        assert_eq!(usage["project"], "alpha");
        assert_eq!(usage["spaces_created"], 2);
        assert_eq!(usage["vm_seconds"], 30);
        // 120 samples of 64 MiB at a 30-second period is exactly 64 MiB-hours.
        assert_eq!(usage["disk_mib_samples"], 64);
        let hours = usage["disk_mib_hour"].as_f64().expect("mib-hours");
        #[expect(
            clippy::cast_precision_loss,
            reason = "The assertion mirrors billing's fractional MiB-hour conversion."
        )]
        let expected = 64.0 * (shinu_core::USAGE_SAMPLE_SECS as f64 / 3600.0);
        assert!((hours - expected).abs() < 1e-9, "got {hours}");
        assert_eq!(usage["api_calls"], 5);
    }

    #[test]
    fn usage_summary_filters_inclusive_unix_ranges() {
        let conn = db();
        conn.execute(
            "INSERT INTO usage_events (project, kind, space, amount, \"at\") VALUES (?1, ?2, NULL, ?3, ?4)",
            params!["alpha", "vm_seconds", 10, 10],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO usage_events (project, kind, space, amount, \"at\") VALUES (?1, ?2, NULL, ?3, ?4)",
            params!["alpha", "vm_seconds", 20, 20],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO usage_events (project, kind, space, amount, \"at\") VALUES (?1, ?2, NULL, ?3, ?4)",
            params!["alpha", "vm_seconds", 30, 30],
        )
        .unwrap();
        assert_eq!(
            usage_summary(&conn, "alpha", Some(20), Some(20)).unwrap()["vm_seconds"],
            20
        );
        assert_eq!(
            usage_summary(&conn, "alpha", Some(20), Some(30)).unwrap()["vm_seconds"],
            50
        );
        assert_eq!(
            usage_summary(&conn, "alpha", Some(31), None).unwrap()["vm_seconds"],
            0
        );
    }

    #[test]
    fn migration_imports_rows_and_renames_json() {
        let root = root();
        let (state, _, _) = sample_state("alpha");
        fs::write(root.join("state.json"), serde_json::to_vec(&state).unwrap()).unwrap();
        let conn = db();
        assert!(migrate_from_json(&root, &conn).unwrap());
        assert!(!root.join("state.json").exists());
        assert!(root.join("state.json.migrated").exists());
        assert_eq!(load(&conn).unwrap(), state);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn migration_skips_database_with_existing_rows() {
        let root = root();
        let (existing, _, _) = sample_state("alpha");
        let (incoming, _, _) = sample_state("other");
        fs::write(
            root.join("state.json"),
            serde_json::to_vec(&incoming).unwrap(),
        )
        .unwrap();
        let conn = db();
        store(&conn, &existing).unwrap();
        assert!(!migrate_from_json(&root, &conn).unwrap());
        assert!(root.join("state.json").exists());
        assert_eq!(load(&conn).unwrap(), existing);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn migration_rolls_back_when_a_row_cannot_be_inserted() {
        let root = root();
        let (mut state, space, _) = sample_state("alpha");
        state.spaces.push(space);
        fs::write(root.join("state.json"), serde_json::to_vec(&state).unwrap()).unwrap();
        let conn = db();
        assert!(migrate_from_json(&root, &conn).is_err());
        assert_eq!(count_spaces(&conn, "alpha").unwrap(), 0);
        assert!(root.join("state.json").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn migration_reads_pre_project_state_files() {
        // The exact shape shinud wrote before multi-tenancy: no project,
        // image, head, sizing, or network fields. A deployed host upgrading
        // across that boundary must not brick on `missing field`.
        let root = root();
        let legacy = r#"{
          "spaces": [
            {
              "id": "9ae9f76a-0031-40a7-b620-a328298c35e7",
              "name": "05d48e52-e935-4009-ba1d-ece1aa240034",
              "owner": "0",
              "parent": null,
              "created_at": "2026-08-15T03:53:19.100581133Z"
            }
          ],
          "ckpts": [
            {
              "id": "0d18bb37-6cf1-4be3-8c2a-1f2f9d3a4b5c",
              "space": "9ae9f76a-0031-40a7-b620-a328298c35e7",
              "owner": "0",
              "note": "baseline",
              "created_at": "2026-08-15T04:00:00Z"
            }
          ]
        }"#;
        fs::write(root.join("state.json"), legacy).unwrap();
        let conn = db();
        assert!(migrate_from_json(&root, &conn).unwrap());
        let state = load(&conn).unwrap();
        assert_eq!(state.spaces.len(), 1);
        assert_eq!(state.spaces[0].project, "default");
        assert_eq!(state.spaces[0].image, Image::Void);
        assert_eq!(state.spaces[0].expires_at, None);
        assert_eq!(state.ckpts.len(), 1);
        assert_eq!(state.ckpts[0].project, "default");
        assert_eq!(state.ckpts[0].snapshot_version, None);
        assert!(state.templates.is_empty());
        assert!(
            find_space(&conn, "05d48e52-e935-4009-ba1d-ece1aa240034", "default")
                .unwrap()
                .is_some()
        );
        assert!(!root.join("state.json").exists());
        assert!(root.join("state.json.migrated").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn project_limits_resolve_overrides_and_defaults() {
        let conn = db();
        conn.execute(
            "INSERT INTO projects (project, max_spaces, max_disk_mib, max_running, api_per_min) VALUES ('alpha', 3, 2048, 1, 60)",
            [],
        )
        .unwrap();
        assert_eq!(
            project_limits(&conn, "alpha").unwrap(),
            Some((3, 2048, 1, 60))
        );
        assert!(project_limits(&conn, "missing").unwrap().is_none());
    }
    #[test]
    fn project_limit_writes_round_trip_null_zero_and_values() {
        let conn = db();
        let defaults = crate::quota::Limits::from_env();

        set_project_limits(&conn, "alpha", None, None, None, None).unwrap();
        let raw: (Option<i64>, Option<i64>, Option<i64>, Option<i64>) = conn
            .query_row(
                "SELECT max_spaces, max_disk_mib, max_running, api_per_min FROM projects WHERE project = 'alpha'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(raw, (None, None, None, None));
        assert_eq!(
            project_limit_overrides(&conn, "alpha").unwrap(),
            Some((None, None, None, None))
        );
        assert_eq!(
            project_limits(&conn, "alpha").unwrap(),
            Some((
                defaults.max_spaces,
                defaults.max_disk_mib,
                defaults.max_running,
                defaults.api_per_min
            ))
        );

        set_project_limits(&conn, "alpha", Some(0), Some(0), Some(0), Some(0)).unwrap();
        assert_eq!(
            project_limit_overrides(&conn, "alpha").unwrap(),
            Some((Some(0), Some(0), Some(0), Some(0)))
        );
        assert_eq!(project_limits(&conn, "alpha").unwrap(), Some((0, 0, 0, 0)));

        set_project_limits(&conn, "alpha", Some(7), Some(2048), Some(3), Some(600)).unwrap();
        assert_eq!(
            project_limits(&conn, "alpha").unwrap(),
            Some((7, 2048, 3, 600))
        );

        clear_project_limits(&conn, "alpha").unwrap();
        assert!(project_limit_overrides(&conn, "alpha").unwrap().is_none());
        assert!(project_limits(&conn, "alpha").unwrap().is_none());
    }

    #[test]
    fn device_code_enforces_single_use_expiry_and_poll_rate_limit() {
        let conn = db();
        let now = Utc::now();
        create_device_code(&conn, "hash-1", "ABCD-EFGH", 600).unwrap();

        let info = lookup_device_code_by_user_code(&conn, "ABCD-EFGH")
            .unwrap()
            .expect("info");
        assert_eq!(info.status, "pending");

        assert_eq!(
            poll_device_code(&conn, "hash-1", now, 2).unwrap(),
            DevicePollOutcome::Pending
        );
        // Immediate re-poll within min_interval triggers SlowDown
        assert_eq!(
            poll_device_code(&conn, "hash-1", now + chrono::Duration::seconds(1), 2).unwrap(),
            DevicePollOutcome::SlowDown
        );

        approve_device_code(&conn, "ABCD-EFGH", "user-1", "proj-1").unwrap();
        // Second approval fails (single-use)
        assert!(approve_device_code(&conn, "ABCD-EFGH", "user-1", "proj-1").is_err());

        // Poll after interval consumes the code
        assert_eq!(
            poll_device_code(&conn, "hash-1", now + chrono::Duration::seconds(3), 2).unwrap(),
            DevicePollOutcome::Approved {
                user_id: "user-1".into(),
                project: "proj-1".into(),
            }
        );
        // Subsequent poll sees Consumed
        assert_eq!(
            poll_device_code(&conn, "hash-1", now + chrono::Duration::seconds(6), 2).unwrap(),
            DevicePollOutcome::Consumed
        );

        // Expired code is rejected
        create_device_code(&conn, "hash-2", "WXYZ-2345", 600).unwrap();
        assert_eq!(
            poll_device_code(&conn, "hash-2", now + chrono::Duration::seconds(601), 2).unwrap(),
            DevicePollOutcome::Expired
        );

        // Denied code returns Denied
        create_device_code(&conn, "hash-3", "JKLM-6789", 600).unwrap();
        deny_device_code(&conn, "JKLM-6789").unwrap();
        assert_eq!(
            poll_device_code(&conn, "hash-3", now + chrono::Duration::seconds(3), 2).unwrap(),
            DevicePollOutcome::Denied
        );
    }

    #[test]
    fn cli_tokens_rotate_and_revoke_cleanly() {
        let conn = db();
        create_cli_token(
            &conn,
            "tok-id-1",
            "user-1",
            "proj-1",
            "at-hash-1",
            "rt-hash-1",
            3600,
            30,
        )
        .unwrap();

        let id = lookup_cli_access_token(&conn, "at-hash-1")
            .unwrap()
            .expect("active access token");
        assert_eq!(id.user_id, "user-1");
        assert_eq!(id.project, "proj-1");

        // Rotate refresh token
        let (rotated, _) =
            rotate_cli_refresh_token(&conn, "rt-hash-1", "at-hash-2", "rt-hash-2", 3600, 30)
                .unwrap()
                .expect("rotated");
        assert_eq!(rotated.id, "tok-id-1");

        // Old access & refresh tokens are now invalid
        assert!(
            lookup_cli_access_token(&conn, "at-hash-1")
                .unwrap()
                .is_none()
        );
        assert!(
            rotate_cli_refresh_token(&conn, "rt-hash-1", "at-hash-3", "rt-hash-3", 3600, 30)
                .unwrap()
                .is_none()
        );
        // New access token is valid
        assert!(
            lookup_cli_access_token(&conn, "at-hash-2")
                .unwrap()
                .is_some()
        );

        // Revocation invalidates both access and refresh tokens
        assert_eq!(revoke_cli_token(&conn, "rt-hash-2").unwrap(), 1);
        assert!(
            lookup_cli_access_token(&conn, "at-hash-2")
                .unwrap()
                .is_none()
        );
        assert!(
            rotate_cli_refresh_token(&conn, "rt-hash-2", "at-hash-4", "rt-hash-4", 3600, 30)
                .unwrap()
                .is_none()
        );
    }
}
