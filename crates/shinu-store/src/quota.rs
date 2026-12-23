//! Per-project resource ceilings and request throttling.
use shinu_core::{Error, Result};
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const DEFAULT_MAX_SPACES: u32 = 5;
const DEFAULT_MAX_DISK_MIB: u64 = 10_240;
const DEFAULT_MAX_RUNNING: u32 = 2;
const DEFAULT_API_PER_MIN: u32 = 120;
// These caps leave room for explicitly larger guests than the legacy
// defaults while keeping one tenant from exhausting a host by accident.
const DEFAULT_MAX_VCPUS: u32 = 16;
const DEFAULT_MAX_MEM_MIB: u32 = 32 * 1024;
const DEFAULT_PLAN_NAME: &str = "Starter";
const WINDOW: Duration = Duration::from_mins(1);

/// Deployment-level plan label and optional upgrade/support destinations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanConfig {
    pub name: String,
    pub upgrade_url: Option<String>,
    pub support_url: Option<String>,
}

impl Default for PlanConfig {
    fn default() -> Self {
        Self {
            name: DEFAULT_PLAN_NAME.to_owned(),
            upgrade_url: None,
            support_url: None,
        }
    }
}

fn sanitize_destination_url(raw: Option<String>) -> Option<String> {
    let trimmed = raw?.trim().to_owned();
    if trimmed.is_empty()
        || trimmed
            .bytes()
            .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
    {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("http://") || lower.starts_with("mailto:")
    {
        Some(trimmed)
    } else {
        None
    }
}

impl PlanConfig {
    pub fn from_env() -> Self {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    pub fn from_lookup<F>(lookup: F) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        let name = lookup("SHINU_PLAN_NAME")
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| DEFAULT_PLAN_NAME.to_owned());
        Self {
            name,
            upgrade_url: sanitize_destination_url(lookup("SHINU_UPGRADE_URL")),
            support_url: sanitize_destination_url(lookup("SHINU_SUPPORT_URL")),
        }
    }
}

/// Daemon-wide storage policy, validated once before accepting requests.
#[derive(Debug, Clone, Copy, Default)]
pub struct StoragePolicy {
    pub reserve_mib: Option<u64>,
    pub default_write_cap_mib: u64,
}

impl StoragePolicy {
    pub fn from_env() -> Result<Self> {
        let read = |key| match std::env::var(key) {
            Ok(value) => Ok(Some(value)),
            Err(std::env::VarError::NotPresent) => Ok(None),
            Err(error) => Err(Error::Invalid(format!("{key}: {error}"))),
        };
        let reserve = read("SHINU_SPACE_RESERVE_MIB")?;
        let cap = read("SHINU_SPACE_WRITE_CAP_MIB")?;
        Self::from_values(reserve.as_deref(), cap.as_deref())
    }

    pub fn from_values(reserve: Option<&str>, cap: Option<&str>) -> Result<Self> {
        let parse = |key, value: &str| {
            let value = value.trim();
            if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(Error::Invalid(format!(
                    "{key} must be unsigned decimal MiB"
                )));
            }
            value
                .parse::<u64>()
                .ok()
                .filter(|value| i64::try_from(*value).is_ok())
                .ok_or_else(|| Error::Invalid(format!("{key} exceeds signed 64-bit MiB")))
        };
        Ok(Self {
            reserve_mib: reserve
                .map(|value| parse("SHINU_SPACE_RESERVE_MIB", value))
                .transpose()?,
            default_write_cap_mib: cap
                .map(|value| parse("SHINU_SPACE_WRITE_CAP_MIB", value))
                .transpose()?
                .unwrap_or(0),
        })
    }

    /// Unknown samples reserve the nominal allocation until the next sweep.
    pub fn charge_mib(self, nominal: u64, exclusive: Option<u64>) -> u64 {
        self.reserve_mib
            .map_or(nominal, |reserve| exclusive.unwrap_or(nominal).max(reserve))
    }

    pub fn write_cap(self, explicit: Option<u64>) -> Result<u64> {
        let cap = explicit.unwrap_or(self.default_write_cap_mib);
        if i64::try_from(cap).is_err() {
            return Err(Error::Invalid(
                "write_cap_mib exceeds signed 64-bit MiB".into(),
            ));
        }
        Ok(cap)
    }
}

/// Sampled exclusive bytes; requests never walk every retained file's extents.
#[derive(Default)]
pub struct StorageAccounting {
    pub policy: StoragePolicy,
    samples: Mutex<HashMap<uuid::Uuid, u64>>,
}

impl StorageAccounting {
    pub fn exclusive(&self, id: uuid::Uuid) -> Option<u64> {
        self.samples
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&id)
            .copied()
    }

    pub fn record(&self, id: uuid::Uuid, bytes: u64) {
        self.samples
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(id, bytes);
    }

    pub fn retain(&self, state: &crate::state::State) {
        let live: std::collections::HashSet<_> = state
            .spaces
            .iter()
            .map(|space| space.id)
            .chain(state.ckpts.iter().map(|checkpoint| checkpoint.id))
            .collect();
        self.samples
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .retain(|id, _| live.contains(id));
    }
}

/// Resource ceilings applied to a project. The global environment provides `SaaS`
/// defaults and rejects zero; a zero is unlimited only when an individual
/// project row explicitly grants it, never through the environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub max_spaces: u32,
    pub max_disk_mib: u64,
    pub max_vcpus: u32,
    pub max_mem_mib: u32,
    pub max_running: u32,
    pub api_per_min: u32,
}

impl Limits {
    pub fn from_env() -> Self {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    fn from_lookup<F>(lookup: F) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        Self {
            max_spaces: positive_u32(&lookup, "SHINU_LIMIT_SPACES", DEFAULT_MAX_SPACES),
            max_disk_mib: positive_u64(&lookup, "SHINU_LIMIT_DISK_MIB", DEFAULT_MAX_DISK_MIB),
            max_vcpus: positive_u32(&lookup, "SHINU_LIMIT_VCPUS", DEFAULT_MAX_VCPUS),
            max_mem_mib: positive_u32(&lookup, "SHINU_LIMIT_MEM_MIB", DEFAULT_MAX_MEM_MIB),
            max_running: positive_u32(&lookup, "SHINU_LIMIT_RUNNING", DEFAULT_MAX_RUNNING),
            api_per_min: positive_u32(&lookup, "SHINU_LIMIT_API_PER_MIN", DEFAULT_API_PER_MIN),
        }
    }
}

fn positive_u32<F>(lookup: &F, key: &str, default: u32) -> u32
where
    F: Fn(&str) -> Option<String>,
{
    lookup(key)
        .and_then(|value| value.trim().parse::<u32>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(default)
}

fn positive_u64<F>(lookup: &F, key: &str, default: u64) -> u64
where
    F: Fn(&str) -> Option<String>,
{
    lookup(key)
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(default)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RateLimitExceeded {
    pub limit: u32,
    pub retry_after_secs: u64,
    pub message: String,
}

pub struct RateLimiter {
    requests: Mutex<HashMap<String, VecDeque<Instant>>>,
}

impl RateLimiter {
    pub fn new() -> Self {
        Self {
            requests: Mutex::new(HashMap::new()),
        }
    }

    pub fn check(&self, project: &str, per_min: u32) -> Result<()> {
        self.check_with_retry(project, per_min)
            .map_err(|exceeded| Error::Quota(exceeded.message))
    }

    pub fn check_with_retry(
        &self,
        project: &str,
        per_min: u32,
    ) -> std::result::Result<(), RateLimitExceeded> {
        self.check_at_with_retry(project, per_min, Instant::now())
    }

    #[cfg(test)]
    fn check_at(&self, project: &str, per_min: u32, now: Instant) -> Result<()> {
        self.check_at_with_retry(project, per_min, now)
            .map_err(|exceeded| Error::Quota(exceeded.message))
    }

    fn check_at_with_retry(
        &self,
        project: &str,
        per_min: u32,
        now: Instant,
    ) -> std::result::Result<(), RateLimitExceeded> {
        if per_min == 0 {
            return Ok(());
        }

        let mut requests = self
            .requests
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        // Sweep all queues so inactive projects do not retain stale entries.
        for timestamps in requests.values_mut() {
            while timestamps.front().is_some_and(|at| {
                now.checked_duration_since(*at)
                    .is_some_and(|elapsed| elapsed >= WINDOW)
            }) {
                timestamps.pop_front();
            }
        }
        requests.retain(|_, timestamps| !timestamps.is_empty());

        let timestamps = requests.entry(project.to_owned()).or_default();
        if timestamps.len() >= per_min as usize {
            let oldest = timestamps.front().copied().unwrap_or(now);
            let elapsed = now.saturating_duration_since(oldest);
            let remaining = WINDOW.saturating_sub(elapsed);
            let retry_after_secs =
                (remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0)).max(1);
            return Err(RateLimitExceeded {
                limit: per_min,
                retry_after_secs,
                message: format!("rate limit exceeded: {per_min} requests per minute"),
            });
        }

        timestamps.push_back(now);
        Ok(())
    }
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self::new()
    }
}

pub fn check_space_limit(current_spaces: u32, limits: &Limits) -> Result<()> {
    if limits.max_spaces != 0 && current_spaces >= limits.max_spaces {
        return Err(Error::Quota(format!(
            "space limit reached ({current_spaces}/{}); delete a space to free capacity",
            limits.max_spaces
        )));
    }
    Ok(())
}

pub fn check_vcpu_limit(requested: u32, limits: &Limits) -> Result<()> {
    if requested > limits.max_vcpus {
        return Err(Error::Quota(format!(
            "vcpus limit exceeded (requested {requested}, cap {})",
            limits.max_vcpus
        )));
    }
    Ok(())
}

pub fn check_mem_limit(requested: u32, limits: &Limits) -> Result<()> {
    if requested > limits.max_mem_mib {
        return Err(Error::Quota(format!(
            "memory limit exceeded (requested {requested} MiB, cap {} MiB)",
            limits.max_mem_mib
        )));
    }
    Ok(())
}

pub fn check_disk_limit(current_mib: u64, adding_mib: u64, limits: &Limits) -> Result<()> {
    if limits.max_disk_mib == 0 {
        return Ok(());
    }
    let projected_mib = current_mib.saturating_add(adding_mib);
    if projected_mib > limits.max_disk_mib {
        return Err(Error::Quota(format!(
            "disk limit exceeded (requested total {projected_mib} MiB, cap {} MiB; current {current_mib}, adding {adding_mib})",
            limits.max_disk_mib
        )));
    }
    Ok(())
}

pub fn check_running_limit(current_running: u32, limits: &Limits) -> Result<()> {
    if limits.max_running != 0 && current_running >= limits.max_running {
        return Err(Error::Quota(format!(
            "running VM limit reached ({current_running}/{}); stop a VM to free capacity",
            limits.max_running
        )));
    }
    Ok(())
}

#[cfg(test)]
mod quota_tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn limits_default_values_are_conservative() {
        let limits = Limits::from_lookup(|_| None);
        assert_eq!(limits.max_spaces, 5);
        assert_eq!(limits.max_disk_mib, 10_240);
        assert_eq!(limits.max_vcpus, 16);
        assert_eq!(limits.max_mem_mib, 32 * 1024);
        assert_eq!(limits.max_running, 2);
        assert_eq!(limits.api_per_min, 120);
    }

    #[test]
    fn limits_environment_values_override_defaults() {
        let limits = Limits::from_lookup(|key| {
            Some(
                match key {
                    "SHINU_LIMIT_SPACES" => "9",
                    "SHINU_LIMIT_DISK_MIB" => "20480",
                    "SHINU_LIMIT_VCPUS" => "8",
                    "SHINU_LIMIT_MEM_MIB" => "16384",
                    "SHINU_LIMIT_RUNNING" => "4",
                    "SHINU_LIMIT_API_PER_MIN" => "600",
                    _ => return None,
                }
                .to_owned(),
            )
        });
        assert_eq!(limits.max_spaces, 9);
        assert_eq!(limits.max_disk_mib, 20_480);
        assert_eq!(limits.max_vcpus, 8);
        assert_eq!(limits.max_mem_mib, 16_384);
        assert_eq!(limits.max_running, 4);
        assert_eq!(limits.api_per_min, 600);
    }

    #[test]
    fn invalid_or_empty_environment_values_use_defaults() {
        let limits = Limits::from_lookup(|key| {
            Some(
                match key {
                    "SHINU_LIMIT_SPACES" => "not-a-number",
                    "SHINU_LIMIT_DISK_MIB" => " ",
                    "SHINU_LIMIT_RUNNING" => "-1",
                    "SHINU_LIMIT_API_PER_MIN" => "-1",
                    "SHINU_LIMIT_VCPUS" => "0",
                    "SHINU_LIMIT_MEM_MIB" => " ",
                    _ => return None,
                }
                .to_owned(),
            )
        });
        assert_eq!(limits, Limits::from_lookup(|_| None));
    }

    #[test]
    fn zero_environment_values_use_saas_defaults() {
        let limits = Limits::from_lookup(|key| {
            Some(
                match key {
                    "SHINU_LIMIT_SPACES"
                    | "SHINU_LIMIT_DISK_MIB"
                    | "SHINU_LIMIT_RUNNING"
                    | "SHINU_LIMIT_API_PER_MIN" => "0",
                    _ => return None,
                }
                .to_owned(),
            )
        });
        assert_eq!(limits.max_spaces, 5);
        assert_eq!(limits.max_disk_mib, 10_240);
        assert_eq!(limits.max_running, 2);
        assert_eq!(limits.api_per_min, 120);
    }

    #[test]
    fn project_zero_limits_are_unlimited() {
        let limits = Limits {
            max_spaces: 0,
            max_disk_mib: 0,
            max_running: 0,
            api_per_min: 0,
            ..Limits::from_lookup(|_| None)
        };
        assert!(check_space_limit(u32::MAX, &limits).is_ok());
        assert!(check_disk_limit(u64::MAX, u64::MAX, &limits).is_ok());
        assert!(check_running_limit(u32::MAX, &limits).is_ok());

        let limiter = RateLimiter::new();
        for _ in 0..100 {
            assert!(limiter.check("demo", limits.api_per_min).is_ok());
        }
        let requests = limiter
            .requests
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        assert!(requests.is_empty());
    }

    #[test]
    fn space_limit_rejects_boundary_and_allows_below() {
        let limits = Limits {
            max_spaces: 5,
            ..Limits::from_lookup(|_| None)
        };
        assert!(check_space_limit(4, &limits).is_ok());
        assert!(matches!(
            check_space_limit(5, &limits),
            Err(Error::Quota(message)) if message.contains("5/5")
        ));
    }

    #[test]
    fn disk_limit_allows_exact_cap_and_rejects_above() {
        let limits = Limits {
            max_disk_mib: 100,
            ..Limits::from_lookup(|_| None)
        };
        // The cap is inclusive: a 100 MiB allowance has to permit exactly
        // 100 MiB, or the advertised number is never actually reachable.
        assert!(check_disk_limit(90, 10, &limits).is_ok());
        assert!(matches!(
            check_disk_limit(90, 11, &limits),
            Err(Error::Quota(message)) if message.contains("100")
        ));
    }

    #[test]
    fn vcpu_limit_allows_exact_cap_and_rejects_above() {
        let limits = Limits {
            max_vcpus: 4,
            ..Limits::from_lookup(|_| None)
        };
        assert!(check_vcpu_limit(4, &limits).is_ok());
        assert!(matches!(
            check_vcpu_limit(5, &limits),
            Err(Error::Quota(message))
                if message.contains("requested 5") && message.contains("cap 4")
        ));
    }

    #[test]
    fn memory_limit_allows_exact_cap_and_rejects_above() {
        let limits = Limits {
            max_mem_mib: 1024,
            ..Limits::from_lookup(|_| None)
        };
        assert!(check_mem_limit(1024, &limits).is_ok());
        assert!(matches!(
            check_mem_limit(1025, &limits),
            Err(Error::Quota(message))
                if message.contains("requested 1025") && message.contains("cap 1024")
        ));
    }

    #[test]
    fn running_limit_rejects_boundary_and_allows_below() {
        let limits = Limits {
            max_running: 2,
            ..Limits::from_lookup(|_| None)
        };
        assert!(check_running_limit(1, &limits).is_ok());
        assert!(matches!(
            check_running_limit(2, &limits),
            Err(Error::Quota(message)) if message.contains("2/2")
        ));
    }

    #[test]
    fn rate_limiter_rejects_calls_over_the_window_budget() {
        let limiter = RateLimiter::new();
        assert!(limiter.check("demo", 2).is_ok());
        assert!(limiter.check("demo", 2).is_ok());
        assert!(matches!(
            limiter.check("demo", 2),
            Err(Error::Quota(message))
                if message == "rate limit exceeded: 2 requests per minute"
        ));
    }

    #[test]
    fn rate_limiter_allows_a_call_after_the_window_slides() {
        let limiter = RateLimiter::new();
        let first = Instant::now();
        assert!(limiter.check_at("demo", 1, first).is_ok());
        assert!(
            limiter
                .check_at("demo", 1, first + Duration::from_secs(59))
                .is_err()
        );
        assert!(
            limiter
                .check_at("demo", 1, first + Duration::from_mins(1))
                .is_ok()
        );
    }

    #[test]
    fn rate_limiter_removes_expired_entries() {
        let limiter = RateLimiter::new();
        let first = Instant::now();
        assert!(limiter.check_at("stale", 1, first).is_ok());
        assert!(
            limiter
                .check_at("active", 1, first + Duration::from_secs(61))
                .is_ok()
        );
        let requests = limiter
            .requests
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        assert!(!requests.contains_key("stale"));
        assert_eq!(requests.get("active").map(|times| times.len()), Some(1));
    }

    #[test]
    fn rate_limiter_reports_retry_after_seconds_rounded_up() {
        let limiter = RateLimiter::new();
        let first = Instant::now();
        assert!(limiter.check_at_with_retry("demo", 1, first).is_ok());

        let err = limiter
            .check_at_with_retry("demo", 1, first + Duration::from_millis(10_200))
            .unwrap_err();
        assert_eq!(err.limit, 1);
        assert_eq!(err.retry_after_secs, 50);

        let err_tail = limiter
            .check_at_with_retry("demo", 1, first + Duration::from_millis(59_900))
            .unwrap_err();
        assert_eq!(err_tail.retry_after_secs, 1);
    }

    #[test]
    fn plan_config_defaults_and_sanitizes_urls() {
        let default_plan = PlanConfig::from_lookup(|_| None);
        assert_eq!(default_plan.name, "Starter");
        assert_eq!(default_plan.upgrade_url, None);
        assert_eq!(default_plan.support_url, None);

        let configured = PlanConfig::from_lookup(|key| {
            Some(
                match key {
                    "SHINU_PLAN_NAME" => "  Team  ",
                    "SHINU_UPGRADE_URL" => "https://billing.example.com/upgrade",
                    "SHINU_SUPPORT_URL" => "mailto:support@example.com",
                    _ => return None,
                }
                .to_owned(),
            )
        });
        assert_eq!(configured.name, "Team");
        assert_eq!(
            configured.upgrade_url.as_deref(),
            Some("https://billing.example.com/upgrade")
        );
        assert_eq!(
            configured.support_url.as_deref(),
            Some("mailto:support@example.com")
        );

        let unsafe_urls = PlanConfig::from_lookup(|key| {
            Some(
                match key {
                    "SHINU_PLAN_NAME" => "   ",
                    "SHINU_UPGRADE_URL" => "javascript:alert(1)",
                    "SHINU_SUPPORT_URL" => "https://example.com\r\nX-Bad: 1",
                    _ => return None,
                }
                .to_owned(),
            )
        });
        assert_eq!(unsafe_urls.name, "Starter");
        assert_eq!(unsafe_urls.upgrade_url, None);
        assert_eq!(unsafe_urls.support_url, None);
    }

    #[test]
    fn space_and_running_limits_omit_dead_end_upgrade_copy() {
        let limits = Limits {
            max_spaces: 5,
            max_running: 2,
            ..Limits::from_lookup(|_| None)
        };
        let space_err = check_space_limit(5, &limits).unwrap_err().to_string();
        assert!(!space_err.contains("upgrade"));
        let running_err = check_running_limit(2, &limits).unwrap_err().to_string();
        assert!(!running_err.contains("upgrade"));
    }
}

#[cfg(test)]
mod storage_tests {
    use super::StoragePolicy;

    #[test]
    fn reserve_accounting_preserves_nominal_when_unset() {
        let legacy = StoragePolicy::from_values(None, None).unwrap();
        assert_eq!(legacy.charge_mib(102_400, Some(150)), 102_400);
        let reserved = StoragePolicy::from_values(Some("20480"), Some("20480")).unwrap();
        assert_eq!(reserved.charge_mib(102_400, Some(150)), 20_480);
        assert_eq!(reserved.charge_mib(102_400, Some(30_000)), 30_000);
        assert_eq!(reserved.charge_mib(102_400, None), 102_400);
    }

    #[test]
    fn cap_defaults_and_explicit_zero_are_distinct() {
        let legacy = StoragePolicy::from_values(None, None).unwrap();
        assert_eq!(legacy.write_cap(None).unwrap(), 0);
        let policy = StoragePolicy::from_values(Some(" 0 "), Some("20480")).unwrap();
        assert_eq!(policy.write_cap(None).unwrap(), 20_480);
        assert_eq!(policy.write_cap(Some(0)).unwrap(), 0);
        assert_eq!(policy.write_cap(Some(42)).unwrap(), 42);
        for invalid in ["", "-1", "+1", "1MiB", "1.5", "18446744073709551615"] {
            assert!(StoragePolicy::from_values(Some(invalid), None).is_err());
            assert!(StoragePolicy::from_values(None, Some(invalid)).is_err());
        }
    }
}
