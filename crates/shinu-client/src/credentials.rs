//! Endpoint-keyed local credential storage with `0600` permissions.

use crate::{Error, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::env;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process;
use std::time::{SystemTime, UNIX_EPOCH};

/// Environment variable overriding the default credentials file location.
pub const CREDENTIALS_FILE_ENV: &str = "SHINU_CREDENTIALS_FILE";

/// Credentials stored for a single Shinu endpoint.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredCredential {
    pub access_token: String,
    pub refresh_token: String,
    #[serde(default)]
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub project: Option<String>,
}

impl fmt::Debug for StoredCredential {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StoredCredential")
            .field("access_token", &"<redacted>")
            .field("refresh_token", &"<redacted>")
            .field("expires_at", &self.expires_at)
            .field("email", &self.email)
            .field("project", &self.project)
            .finish()
    }
}

/// On-disk credential store keyed by canonical endpoint URL.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialStore {
    #[serde(default)]
    pub default_endpoint: Option<String>,
    #[serde(default)]
    pub endpoints: BTreeMap<String, StoredCredential>,
}

impl fmt::Debug for CredentialStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CredentialStore")
            .field("default_endpoint", &self.default_endpoint)
            .field("endpoints", &self.endpoints)
            .finish()
    }
}

/// Resolve the user-private credentials file path.
///
/// Honors `SHINU_CREDENTIALS_FILE`, then `$XDG_CONFIG_HOME/shinu/credentials.json`,
/// then `$HOME/.config/shinu/credentials.json`.
pub fn default_credentials_path() -> Result<PathBuf> {
    if let Ok(path) = env::var(CREDENTIALS_FILE_ENV)
        && !path.trim().is_empty()
    {
        return Ok(PathBuf::from(path));
    }
    if let Ok(xdg) = env::var("XDG_CONFIG_HOME")
        && !xdg.trim().is_empty()
    {
        return Ok(PathBuf::from(xdg).join("shinu").join("credentials.json"));
    }
    let home = env::var("HOME")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            Error::invalid("cannot determine credentials path: HOME and XDG_CONFIG_HOME are unset")
        })?;
    Ok(PathBuf::from(home)
        .join(".config")
        .join("shinu")
        .join("credentials.json"))
}

/// Load a credential store from disk, returning an empty store if the file does not exist.
pub fn load_store(path: &Path) -> Result<CredentialStore> {
    match fs::read_to_string(path) {
        Ok(contents) => serde_json::from_str(&contents).map_err(|error| {
            Error::invalid(format!(
                "could not parse credentials file {}: {error}",
                path.display()
            ))
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(CredentialStore::default())
        }
        Err(error) => Err(Error::Io(error)),
    }
}

/// Atomically persist a credential store with `0600` file permissions.
pub fn save_store(path: &Path, store: &CredentialStore) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
    }

    let encoded = serde_json::to_string_pretty(store)
        .map_err(|error| Error::invalid(format!("could not serialize credentials: {error}")))?;

    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("credentials.json");
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();

    let mut temp_path = None;
    let mut temp_file = None;
    for attempt in 0..16 {
        let candidate = parent.join(format!(
            ".{file_name}.tmp-{}-{nanos}-{attempt}",
            process::id()
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&candidate)
        {
            Ok(file) => {
                temp_path = Some(candidate);
                temp_file = Some(file);
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(Error::Io(error)),
        }
    }

    let temp_path =
        temp_path.ok_or_else(|| Error::invalid("could not allocate temporary credentials file"))?;
    let mut temp_file =
        temp_file.ok_or_else(|| Error::invalid("could not open temporary credentials file"))?;

    let write_result = (|| -> Result<()> {
        temp_file.set_permissions(fs::Permissions::from_mode(0o600))?;
        temp_file.write_all(encoded.as_bytes())?;
        temp_file.write_all(b"\n")?;
        temp_file.sync_all()?;
        Ok(())
    })();

    if let Err(error) = write_result {
        let _ = fs::remove_file(&temp_path);
        return Err(error);
    }
    drop(temp_file);

    if let Err(error) = fs::rename(&temp_path, path) {
        let _ = fs::remove_file(&temp_path);
        return Err(Error::Io(error));
    }
    Ok(())
}

/// Insert or update the credential for one endpoint and persist with `0600` permissions.
pub fn save_credential(
    path: &Path,
    endpoint_key: &str,
    credential: StoredCredential,
    set_default: bool,
) -> Result<()> {
    let mut store = load_store(path)?;
    store.endpoints.insert(endpoint_key.to_owned(), credential);
    if set_default || store.default_endpoint.is_none() {
        store.default_endpoint = Some(endpoint_key.to_owned());
    }
    save_store(path, &store)
}

/// Remove the credential for one endpoint, updating `default_endpoint` if needed.
pub fn remove_credential(path: &Path, endpoint_key: &str) -> Result<Option<StoredCredential>> {
    let mut store = load_store(path)?;
    let removed = store.endpoints.remove(endpoint_key);
    if store.default_endpoint.as_deref() == Some(endpoint_key) {
        store.default_endpoint = store.endpoints.keys().next().cloned();
    }
    if removed.is_some() || path.exists() {
        save_store(path, &store)?;
    }
    Ok(removed)
}
