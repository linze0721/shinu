//! Synchronous HTTP/1.1 + HTTPS/TLS transport shared by the CLI and MCP entry points.
//!
//! This crate deliberately stops at the transport boundary. Callers own JSON
//! command payloads, response presentation, and any protocol layered on top of
//! HTTP. Body readers accept callbacks so a caller can stream bytes without
//! first collecting the response.

pub mod credentials;

pub use credentials::{
    CREDENTIALS_FILE_ENV, CredentialStore, StoredCredential, default_credentials_path, load_store,
    remove_credential, save_credential, save_store,
};

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use rustls::ClientConfig;
use rustls::ClientConnection;
use rustls::RootCertStore;
use rustls::StreamOwned;
use rustls_pki_types::ServerName;
use serde_json::{Value, json};
use std::borrow::Cow;
use std::env;
use std::fmt;
use std::io::{self, BufRead, BufReader, Cursor, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::thread;
use std::time::Duration;

/// The endpoint used when `SHINU_ENDPOINT` is not configured.
pub const DEFAULT_ENDPOINT: &str = "http://127.0.0.1:7878";
const MAX_RAW_RESPONSE_HEADERS: usize = 64 * 1024;
const BODY_BUFFER_SIZE: usize = 8192;
const PROACTIVE_REFRESH_WINDOW_SECS: i64 = 60;

/// Errors returned by the shared transport.
#[derive(Debug)]
pub enum Error {
    /// An operating-system I/O error.
    Io(io::Error),
    /// A TCP or TLS connection error with the destination retained for diagnostics.
    Connect {
        authority: String,
        source: io::Error,
    },
    /// A malformed endpoint, response, or body framing condition.
    Invalid(String),
    /// A non-successful HTTP response, retaining its body for presentation.
    Http { status: u16, body: Vec<u8> },
}

impl Error {
    /// Construct a transport validation error.
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid(message.into())
    }

    /// Construct an error for a non-successful HTTP response.
    pub fn http(status: u16, body: Vec<u8>) -> Self {
        Self::Http { status, body }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => fmt::Display::fmt(error, formatter),
            Self::Connect { authority, source } => {
                write!(formatter, "could not connect to {authority}: {source}")
            }
            Self::Invalid(message) => formatter.write_str(message),
            Self::Http { status, body } => formatter.write_str(&http_error(*status, body)),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Connect { source, .. } => Some(source),
            Self::Invalid(_) | Self::Http { .. } => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<String> for Error {
    fn from(message: String) -> Self {
        Self::Invalid(message)
    }
}

/// Result type used by transport operations.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Return the configured endpoint string, using the standard local default.
pub fn endpoint_value_from_env() -> String {
    env::var("SHINU_ENDPOINT")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_ENDPOINT.to_owned())
}

/// Return the configured endpoint string without treating an explicitly empty
/// environment value as missing.
pub fn endpoint_value_from_env_preserving_empty() -> String {
    env::var("SHINU_ENDPOINT").unwrap_or_else(|_| DEFAULT_ENDPOINT.to_owned())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scheme {
    Http,
    Https,
}

impl Scheme {
    const fn default_port(self) -> u16 {
        match self {
            Self::Http => 80,
            Self::Https => 443,
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
        }
    }
}

/// Parsed HTTP or HTTPS endpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    scheme: Scheme,
    host: String,
    authority: String,
    port: u16,
    base_path: String,
}

impl Endpoint {
    /// Parse an endpoint using the CLI's established error wording.
    pub fn parse(input: &str) -> Result<Self> {
        Self::parse_inner(input, false)
    }

    /// Parse an endpoint using the MCP environment variable's established
    /// error wording.
    pub fn parse_environment(input: &str) -> Result<Self> {
        Self::parse_inner(input, true)
    }

    /// Read `SHINU_ENDPOINT`, falling back to [`DEFAULT_ENDPOINT`].
    pub fn from_env() -> Result<Self> {
        Self::parse_environment(&endpoint_value_from_env())
    }

    fn parse_inner(input: &str, environment_wording: bool) -> Result<Self> {
        let input = input.trim();
        let field = if environment_wording {
            "SHINU_ENDPOINT"
        } else {
            "endpoint"
        };
        if input.is_empty() {
            return Err(Error::invalid(format!("{field} must not be empty")));
        }
        if input
            .bytes()
            .any(|byte| byte.is_ascii_control() || byte.is_ascii_whitespace())
        {
            return Err(Error::invalid(if environment_wording {
                "SHINU_ENDPOINT must not contain whitespace or control characters".to_owned()
            } else {
                "endpoint must not contain whitespace or control characters".to_owned()
            }));
        }
        let (scheme, remainder) = if let Some(value) = input.strip_prefix("https://") {
            (Scheme::Https, value)
        } else if let Some(value) = input.strip_prefix("http://") {
            (Scheme::Http, value)
        } else if input.contains("://") {
            return Err(Error::invalid(format!(
                "{field} must use the http:// or https:// scheme"
            )));
        } else {
            (Scheme::Http, input)
        };
        let (authority, path) = remainder
            .split_once('/')
            .map_or((remainder, ""), |(authority, path)| (authority, path));
        if path
            .bytes()
            .any(|byte| byte.is_ascii_control() || byte.is_ascii_whitespace())
        {
            return Err(Error::invalid(if environment_wording {
                "SHINU_ENDPOINT must not contain whitespace or control characters".to_owned()
            } else {
                "endpoint must not contain whitespace or control characters".to_owned()
            }));
        }
        if authority.is_empty()
            || authority
                .bytes()
                .any(|byte| byte.is_ascii_control() || byte.is_ascii_whitespace())
        {
            return Err(Error::invalid(if environment_wording {
                "SHINU_ENDPOINT must contain a host".to_owned()
            } else {
                "endpoint must contain a valid host".to_owned()
            }));
        }

        let default_port = scheme.default_port();
        let (host, port) = if authority.starts_with('[') {
            let end = authority
                .find(']')
                .ok_or_else(|| Error::invalid("IPv6 endpoint is missing the closing ']'"))?;
            let host = &authority[1..end];
            if host.is_empty() {
                return Err(Error::invalid(if environment_wording {
                    "SHINU_ENDPOINT host must not be empty".to_owned()
                } else {
                    "endpoint host must not be empty".to_owned()
                }));
            }
            let suffix = &authority[end + 1..];
            let port = if suffix.is_empty() {
                default_port
            } else {
                let port = suffix.strip_prefix(':').ok_or_else(|| {
                    Error::invalid(if environment_wording {
                        "invalid SHINU_ENDPOINT port".to_owned()
                    } else {
                        "invalid endpoint port".to_owned()
                    })
                })?;
                parse_port(port, environment_wording)?
            };
            (host.to_owned(), port)
        } else if authority.matches(':').count() > 1 {
            return Err(Error::invalid(if environment_wording {
                "IPv6 SHINU_ENDPOINT values must use bracket notation, for example http://[::1]:7878".to_owned()
            } else {
                "IPv6 endpoints must use bracket notation, for example http://[::1]:7878".to_owned()
            }));
        } else if let Some((host, port)) = authority.rsplit_once(':') {
            if host.is_empty() {
                return Err(Error::invalid(if environment_wording {
                    "SHINU_ENDPOINT host must not be empty".to_owned()
                } else {
                    "endpoint host must not be empty".to_owned()
                }));
            }
            (host.to_owned(), parse_port(port, environment_wording)?)
        } else {
            (authority.to_owned(), default_port)
        };

        let base_path = if path.is_empty() {
            String::new()
        } else {
            let trimmed = path.trim_matches('/');
            if trimmed.is_empty() {
                String::new()
            } else {
                format!("/{trimmed}")
            }
        };
        Ok(Self {
            scheme,
            host,
            authority: authority.to_owned(),
            port,
            base_path,
        })
    }

    /// Return whether this endpoint uses HTTPS/TLS.
    pub const fn is_https(&self) -> bool {
        matches!(self.scheme, Scheme::Https)
    }

    /// Return the host used to establish the TCP connection and TLS SNI.
    pub fn host(&self) -> &str {
        &self.host
    }

    /// Return the original authority used in the HTTP `Host` header.
    pub fn authority(&self) -> &str {
        &self.authority
    }

    /// Return the parsed TCP port.
    pub const fn port(&self) -> u16 {
        self.port
    }

    /// Return a normalized canonical URL used as the credential-store key.
    pub fn canonical_url(&self) -> String {
        let host = self.host.to_ascii_lowercase();
        let host_part = if host.contains(':') {
            format!("[{host}]")
        } else {
            host
        };
        let port_part = if self.port == self.scheme.default_port() {
            String::new()
        } else {
            format!(":{}", self.port)
        };
        format!(
            "{}://{}{}{}",
            self.scheme.as_str(),
            host_part,
            port_part,
            self.base_path
        )
    }

    /// Build a full browser URL for a relative path on this endpoint.
    pub fn url_for(&self, path: &str) -> String {
        let target = self.target(path);
        format!("{}://{}{}", self.scheme.as_str(), self.authority, target)
    }

    /// Join a request path to the endpoint's optional base path.
    pub fn target<'a>(&self, path: &'a str) -> Cow<'a, str> {
        if self.base_path.is_empty() && path.starts_with('/') {
            return Cow::Borrowed(path);
        }
        let mut target = String::with_capacity(self.base_path.len() + path.len() + 1);
        target.push_str(&self.base_path);
        if !path.starts_with('/') {
            target.push('/');
        }
        target.push_str(path);
        Cow::Owned(target)
    }

    /// Return the address accepted by [`TcpStream::connect`].
    pub fn connect_address(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

fn parse_port(value: &str, environment_wording: bool) -> Result<u16> {
    let port = value.parse::<u16>().map_err(|_| {
        Error::invalid(if environment_wording {
            format!("invalid SHINU_ENDPOINT port {value:?}")
        } else {
            format!("invalid endpoint port {value:?}")
        })
    })?;
    if port == 0 {
        return Err(Error::invalid(if environment_wording {
            "SHINU_ENDPOINT port must be between 1 and 65535".to_owned()
        } else {
            "endpoint port must be between 1 and 65535".to_owned()
        }));
    }
    Ok(port)
}

/// Build a rustls client configuration backed by the operating system's root certificates.
pub fn system_tls_config() -> Result<Arc<ClientConfig>> {
    let native = rustls_native_certs::load_native_certs();
    let mut roots = RootCertStore::empty();
    let mut loaded = 0usize;
    for cert in native.certs {
        if roots.add(cert).is_ok() {
            loaded += 1;
        }
    }
    if loaded == 0 {
        let detail = native
            .errors
            .first()
            .map(ToString::to_string)
            .unwrap_or_else(|| "no system root certificates found".to_owned());
        return Err(Error::invalid(format!(
            "could not load system TLS root certificates: {detail}"
        )));
    }
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| {
            Error::invalid(format!(
                "could not configure TLS protocol versions: {error}"
            ))
        })?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

/// A synchronous network stream, either plain TCP (`http://`) or TLS (`https://`).
pub enum TransportStream {
    Plain(TcpStream),
    Tls(Box<StreamOwned<ClientConnection, TcpStream>>),
}

impl Read for TransportStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain(stream) => stream.read(buf),
            Self::Tls(stream) => stream.read(buf),
        }
    }
}

impl Write for TransportStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(stream) => stream.write(buf),
            Self::Tls(stream) => stream.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Plain(stream) => stream.flush(),
            Self::Tls(stream) => stream.flush(),
        }
    }
}

impl TransportStream {
    fn connect(endpoint: &Endpoint, tls_config: Option<&Arc<ClientConfig>>) -> Result<Self> {
        let tcp =
            TcpStream::connect(endpoint.connect_address()).map_err(|source| Error::Connect {
                authority: endpoint.authority.clone(),
                source,
            })?;
        if !endpoint.is_https() {
            return Ok(Self::Plain(tcp));
        }

        let config = match tls_config {
            Some(config) => Arc::clone(config),
            None => system_tls_config()?,
        };
        let server_name = ServerName::try_from(endpoint.host.clone())
            .map_err(|_| Error::invalid(format!("invalid TLS server name {:?}", endpoint.host)))?;
        let connection = ClientConnection::new(config, server_name).map_err(|error| {
            Error::invalid(format!("could not initialize TLS connection: {error}"))
        })?;
        let mut tls = StreamOwned::new(connection, tcp);
        // Complete the TLS handshake up front so certificate errors surface
        // cleanly as connection errors before any request bytes are written.
        while tls.conn.is_handshaking() {
            tls.conn
                .complete_io(&mut tls.sock)
                .map_err(|source| Error::Connect {
                    authority: endpoint.authority.clone(),
                    source,
                })?;
        }
        Ok(Self::Tls(Box::new(tls)))
    }

    /// Forward bytes bidirectionally between a local TCP client (such as VNC)
    /// and this remote HTTP/HTTPS tunnel stream without half-closing sockets.
    pub fn proxy_bidirectional(self, mut local: TcpStream) -> std::result::Result<(), String> {
        match self {
            Self::Plain(mut remote) => {
                let mut client_reader = local
                    .try_clone()
                    .map_err(|error| format!("could not clone VNC client stream: {error}"))?;
                let mut remote_writer = remote
                    .try_clone()
                    .map_err(|error| format!("could not clone VNC endpoint stream: {error}"))?;
                let stop_client_reader = Arc::new(AtomicBool::new(false));
                let stop_client_reader_thread = Arc::clone(&stop_client_reader);
                let client_thread = thread::spawn(move || {
                    // Do not half-close either socket: Firecracker's vsock multiplexer treats that as closing both directions.
                    if client_reader
                        .set_read_timeout(Some(Duration::from_millis(100)))
                        .is_err()
                    {
                        return;
                    }
                    let mut buffer = [0u8; 64 * 1024];
                    loop {
                        match client_reader.read(&mut buffer) {
                            Ok(0) => break,
                            Ok(count) => {
                                if remote_writer.write_all(&buffer[..count]).is_err() {
                                    break;
                                }
                            }
                            Err(error)
                                if matches!(
                                    error.kind(),
                                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                                ) =>
                            {
                                if stop_client_reader_thread.load(Ordering::Acquire) {
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                });

                let mut buffer = [0u8; 64 * 1024];
                loop {
                    match remote.read(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(count) => {
                            if local.write_all(&buffer[..count]).is_err() {
                                break;
                            }
                        }
                    }
                }
                stop_client_reader.store(true, Ordering::Release);
                let _ = client_thread.join();
                Ok(())
            }
            Self::Tls(mut remote) => {
                let mut client_reader = local
                    .try_clone()
                    .map_err(|error| format!("could not clone VNC client stream: {error}"))?;
                remote
                    .sock
                    .set_read_timeout(Some(Duration::from_millis(10)))
                    .map_err(|error| format!("could not configure TLS tunnel timeout: {error}"))?;
                let stop_client_reader = Arc::new(AtomicBool::new(false));
                let stop_client_reader_thread = Arc::clone(&stop_client_reader);
                let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(32);
                let client_thread = thread::spawn(move || {
                    if client_reader
                        .set_read_timeout(Some(Duration::from_millis(100)))
                        .is_err()
                    {
                        return;
                    }
                    let mut buffer = [0u8; 64 * 1024];
                    loop {
                        match client_reader.read(&mut buffer) {
                            Ok(0) => break,
                            Ok(count) => {
                                if tx.send(buffer[..count].to_vec()).is_err() {
                                    break;
                                }
                            }
                            Err(error)
                                if matches!(
                                    error.kind(),
                                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                                ) =>
                            {
                                if stop_client_reader_thread.load(Ordering::Acquire) {
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                });

                let mut buffer = [0u8; 64 * 1024];
                let mut local_closed = false;
                loop {
                    let mut wrote = false;
                    loop {
                        match rx.try_recv() {
                            Ok(chunk) => {
                                if remote.write_all(&chunk).is_err() {
                                    local_closed = true;
                                    break;
                                }
                                wrote = true;
                            }
                            Err(mpsc::TryRecvError::Empty) => break,
                            Err(mpsc::TryRecvError::Disconnected) => {
                                local_closed = true;
                                break;
                            }
                        }
                    }
                    if wrote && remote.flush().is_err() {
                        break;
                    }
                    if local_closed {
                        break;
                    }
                    match remote.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(count) => {
                            if local.write_all(&buffer[..count]).is_err() {
                                break;
                            }
                        }
                        Err(error)
                            if matches!(
                                error.kind(),
                                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                            ) => {}
                        Err(_) => break,
                    }
                }
                stop_client_reader.store(true, Ordering::Release);
                drop(rx);
                let _ = client_thread.join();
                Ok(())
            }
        }
    }
}

struct RefreshState {
    access_token: String,
    refresh_token: String,
    expires_at: Option<DateTime<Utc>>,
    email: Option<String>,
    project: Option<String>,
    credentials_path: Option<PathBuf>,
    endpoint_key: String,
}

#[derive(Clone)]
enum AuthState {
    Static(String),
    Refreshable(Arc<Mutex<RefreshState>>),
}

/// A bearer-authenticated HTTP/HTTPS client with optional automatic token refresh.
#[derive(Clone)]
pub struct Client {
    endpoint: Endpoint,
    auth: AuthState,
    tls_config: Option<Arc<ClientConfig>>,
}

impl fmt::Debug for Client {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let refreshable = matches!(self.auth, AuthState::Refreshable(_));
        formatter
            .debug_struct("Client")
            .field("endpoint", &self.endpoint)
            .field("token", &"<redacted>")
            .field("refreshable", &refreshable)
            .finish_non_exhaustive()
    }
}

impl Client {
    /// Construct a client for an already-parsed endpoint and static bearer token.
    pub fn new(endpoint: Endpoint, token: impl Into<String>) -> Result<Self> {
        let token = token.into();
        validate_bearer_token(&token)?;
        Ok(Self {
            endpoint,
            auth: AuthState::Static(token),
            tls_config: None,
        })
    }

    /// Construct a client backed by refreshable credentials persisted on disk.
    pub fn with_stored_credential(
        endpoint: Endpoint,
        credential: StoredCredential,
        credentials_path: Option<PathBuf>,
    ) -> Result<Self> {
        validate_bearer_token(&credential.access_token)?;
        if credential.refresh_token.is_empty()
            || credential
                .refresh_token
                .bytes()
                .any(|byte| byte == b'\r' || byte == b'\n')
        {
            return Err(Error::invalid("stored refresh token is invalid"));
        }
        let endpoint_key = endpoint.canonical_url();
        Ok(Self {
            endpoint,
            auth: AuthState::Refreshable(Arc::new(Mutex::new(RefreshState {
                access_token: credential.access_token,
                refresh_token: credential.refresh_token,
                expires_at: credential.expires_at,
                email: credential.email,
                project: credential.project,
                credentials_path,
                endpoint_key,
            }))),
            tls_config: None,
        })
    }

    /// Resolve a client using standard precedence:
    /// explicit CLI flags > environment variables > stored credentials.
    pub fn resolve(
        explicit_endpoint: Option<String>,
        explicit_token: Option<String>,
        env_endpoint: Option<String>,
        env_token: Option<String>,
        environment_wording: bool,
    ) -> Result<Self> {
        let explicit_or_env_token = explicit_token
            .filter(|value| !value.is_empty())
            .or_else(|| env_token.filter(|value| !value.is_empty()));

        if let Some(token) = explicit_or_env_token {
            if environment_wording && token.bytes().any(|byte| byte == b'\r' || byte == b'\n') {
                return Err(Error::invalid(
                    "SHINU_TOKEN must not contain carriage returns or newlines",
                ));
            }
            let raw_endpoint = explicit_endpoint
                .or(env_endpoint)
                .unwrap_or_else(|| DEFAULT_ENDPOINT.to_owned());
            let endpoint = Endpoint::parse_inner(&raw_endpoint, environment_wording)?;
            return Self::new(endpoint, token);
        }

        let credentials_path = default_credentials_path().ok();
        let store = credentials_path
            .as_deref()
            .and_then(|path| load_store(path).ok())
            .unwrap_or_default();

        let raw_endpoint = explicit_endpoint
            .or_else(|| env_endpoint.filter(|value| !value.trim().is_empty()))
            .or_else(|| store.default_endpoint.clone())
            .unwrap_or_else(|| DEFAULT_ENDPOINT.to_owned());
        let endpoint = Endpoint::parse_inner(&raw_endpoint, environment_wording)?;
        let key = endpoint.canonical_url();

        if let Some(credential) = store.endpoints.get(&key).cloned() {
            return Self::with_stored_credential(endpoint, credential, credentials_path);
        }

        Err(Error::invalid(if environment_wording {
            "SHINU_TOKEN is not configured and no stored credentials exist for this endpoint; run `shinu login` or set SHINU_TOKEN"
        } else {
            "missing credentials; run `shinu login` or set SHINU_TOKEN / --token"
        }))
    }

    /// Override the TLS client configuration (primarily for tests with custom CA roots).
    #[must_use]
    pub fn with_tls_config(mut self, config: Arc<ClientConfig>) -> Self {
        self.tls_config = Some(config);
        self
    }

    /// Return the parsed endpoint for this client.
    pub const fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// Return whether this client is backed by refreshable stored credentials.
    pub const fn is_refreshable(&self) -> bool {
        matches!(self.auth, AuthState::Refreshable(_))
    }

    fn current_token(&self, allow_proactive_refresh: bool) -> Result<String> {
        match &self.auth {
            AuthState::Static(token) => Ok(token.clone()),
            AuthState::Refreshable(state_lock) => {
                let mut state = state_lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let should_refresh = allow_proactive_refresh
                    && state.expires_at.is_some_and(|expires_at| {
                        expires_at
                            <= Utc::now() + ChronoDuration::seconds(PROACTIVE_REFRESH_WINDOW_SECS)
                    });
                if should_refresh {
                    self.perform_refresh_locked(&mut state)?;
                }
                Ok(state.access_token.clone())
            }
        }
    }

    /// Attempt to refresh credentials after receiving an HTTP `401` for `failed_token`.
    ///
    /// Returns `Ok(true)` if fresh credentials are now available and the caller
    /// should retry the request once, or `Ok(false)` if this client uses a static
    /// token.
    pub fn refresh_after_unauthorized(&self, failed_token: Option<&str>) -> Result<bool> {
        let AuthState::Refreshable(state_lock) = &self.auth else {
            return Ok(false);
        };
        let mut state = state_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(failed) = failed_token
            && state.access_token != failed
        {
            // Another concurrent caller already refreshed the token.
            return Ok(true);
        }
        self.perform_refresh_locked(&mut state)?;
        Ok(true)
    }

    fn perform_refresh_locked(&self, state: &mut RefreshState) -> Result<()> {
        let body = serde_json::to_vec(&json!({ "refresh_token": state.refresh_token })).map_err(
            |error| Error::invalid(format!("could not encode refresh request: {error}")),
        )?;
        let response = request_public_raw(
            &self.endpoint,
            "POST",
            "/v1/auth/refresh",
            Some(&body),
            self.tls_config.as_ref(),
        )?;
        let response = response.into_success()?;
        let payload: Value = serde_json::from_slice(&response.body).map_err(|error| {
            Error::invalid(format!("invalid JSON in token refresh response: {error}"))
        })?;
        let access_token = payload
            .get("access_token")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::invalid("token refresh response is missing access_token"))?
            .to_owned();
        let refresh_token = payload
            .get("refresh_token")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::invalid("token refresh response is missing refresh_token"))?
            .to_owned();
        validate_bearer_token(&access_token)?;
        let expires_at = payload
            .get("expires_at")
            .and_then(Value::as_str)
            .map(|raw| {
                DateTime::parse_from_rfc3339(raw)
                    .map(|dt| dt.with_timezone(&Utc))
                    .map_err(|error| {
                        Error::invalid(format!("invalid expires_at in refresh response: {error}"))
                    })
            })
            .transpose()?;
        if let Some(email) = payload.get("email").and_then(Value::as_str) {
            state.email = Some(email.to_owned());
        }
        if let Some(project) = payload.get("project").and_then(Value::as_str) {
            state.project = Some(project.to_owned());
        }
        state.access_token = access_token;
        state.refresh_token = refresh_token;
        state.expires_at = expires_at;

        if let Some(path) = &state.credentials_path {
            save_credential(
                path,
                &state.endpoint_key,
                StoredCredential {
                    access_token: state.access_token.clone(),
                    refresh_token: state.refresh_token.clone(),
                    expires_at: state.expires_at,
                    email: state.email.clone(),
                    project: state.project.clone(),
                },
                false,
            )?;
        }
        Ok(())
    }

    /// Send a request with an optional raw body and collect its response body.
    pub fn request(&self, method: &str, path: &str, body: Option<&[u8]>) -> Result<Response> {
        let mut response = self.open_request(method, path, body)?;
        let body = response.read_body()?;
        Ok(Response {
            status: response.head.status,
            headers: response.head.headers,
            body,
        })
    }

    /// Send a request, returning an error for any non-2xx response.
    pub fn request_checked(
        &self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
    ) -> Result<Response> {
        self.request(method, path, body)?.into_success()
    }

    /// Send a request, require a 2xx response, and decode it as UTF-8.
    pub fn request_text(&self, method: &str, path: &str, body: Option<&[u8]>) -> Result<String> {
        let response = self.request_checked(method, path, body)?;
        body_text(&response.body)
    }

    /// Start a request and parse its response head while retaining a buffered
    /// reader for streaming the response body. Automatically refreshes an
    /// expired CLI access token and retries once on HTTP `401`.
    pub fn open_request(
        &self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
    ) -> Result<ResponseStream> {
        let content_length = match body {
            Some(bytes) => u64::try_from(bytes.len())
                .map_err(|_| Error::invalid("request body is too large"))?,
            None => 0,
        };
        let (token, mut stream) =
            self.start_request_with_token(method, path, content_length, body.is_some())?;
        if let Some(body) = body {
            stream.write_all(body)?;
        }
        stream.flush()?;
        let response = Self::read_response(stream)?;
        if response.head().status == 401 && self.refresh_after_unauthorized(Some(&token))? {
            drop(response);
            let (_, mut retry_stream) =
                self.start_request_with_token(method, path, content_length, body.is_some())?;
            if let Some(body) = body {
                retry_stream.write_all(body)?;
            }
            retry_stream.flush()?;
            return Self::read_response(retry_stream);
        }
        Ok(response)
    }

    /// Write only the request head and return the connected stream.
    ///
    /// This primitive is used for uploads whose body is copied directly from a
    /// file, so the upload never has to be collected in memory.
    pub fn start_request(
        &self,
        method: &str,
        path: &str,
        content_length: u64,
        json_body: bool,
    ) -> Result<TransportStream> {
        let (_, stream) = self.start_request_with_token(method, path, content_length, json_body)?;
        Ok(stream)
    }

    fn start_request_with_token(
        &self,
        method: &str,
        path: &str,
        content_length: u64,
        json_body: bool,
    ) -> Result<(String, TransportStream)> {
        let token = self.current_token(true)?;
        let mut stream = TransportStream::connect(&self.endpoint, self.tls_config.as_ref())?;
        write_request_head(
            &mut stream,
            &self.endpoint,
            Some(&token),
            method,
            path,
            content_length,
            json_body,
        )?;
        Ok((token, stream))
    }

    /// Parse a response from a stream after the request body has been sent.
    pub fn read_response(stream: TransportStream) -> Result<ResponseStream> {
        let mut reader = BufReader::new(stream);
        let head = read_response_head(&mut reader)?;
        Ok(ResponseStream { head, reader })
    }

    /// Send a request and parse its head without buffering payload bytes.
    ///
    /// Unlike [`Self::open_request`], this returns the raw stream so a caller
    /// that upgrades into a bidirectional protocol (such as VNC) can preserve
    /// every payload byte after the HTTP header.
    pub fn open_raw_request(
        &self,
        method: &str,
        path: &str,
    ) -> Result<(TransportStream, ResponseHead)> {
        let (token, mut stream) = self.start_request_with_token(method, path, 0, false)?;
        stream.flush()?;
        let head = read_raw_response_head(&mut stream)?;
        if head.status == 401 && self.refresh_after_unauthorized(Some(&token))? {
            drop(stream);
            let (_, mut retry_stream) = self.start_request_with_token(method, path, 0, false)?;
            retry_stream.flush()?;
            let retry_head = read_raw_response_head(&mut retry_stream)?;
            return Ok((retry_stream, retry_head));
        }
        Ok((stream, head))
    }
}

fn read_raw_response_head(stream: &mut TransportStream) -> Result<ResponseHead> {
    let mut head_bytes = Vec::new();
    let mut byte = [0u8; 1];
    while head_bytes.len() < MAX_RAW_RESPONSE_HEADERS {
        let count = stream.read(&mut byte)?;
        if count == 0 {
            return Err(Error::invalid(
                "HTTP response ended before the response headers",
            ));
        }
        head_bytes.push(byte[0]);
        if head_bytes.ends_with(b"\r\n\r\n") {
            let mut cursor = Cursor::new(head_bytes);
            return read_response_head(&mut cursor);
        }
    }
    Err(Error::invalid("HTTP response headers exceed 64 KiB"))
}

/// Send an unauthenticated HTTP/HTTPS request (used for device auth, refresh, and revoke).
pub fn request_public(
    endpoint: &Endpoint,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
) -> Result<Response> {
    request_public_raw(endpoint, method, path, body, None)
}

/// Send an unauthenticated HTTP/HTTPS request with an optional custom TLS configuration.
pub fn request_public_with_tls(
    endpoint: &Endpoint,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    tls_config: Option<&Arc<ClientConfig>>,
) -> Result<Response> {
    request_public_raw(endpoint, method, path, body, tls_config)
}

fn request_public_raw(
    endpoint: &Endpoint,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    tls_config: Option<&Arc<ClientConfig>>,
) -> Result<Response> {
    let content_length = match body {
        Some(bytes) => {
            u64::try_from(bytes.len()).map_err(|_| Error::invalid("request body is too large"))?
        }
        None => 0,
    };
    let mut stream = TransportStream::connect(endpoint, tls_config)?;
    write_request_head(
        &mut stream,
        endpoint,
        None,
        method,
        path,
        content_length,
        body.is_some(),
    )?;
    if let Some(body) = body {
        stream.write_all(body)?;
    }
    stream.flush()?;
    let mut response = Client::read_response(stream)?;
    let body = response.read_body()?;
    Ok(Response {
        status: response.head.status,
        headers: response.head.headers,
        body,
    })
}

fn validate_bearer_token(token: &str) -> Result<()> {
    if token.is_empty() {
        return Err(Error::invalid(
            "missing bearer token; run `shinu login` or set SHINU_TOKEN / --token",
        ));
    }
    if token.bytes().any(|byte| byte == b'\r' || byte == b'\n') {
        return Err(Error::invalid(
            "token must not contain carriage returns or newlines",
        ));
    }
    Ok(())
}

fn write_request_head(
    writer: &mut impl Write,
    endpoint: &Endpoint,
    token: Option<&str>,
    method: &str,
    path: &str,
    content_length: u64,
    json_body: bool,
) -> io::Result<()> {
    let target = endpoint.target(path);
    let content_type = if json_body {
        "Content-Type: application/json\r\n"
    } else {
        ""
    };
    if let Some(token) = token {
        write!(
            writer,
            "{method} {target} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n{content_type}Content-Length: {content_length}\r\n\r\n",
            endpoint.authority
        )
    } else {
        write!(
            writer,
            "{method} {target} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n{content_type}Content-Length: {content_length}\r\n\r\n",
            endpoint.authority
        )
    }
}

/// Parsed response status and headers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResponseHead {
    /// HTTP status code.
    pub status: u16,
    /// Header names are normalized to lowercase; values retain their text.
    pub headers: Vec<(String, String)>,
}

impl ResponseHead {
    /// Find a header by case-insensitive name.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header_name, _)| header_name.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// Return whether `Transfer-Encoding` contains `chunked`.
    pub fn is_chunked(&self) -> bool {
        self.header("transfer-encoding").is_some_and(|value| {
            value
                .split(',')
                .any(|encoding| encoding.trim().eq_ignore_ascii_case("chunked"))
        })
    }

    /// Return whether the response has a 2xx status.
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// Parse the optional `Content-Length` header.
    pub fn content_length(&self) -> Result<Option<usize>> {
        self.header("content-length")
            .map(|value| {
                value
                    .parse::<usize>()
                    .map_err(|error| Error::invalid(format!("invalid Content-Length: {error}")))
            })
            .transpose()
    }
}

/// A response whose body can be consumed incrementally.
pub struct ResponseStream {
    head: ResponseHead,
    reader: BufReader<TransportStream>,
}

impl ResponseStream {
    /// Return the parsed response head.
    pub const fn head(&self) -> &ResponseHead {
        &self.head
    }

    /// Collect the response body according to its framing headers.
    pub fn read_body(&mut self) -> Result<Vec<u8>> {
        read_body(&mut self.reader, &self.head)
    }

    /// Stream body fragments to a callback without collecting the body.
    pub fn stream_body<F>(&mut self, on_chunk: F) -> Result<u64>
    where
        F: FnMut(&[u8]) -> Result<()>,
    {
        stream_body(&mut self.reader, &self.head, on_chunk)
    }

    /// Recover the buffered reader and parsed head for a caller that needs
    /// lower-level access after consuming no payload bytes.
    pub fn into_parts(self) -> (BufReader<TransportStream>, ResponseHead) {
        (self.reader, self.head)
    }
}

/// A fully collected HTTP response.
#[derive(Debug, PartialEq, Eq)]
pub struct Response {
    /// HTTP status code.
    pub status: u16,
    /// Header names are normalized to lowercase; values retain their text.
    pub headers: Vec<(String, String)>,
    /// Response payload bytes.
    pub body: Vec<u8>,
}

impl Response {
    /// Return whether the response has a 2xx status.
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// Convert a non-2xx response into the shared HTTP error representation.
    pub fn into_success(self) -> Result<Self> {
        if self.is_success() {
            Ok(self)
        } else {
            Err(Error::http(self.status, self.body))
        }
    }
}

/// Read a response status line and headers from a buffered reader.
pub fn read_response_head<R: BufRead + ?Sized>(reader: &mut R) -> Result<ResponseHead> {
    let mut status_line = String::new();
    if reader.read_line(&mut status_line)? == 0 {
        return Err(Error::invalid("HTTP response ended before the status line"));
    }
    let status = parse_status_line(&status_line)?;
    let mut headers = Vec::new();
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Err(Error::invalid("HTTP response ended before the headers"));
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| Error::invalid("malformed HTTP response header"))?;
        headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
    }
    Ok(ResponseHead { status, headers })
}

fn parse_status_line(line: &str) -> Result<u16> {
    let mut fields = line.trim_end_matches(&['\r', '\n'][..]).splitn(3, ' ');
    let version = fields.next().unwrap_or_default();
    if !version.starts_with("HTTP/1.") {
        return Err(Error::invalid(format!(
            "unsupported HTTP status line: {line:?}"
        )));
    }
    let code = fields
        .next()
        .ok_or_else(|| Error::invalid("HTTP status line is missing a status code"))?;
    if code.len() != 3 || !code.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(Error::invalid(format!(
            "invalid HTTP status code: {code:?}"
        )));
    }
    let status = code
        .parse::<u16>()
        .map_err(|error| Error::invalid(format!("invalid HTTP status code: {error}")))?;
    if !(100..=599).contains(&status) {
        return Err(Error::invalid(format!(
            "invalid HTTP status code: {status}"
        )));
    }
    Ok(status)
}

/// Collect a body framed by chunked transfer encoding, Content-Length, or
/// connection close.
pub fn read_body<R: BufRead + ?Sized>(reader: &mut R, head: &ResponseHead) -> Result<Vec<u8>> {
    if head.is_chunked() {
        let mut body = Vec::new();
        stream_chunked(reader, &mut |chunk| {
            body.try_reserve(chunk.len())
                .map_err(|_| Error::invalid("HTTP response body is too large"))?;
            body.extend_from_slice(chunk);
            Ok(())
        })?;
        return Ok(body);
    }
    if let Some(length) = head.content_length()? {
        let mut body = Vec::new();
        body.try_reserve_exact(length)
            .map_err(|_| Error::invalid("HTTP response body is too large"))?;
        body.resize(length, 0);
        reader.read_exact(&mut body)?;
        return Ok(body);
    }
    let mut body = Vec::new();
    reader.read_to_end(&mut body)?;
    Ok(body)
}

/// Stream a body framed by chunked transfer encoding, Content-Length, or
/// connection close to a generic callback.
pub fn stream_body<R, F>(reader: &mut R, head: &ResponseHead, mut on_chunk: F) -> Result<u64>
where
    R: BufRead + ?Sized,
    F: FnMut(&[u8]) -> Result<()>,
{
    let mut total = 0u64;
    let mut deliver = |chunk: &[u8]| {
        total = total
            .checked_add(
                u64::try_from(chunk.len())
                    .map_err(|_| Error::invalid("HTTP response body is too large"))?,
            )
            .ok_or_else(|| Error::invalid("HTTP response body is too large"))?;
        on_chunk(chunk)
    };
    if head.is_chunked() {
        stream_chunked(reader, &mut deliver)?;
    } else if let Some(length) = head.content_length()? {
        let mut remaining = length;
        let mut buffer = [0u8; BODY_BUFFER_SIZE];
        while remaining > 0 {
            let amount = remaining.min(buffer.len());
            let count = reader.read(&mut buffer[..amount])?;
            if count == 0 {
                return Err(Error::invalid(
                    "HTTP response body ended before Content-Length",
                ));
            }
            deliver(&buffer[..count])?;
            remaining -= count;
        }
    } else {
        let mut buffer = [0u8; BODY_BUFFER_SIZE];
        loop {
            let count = reader.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            deliver(&buffer[..count])?;
        }
    }
    Ok(total)
}

fn stream_chunked<R, F>(reader: &mut R, on_chunk: &mut F) -> Result<()>
where
    R: BufRead + ?Sized,
    F: FnMut(&[u8]) -> Result<()>,
{
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Err(Error::invalid(
                "chunked HTTP body ended before a chunk size",
            ));
        }
        let size_text = line
            .trim_end_matches(&['\r', '\n'][..])
            .split(';')
            .next()
            .unwrap_or_default()
            .trim();
        let size = usize::from_str_radix(size_text, 16).map_err(|error| {
            Error::invalid(format!("invalid chunk size {size_text:?}: {error}"))
        })?;
        if size == 0 {
            loop {
                line.clear();
                if reader.read_line(&mut line)? == 0 {
                    return Err(Error::invalid("chunked HTTP body ended before trailers"));
                }
                if line == "\r\n" || line == "\n" {
                    return Ok(());
                }
            }
        }

        let mut remaining = size;
        let mut buffer = [0u8; BODY_BUFFER_SIZE];
        while remaining > 0 {
            let amount = remaining.min(buffer.len());
            reader.read_exact(&mut buffer[..amount])?;
            on_chunk(&buffer[..amount])?;
            remaining -= amount;
        }
        let mut line_end = [0u8; 2];
        reader.read_exact(&mut line_end)?;
        if line_end != *b"\r\n" {
            return Err(Error::invalid("chunked HTTP body is missing its CRLF"));
        }
    }
}

/// Decode a response body as UTF-8 using the shared client wording.
pub fn body_text(body: &[u8]) -> Result<String> {
    std::str::from_utf8(body)
        .map(str::to_owned)
        .map_err(|error| Error::invalid(format!("HTTP response was not valid UTF-8: {error}")))
}

/// Format an HTTP failure while retaining JSON daemon error messages.
pub fn http_error(status: u16, body: &[u8]) -> String {
    if let Ok(value) = serde_json::from_slice::<Value>(body)
        && let Some(message) = value.get("error").and_then(Value::as_str)
    {
        return format!("HTTP {status}: {message}");
    }
    let detail = String::from_utf8_lossy(body);
    let detail = detail.trim();
    if detail.is_empty() {
        format!("HTTP {status}")
    } else {
        format!("HTTP {status}: {detail}")
    }
}

fn percent_encode(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(HEX[(byte >> 4) as usize]));
            encoded.push(char::from(HEX[(byte & 0x0f) as usize]));
        }
    }
    encoded
}

/// Percent-encode one path segment according to RFC 3986.
pub fn encode_path_segment(value: &str) -> String {
    percent_encode(value)
}

/// Percent-encode one query value according to RFC 3986.
pub fn encode_query_value(value: &str) -> String {
    percent_encode(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::ServerConfig;
    use rustls::ServerConnection;
    use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt;
    use std::process;

    fn head(status: u16, headers: &[(&str, &str)]) -> ResponseHead {
        ResponseHead {
            status,
            headers: headers
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
        }
    }

    fn build_test_tls_configs(expired: bool) -> (Arc<ServerConfig>, Arc<ClientConfig>) {
        let mut params =
            rcgen::CertificateParams::new(vec!["localhost".to_owned()]).expect("cert params");
        if expired {
            params.not_before = rcgen::date_time_ymd(2020, 1, 1);
            params.not_after = rcgen::date_time_ymd(2021, 1, 1);
        }
        let key_pair = rcgen::KeyPair::generate().expect("key pair");
        let cert = params.self_signed(&key_pair).expect("self-signed cert");
        let cert_der = CertificateDer::from(cert.der().to_vec());
        let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_pair.serialize_der()));

        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let server_config = ServerConfig::builder_with_provider(Arc::clone(&provider))
            .with_safe_default_protocol_versions()
            .expect("server protocol versions")
            .with_no_client_auth()
            .with_single_cert(vec![cert_der.clone()], key_der)
            .expect("server config");

        let mut roots = RootCertStore::empty();
        roots.add(cert_der).expect("add test root");
        let client_config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("client protocol versions")
            .with_root_certificates(roots)
            .with_no_client_auth();

        (Arc::new(server_config), Arc::new(client_config))
    }

    #[test]
    fn client_debug_output_redacts_bearer_token() {
        let endpoint = Endpoint::parse("http://127.0.0.1:7878").expect("endpoint");
        let client = Client::new(endpoint, "secret-token").expect("client");
        let debug = format!("{client:?}");
        assert!(debug.contains("<redacted>"));
        assert!(!debug.contains("secret-token"));
    }

    #[test]
    fn stored_credential_debug_redacts_secrets() {
        let cred = StoredCredential {
            access_token: "secret-access".to_owned(),
            refresh_token: "secret-refresh".to_owned(),
            expires_at: None,
            email: Some("dev@example.com".to_owned()),
            project: Some("demo".to_owned()),
        };
        let debug = format!("{cred:?}");
        assert!(debug.contains("<redacted>"));
        assert!(!debug.contains("secret-access"));
        assert!(!debug.contains("secret-refresh"));
    }

    #[test]
    fn endpoint_parsing_preserves_base_path_and_ipv6_target() {
        let endpoint = Endpoint::parse("http://[::1]:7878/base/").expect("endpoint");
        assert!(!endpoint.is_https());
        assert_eq!(endpoint.host(), "::1");
        assert_eq!(endpoint.authority(), "[::1]:7878");
        assert_eq!(endpoint.port(), 7878);
        assert_eq!(endpoint.target("/v1/spaces"), "/base/v1/spaces");
        assert_eq!(endpoint.connect_address(), "[::1]:7878");
        assert_eq!(endpoint.canonical_url(), "http://[::1]:7878/base");
    }

    #[test]
    fn endpoint_parsing_supports_https_and_default_ports() {
        let https_default = Endpoint::parse("https://API.Example.com/").expect("https endpoint");
        assert!(https_default.is_https());
        assert_eq!(https_default.host(), "API.Example.com");
        assert_eq!(https_default.port(), 443);
        assert_eq!(https_default.canonical_url(), "https://api.example.com");

        let https_explicit =
            Endpoint::parse_environment("https://api.example.com:8443/prefix").expect("https");
        assert!(https_explicit.is_https());
        assert_eq!(https_explicit.port(), 8443);
        assert_eq!(
            https_explicit.canonical_url(),
            "https://api.example.com:8443/prefix"
        );

        let plain_default = Endpoint::parse("http://example.com").expect("http endpoint");
        assert!(!plain_default.is_https());
        assert_eq!(plain_default.port(), 80);
        assert_eq!(plain_default.canonical_url(), "http://example.com");
    }

    #[test]
    fn endpoint_parsing_rejects_unsafe_and_invalid_forms() {
        for value in [
            "",
            "ftp://localhost",
            "http://localhost:0",
            "http://localhost:65536",
            "https://localhost:0",
            "http://[::1",
            "http://::1:7878",
            "http://localhost/base\r\nX-Injected: yes",
        ] {
            assert!(Endpoint::parse(value).is_err(), "accepted {value:?}");
        }
    }

    #[test]
    fn request_head_bytes_match_daemon_client_contract() {
        let endpoint = Endpoint::parse("http://localhost:7878/base").expect("endpoint");
        let mut bytes = Vec::new();
        write_request_head(
            &mut bytes,
            &endpoint,
            Some("secret"),
            "POST",
            "/v1/spaces",
            7,
            true,
        )
        .expect("request head");
        assert_eq!(
            bytes,
            b"POST /base/v1/spaces HTTP/1.1\r\nHost: localhost:7878\r\nAuthorization: Bearer secret\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: 7\r\n\r\n"
        );
    }

    #[test]
    fn response_head_and_content_length_body_are_shared() {
        let mut input = Cursor::new(
            b"HTTP/1.1 201 Created\r\nContent-Length: 7\r\nX-Test: yes\r\n\r\npayloadtrailing",
        );
        let parsed = read_response_head(&mut input).expect("response head");
        assert_eq!(parsed.status, 201);
        assert_eq!(parsed.header("X-TEST"), Some("yes"));
        assert_eq!(read_body(&mut input, &parsed).expect("body"), b"payload");
    }

    #[test]
    fn chunked_body_supports_extensions_and_trailers_without_collecting() {
        let mut input =
            Cursor::new(b"4;first=yes\r\nWiki\r\n5\r\npedia\r\n0\r\nTrailer: value\r\n\r\n");
        let parsed = head(200, &[("transfer-encoding", "chunked")]);
        let mut chunks = Vec::new();
        let total = stream_body(&mut input, &parsed, |chunk| {
            chunks.push(chunk.to_owned());
            Ok(())
        })
        .expect("chunked body");
        assert_eq!(total, 9);
        assert_eq!(chunks, vec![b"Wiki".to_vec(), b"pedia".to_vec()]);
    }

    #[test]
    fn close_delimited_body_is_read_to_eof() {
        let mut input = Cursor::new(b"close body");
        let parsed = head(200, &[]);
        assert_eq!(read_body(&mut input, &parsed).expect("body"), b"close body");
    }

    #[test]
    fn malformed_response_framing_is_rejected() {
        assert!(read_response_head(&mut Cursor::new(b"HTTP/2 200 OK\r\n\r\n")).is_err());
        let parsed = head(200, &[("content-length", "not-a-number")]);
        assert!(read_body(&mut Cursor::new(b"body"), &parsed).is_err());
        let parsed = head(200, &[("transfer-encoding", "chunked")]);
        assert!(stream_body(&mut Cursor::new(b"4\r\nno\r\n"), &parsed, |_| Ok(())).is_err());
    }

    #[test]
    fn percent_encoding_covers_reserved_and_non_ascii_bytes() {
        let value = "/root/a b?x&y=#%é";
        assert_eq!(
            encode_path_segment(value),
            "%2Froot%2Fa%20b%3Fx%26y%3D%23%25%C3%A9"
        );
        assert_eq!(
            encode_query_value(value),
            "%2Froot%2Fa%20b%3Fx%26y%3D%23%25%C3%A9"
        );
    }

    #[test]
    fn shared_http_errors_preserve_daemon_json_and_plain_text() {
        assert_eq!(
            http_error(404, br#"{"error":"missing"}"#),
            "HTTP 404: missing"
        );
        assert_eq!(
            http_error(502, b"  upstream failed\n"),
            "HTTP 502: upstream failed"
        );
        assert_eq!(
            Error::http(404, br#"{"error":"missing"}"#.to_vec()).to_string(),
            "HTTP 404: missing"
        );
    }

    #[test]
    fn credential_store_persists_with_0600_mode_and_multi_endpoint_keys() {
        let dir = env::temp_dir().join(format!(
            "shinu-creds-test-{}-{}",
            process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let path = dir.join("credentials.json");
        save_credential(
            &path,
            "https://api.example.com",
            StoredCredential {
                access_token: "at-1".to_owned(),
                refresh_token: "rt-1".to_owned(),
                expires_at: None,
                email: Some("a@example.com".to_owned()),
                project: Some("p1".to_owned()),
            },
            true,
        )
        .expect("save first");
        save_credential(
            &path,
            "http://127.0.0.1:7878",
            StoredCredential {
                access_token: "at-2".to_owned(),
                refresh_token: "rt-2".to_owned(),
                expires_at: None,
                email: Some("b@example.com".to_owned()),
                project: Some("p2".to_owned()),
            },
            false,
        )
        .expect("save second");

        let mode = std::fs::metadata(&path)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);

        let loaded = load_store(&path).expect("load");
        assert_eq!(
            loaded.default_endpoint.as_deref(),
            Some("https://api.example.com")
        );
        assert_eq!(loaded.endpoints.len(), 2);

        let removed = remove_credential(&path, "https://api.example.com").expect("remove");
        assert!(removed.is_some());
        let after = load_store(&path).expect("reload");
        assert_eq!(
            after.default_endpoint.as_deref(),
            Some("http://127.0.0.1:7878")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tls_requests_streaming_upload_and_vnc_tunnel_succeed_with_valid_cert() {
        let (server_config, client_config) = build_test_tls_configs(false);
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind tls listener");
        let port = listener.local_addr().expect("addr").port();

        let server = thread::spawn(move || {
            for _ in 0..4 {
                let (tcp, _) = listener.accept().expect("accept");
                let conn = ServerConnection::new(Arc::clone(&server_config)).expect("server conn");
                let mut tls = StreamOwned::new(conn, tcp);
                let mut reader = BufReader::new(&mut tls);
                let mut request_line = String::new();
                reader.read_line(&mut request_line).expect("request line");
                let mut content_length = 0usize;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).expect("header");
                    if line == "\r\n" || line == "\n" {
                        break;
                    }
                    if let Some((name, val)) = line.split_once(':')
                        && name.trim().eq_ignore_ascii_case("content-length")
                    {
                        content_length = val.trim().parse().unwrap_or(0);
                    }
                }
                let mut req_body = vec![0u8; content_length];
                if content_length > 0 {
                    reader.read_exact(&mut req_body).expect("req body");
                }
                drop(reader);

                if request_line.starts_with("GET /v1/spaces ") {
                    let body = br#"{"spaces":[]}"#;
                    write!(
                        tls,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
                        body.len()
                    )
                    .expect("write head");
                    tls.write_all(body).expect("write body");
                    tls.flush().expect("flush");
                } else if request_line.starts_with("POST /v1/spaces/demo/exec ") {
                    let chunk1 = "{\"stream\":\"stdout\",\"data\":\"hi\"}\n";
                    let chunk2 = "{\"exit\":0}\n";
                    write!(
                        tls,
                        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{chunk1}\r\n{:x}\r\n{chunk2}\r\n0\r\n\r\n",
                        chunk1.len(),
                        chunk2.len()
                    )
                    .expect("write chunked");
                    tls.flush().expect("flush");
                } else if request_line.starts_with("POST /v1/spaces/demo/push ") {
                    let resp = format!(r#"{{"bytes":{}}}"#, req_body.len());
                    write!(
                        tls,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{resp}",
                        resp.len()
                    )
                    .expect("write push resp");
                    tls.flush().expect("flush");
                } else if request_line.starts_with("GET /v1/spaces/demo/vnc ") {
                    tls.write_all(b"HTTP/1.1 200 OK\r\n\r\nRFB 003.008\n")
                        .expect("write vnc head");
                    tls.flush().expect("flush");
                    let mut reply = [0u8; 4];
                    tls.read_exact(&mut reply).expect("read vnc client");
                    assert_eq!(&reply, b"PING");
                    tls.write_all(b"PONG").expect("write pong");
                    tls.flush().expect("flush");
                }
            }
        });

        let endpoint = Endpoint::parse(&format!("https://localhost:{port}")).expect("endpoint");
        let client = Client::new(endpoint, "tok-123")
            .expect("client")
            .with_tls_config(client_config);

        // 1. Standard JSON request over TLS
        let text = client
            .request_text("GET", "/v1/spaces", None)
            .expect("GET /v1/spaces");
        assert_eq!(text, r#"{"spaces":[]}"#);

        // 2. Chunked NDJSON streaming over TLS
        let mut stream_resp = client
            .open_request("POST", "/v1/spaces/demo/exec", Some(br#"{"cmd":["echo"]}"#))
            .expect("open exec");
        let mut chunks = Vec::new();
        stream_resp
            .stream_body(|chunk| {
                chunks.extend_from_slice(chunk);
                Ok(())
            })
            .expect("stream exec");
        assert!(String::from_utf8_lossy(&chunks).contains(r#""exit":0"#));

        // 3. Streaming file upload over TLS
        let mut upload_stream = client
            .start_request("POST", "/v1/spaces/demo/push", 5, false)
            .expect("start push");
        upload_stream.write_all(b"hello").expect("write upload");
        upload_stream.flush().expect("flush upload");
        let mut push_resp = Client::read_response(upload_stream).expect("push resp");
        let push_body = push_resp.read_body().expect("push body");
        assert_eq!(push_body, br#"{"bytes":5}"#);

        // 4. Bidirectional VNC tunnel over TLS
        let (remote, head) = client
            .open_raw_request("GET", "/v1/spaces/demo/vnc")
            .expect("open vnc");
        assert!(head.is_success());
        let local_listener = TcpListener::bind("127.0.0.1:0").expect("local vnc");
        let local_addr = local_listener.local_addr().expect("local addr");
        let proxy_thread = thread::spawn(move || {
            let (local_srv, _) = local_listener.accept().expect("accept local");
            remote.proxy_bidirectional(local_srv).expect("proxy");
        });
        let mut vnc_client = TcpStream::connect(local_addr).expect("connect local vnc");
        let mut banner = [0u8; 12];
        vnc_client.read_exact(&mut banner).expect("read banner");
        assert_eq!(&banner, b"RFB 003.008\n");
        vnc_client.write_all(b"PING").expect("write ping");
        vnc_client.flush().expect("flush ping");
        let mut pong = [0u8; 4];
        vnc_client.read_exact(&mut pong).expect("read pong");
        assert_eq!(&pong, b"PONG");
        drop(vnc_client);

        proxy_thread.join().expect("proxy thread");
        server.join().expect("server thread");
    }

    #[test]
    fn tls_rejects_untrusted_and_expired_certificates_by_default() {
        // Untrusted self-signed cert rejected by default system root store
        let (server_config, _) = build_test_tls_configs(false);
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let server = thread::spawn(move || {
            if let Ok((tcp, _)) = listener.accept() {
                let conn = ServerConnection::new(server_config).expect("conn");
                let mut tls = StreamOwned::new(conn, tcp);
                let _ = tls.conn.complete_io(&mut tls.sock);
            }
        });
        let endpoint = Endpoint::parse(&format!("https://localhost:{port}")).expect("endpoint");
        let client = Client::new(endpoint, "tok").expect("client");
        assert!(
            client.request("GET", "/v1/spaces", None).is_err(),
            "untrusted cert must be rejected"
        );
        let _ = server.join();

        // Expired cert rejected even when CA is trusted
        let (expired_server, expired_client) = build_test_tls_configs(true);
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let server = thread::spawn(move || {
            if let Ok((tcp, _)) = listener.accept() {
                let conn = ServerConnection::new(expired_server).expect("conn");
                let mut tls = StreamOwned::new(conn, tcp);
                let _ = tls.conn.complete_io(&mut tls.sock);
            }
        });
        let endpoint = Endpoint::parse(&format!("https://localhost:{port}")).expect("endpoint");
        let client = Client::new(endpoint, "tok")
            .expect("client")
            .with_tls_config(expired_client);
        assert!(
            client.request("GET", "/v1/spaces", None).is_err(),
            "expired cert must be rejected"
        );
        let _ = server.join();
    }

    #[test]
    fn client_auto_refreshes_on_401_and_persists_rotated_tokens() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let read_req = |tcp: &mut TcpStream| -> (String, String) {
            let mut reader = BufReader::new(tcp);
            let mut headers = String::new();
            let mut content_length = 0usize;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).expect("read header");
                if line == "\r\n" || line == "\n" {
                    break;
                }
                if let Some((k, v)) = line.split_once(':')
                    && k.trim().eq_ignore_ascii_case("content-length")
                {
                    content_length = v.trim().parse().unwrap_or(0);
                }
                headers.push_str(&line);
            }
            let mut body = vec![0u8; content_length];
            if content_length > 0 {
                reader.read_exact(&mut body).expect("read body");
            }
            (headers, String::from_utf8_lossy(&body).into_owned())
        };

        let server = thread::spawn(move || {
            // 1. Initial GET with expired token -> 401
            let (mut tcp, _) = listener.accept().expect("accept 1");
            let (req, _) = read_req(&mut tcp);
            assert!(req.contains("Authorization: Bearer expired-at"));
            tcp.write_all(
                b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 20\r\n\r\n{\"error\":\"expired\"}",
            )
            .expect("write 401");
            drop(tcp);

            // 2. POST /v1/auth/refresh -> 200 with rotated tokens
            let (mut tcp, _) = listener.accept().expect("accept 2");
            let (req_head, req_body) = read_req(&mut tcp);
            assert!(req_head.starts_with("POST /v1/auth/refresh"));
            assert!(req_body.contains("rt-old"));
            let body = r#"{"access_token":"fresh-at","refresh_token":"rt-new","expires_at":"2099-01-01T00:00:00Z","email":"dev@example.com","project":"demo"}"#;
            write!(
                tcp,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .expect("write refresh");
            drop(tcp);

            // 3. Retried GET with fresh-at -> 200
            let (mut tcp, _) = listener.accept().expect("accept 3");
            let (req, _) = read_req(&mut tcp);
            assert!(req.contains("Authorization: Bearer fresh-at"));
            tcp.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 13\r\n\r\n{\"spaces\":[]}")
                .expect("write 200");
        });

        let dir = env::temp_dir().join(format!(
            "shinu-refresh-test-{}-{}",
            process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let cred_path = dir.join("credentials.json");
        let endpoint = Endpoint::parse(&format!("http://127.0.0.1:{port}")).expect("endpoint");
        let cred = StoredCredential {
            access_token: "expired-at".to_owned(),
            refresh_token: "rt-old".to_owned(),
            expires_at: None,
            email: Some("dev@example.com".to_owned()),
            project: Some("demo".to_owned()),
        };
        let client =
            Client::with_stored_credential(endpoint.clone(), cred, Some(cred_path.clone()))
                .expect("client");

        let text = client
            .request_text("GET", "/v1/spaces", None)
            .expect("request succeeds after refresh");
        assert_eq!(text, r#"{"spaces":[]}"#);

        let store = load_store(&cred_path).expect("load updated store");
        let updated = store
            .endpoints
            .get(&endpoint.canonical_url())
            .expect("updated entry");
        assert_eq!(updated.access_token, "fresh-at");
        assert_eq!(updated.refresh_token, "rt-new");

        server.join().expect("server");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
