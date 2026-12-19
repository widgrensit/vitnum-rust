use std::error::Error as _;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderValue, RETRY_AFTER};
use reqwest::redirect::Policy;
use reqwest::{Certificate, Url};
use serde_json::{Map, Value};
use tokio::time::{Instant, sleep};

use crate::error::{Reason, Source};
use crate::{ArgError, Error, Event};

const USER_AGENT: &str = concat!("vitnum-rust/", env!("CARGO_PKG_VERSION"));
const DEFAULT_ENV: &str = "VITNUM_KEY";
const TIMEOUT: Duration = Duration::from_secs(5);
const ATTEMPTS: u32 = 3;
const DEADLINE: Duration = Duration::from_secs(10);
const MAX_WAIT: Duration = Duration::from_millis(2000);
const BACKOFF: Duration = Duration::from_millis(250);
const JITTER_MS: u32 = 250;

#[derive(Clone)]
enum Key {
    Literal(String),
    Env(String),
}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Key::Literal(_) => f.write_str("Literal(<redacted>)"),
            Key::Env(name) => f.debug_tuple("Env").field(name).finish(),
        }
    }
}

/// Makes a [`Client`]. Start with [`Client::builder`].
pub struct Builder {
    url: String,
    key: Key,
    timeout: Duration,
    attempts: u32,
    deadline: Duration,
    roots: Vec<Vec<u8>>,
}

impl fmt::Debug for Builder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Builder")
            .field("url", &self.url)
            .field("key", &self.key)
            .field("timeout", &self.timeout)
            .field("attempts", &self.attempts)
            .field("deadline", &self.deadline)
            .field("roots", &self.roots.len())
            .finish()
    }
}

impl Builder {
    /// Use this key. [`key_env`](Self::key_env) is better: the key is then
    /// not kept in the client.
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = Key::Literal(key.into());
        self
    }

    /// Read the key from this environment variable, at build time to check it
    /// and again for every send, so a rotated key is picked up. The default is
    /// `VITNUM_KEY`.
    pub fn key_env(mut self, name: impl Into<String>) -> Self {
        self.key = Key::Env(name.into());
        self
    }

    /// The limit for one attempt, 5 s by default.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// How many attempts a send makes at most, 3 by default.
    pub fn attempts(mut self, attempts: u32) -> Self {
        self.attempts = attempts;
        self
    }

    /// The limit for a whole send, waits between attempts included, 10 s by
    /// default. No attempt starts after it.
    pub fn deadline(mut self, deadline: Duration) -> Self {
        self.deadline = deadline;
        self
    }

    /// Trust the CA certificates in this PEM instead of the system's, for a
    /// server with a private CA. Can be called more than once.
    pub fn add_root_pem(mut self, pem: impl AsRef<[u8]>) -> Self {
        self.roots.push(pem.as_ref().to_vec());
        self
    }

    /// Check the options and make the client.
    ///
    /// # Errors
    ///
    /// [`ArgError::what`] names the refused option: `url` (not `https`, or
    /// `http` to a host other than loopback, or with user info, query or
    /// fragment), `key` (not `vtn_` followed by printable ASCII, or the
    /// environment variable unset), `timeout`, `attempts` or `deadline` (zero),
    /// `root_pem` (no certificate in it) or `tls` (no TLS configuration).
    pub fn build(self) -> Result<Client, ArgError> {
        let url = events_url(&self.url).ok_or(ArgError::new("url"))?;
        let key = match self.key {
            Key::Literal(k) if valid(&k) => Key::Literal(k),
            Key::Env(name) if env_key(&name).is_some() => Key::Env(name),
            _ => return Err(ArgError::new("key")),
        };
        if self.timeout.is_zero() {
            return Err(ArgError::new("timeout"));
        }
        if self.attempts == 0 {
            return Err(ArgError::new("attempts"));
        }
        if self.deadline.is_zero() {
            return Err(ArgError::new("deadline"));
        }
        let mut http = reqwest::Client::builder()
            .redirect(Policy::none())
            .user_agent(USER_AGENT);
        let own_roots = !self.roots.is_empty();
        if own_roots {
            let mut certs = Vec::new();
            for pem in &self.roots {
                match Certificate::from_pem_bundle(pem) {
                    Ok(found) if !found.is_empty() => certs.extend(found),
                    _ => return Err(ArgError::new("root_pem")),
                }
            }
            http = http.tls_certs_only(certs);
        }
        let http = http
            .build()
            .map_err(|_| ArgError::new(if own_roots { "root_pem" } else { "tls" }))?;
        Ok(Client {
            http,
            url,
            key,
            timeout: self.timeout,
            attempts: self.attempts,
            deadline: self.deadline,
        })
    }
}

/// A Vitnum client. Cheap to clone and safe to share between tasks.
///
/// Redirects are never followed. Proxies are taken from the `HTTPS_PROXY`,
/// `HTTP_PROXY`, `ALL_PROXY` and `NO_PROXY` environment variables and, on
/// macOS and Windows, the system settings, as `reqwest` does.
#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    url: String,
    key: Key,
    timeout: Duration,
    attempts: u32,
    deadline: Duration,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("url", &self.url)
            .field("key", &self.key)
            .field("timeout", &self.timeout)
            .field("attempts", &self.attempts)
            .field("deadline", &self.deadline)
            .finish()
    }
}

/// The server's receipt for a recorded event. A retry of a stored event gets
/// the same receipt.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Receipt {
    /// The event's id.
    pub event_id: String,
    /// The event's position in its chain.
    pub sequence_num: u64,
    /// The event's hash in the chain.
    pub event_hash: String,
    /// The chain the event is in, when the server says.
    pub stream: Option<String>,
    /// How the content was recorded, when the server says.
    pub content_mode: Option<String>,
}

enum Step {
    Done(Result<Receipt, Error>),
    Retry(Reason, Option<Source>, Duration),
}

impl Client {
    /// Start a client for the server at `url`, e.g. `https://vitnum.example.eu`.
    /// A base path is kept: `https://h/base` posts to `/base/v1/events`.
    pub fn builder(url: impl Into<String>) -> Builder {
        Builder {
            url: url.into(),
            key: Key::Env(DEFAULT_ENV.to_owned()),
            timeout: TIMEOUT,
            attempts: ATTEMPTS,
            deadline: DEADLINE,
            roots: Vec::new(),
        }
    }

    /// Send one event and return its receipt.
    ///
    /// Busy answers, timeouts and lost connections are retried with the same
    /// body until the attempts or the deadline run out.
    ///
    /// # Errors
    ///
    /// See [`Error`]. An environment key that is missing or invalid at send
    /// time gives `Unavailable` with reason `key_unavailable`, and nothing is
    /// sent.
    pub async fn send(&self, event: &Event) -> Result<Receipt, Error> {
        let body = event
            .body()
            .map_err(|e| unavailable(Reason::Config, Some(Arc::new(e))))?;
        let auth = self
            .bearer()
            .ok_or_else(|| unavailable(Reason::KeyUnavailable, None))?;
        let until = Instant::now().checked_add(self.deadline);
        let mut n = 1;
        loop {
            let left = until.map_or(self.timeout, |u| {
                u.saturating_duration_since(Instant::now())
            });
            let timeout = self.timeout.min(left).max(Duration::from_millis(1));
            match self.attempt(&auth, body.clone(), timeout).await {
                Step::Done(result) => return result,
                Step::Retry(reason, source, wait) => {
                    if n < self.attempts && until.is_none_or(|u| Instant::now() + wait < u) {
                        sleep(wait).await;
                        n += 1;
                    } else {
                        return Err(unavailable(reason, source));
                    }
                }
            }
        }
    }

    fn bearer(&self) -> Option<HeaderValue> {
        let key = match &self.key {
            Key::Literal(k) => k.clone(),
            Key::Env(name) => env_key(name)?,
        };
        let mut value = HeaderValue::from_str(&format!("Bearer {key}")).ok()?;
        value.set_sensitive(true);
        Some(value)
    }

    async fn attempt(&self, auth: &HeaderValue, body: Vec<u8>, timeout: Duration) -> Step {
        let sent = self
            .http
            .post(&self.url)
            .header(AUTHORIZATION, auth.clone())
            .header(CONTENT_TYPE, "application/json")
            .timeout(timeout)
            .body(body)
            .send()
            .await;
        let response = match sent {
            Ok(r) => r,
            Err(e) => return transport(e),
        };
        let status = response.status().as_u16();
        let wait = retry_after(response.headers().get(RETRY_AFTER));
        match response.bytes().await {
            Ok(bytes) => answer(status, wait, &bytes),
            Err(e) => transport(e),
        }
    }
}

fn answer(status: u16, wait: Duration, body: &[u8]) -> Step {
    let result = match status {
        200 | 201 => {
            receipt(&decoded(body)).ok_or_else(|| unavailable(Reason::MalformedReceipt, None))
        }
        401 => Err(Error::Unauthorized),
        409 => Err(Error::EventIdConflict),
        400 => {
            let map = decoded(body);
            match (map.get("error"), map.get("field"), map.get("code")) {
                (Some(Value::String(e)), Some(Value::String(field)), Some(Value::String(code)))
                    if e == "invalid_event" =>
                {
                    Err(Error::InvalidEvent {
                        field: field.clone(),
                        code: code.clone(),
                    })
                }
                _ => Err(refused(400, &map)),
            }
        }
        429 if wait <= MAX_WAIT => return Step::Retry(Reason::Status429, None, wait + jitter()),
        503 if wait <= MAX_WAIT => return Step::Retry(Reason::Status503, None, wait + jitter()),
        429 => Err(unavailable(Reason::Status429, None)),
        503 => Err(unavailable(Reason::Status503, None)),
        502 => return Step::Retry(Reason::Status502, None, BACKOFF + jitter()),
        504 => return Step::Retry(Reason::Status504, None, BACKOFF + jitter()),
        _ => Err(refused(status, &decoded(body))),
    };
    Step::Done(result)
}

fn transport(e: reqwest::Error) -> Step {
    let lasting = if tls(&e) {
        Some(Reason::Tls)
    } else if e.is_builder() {
        Some(Reason::Config)
    } else {
        None
    };
    let retry = if e.is_timeout() {
        Reason::Timeout
    } else {
        Reason::Connection
    };
    let source: Source = Arc::new(e);
    match lasting {
        Some(reason) => Step::Done(Err(unavailable(reason, Some(source)))),
        None => Step::Retry(retry, Some(source), BACKOFF + jitter()),
    }
}

// rustls errors reach us wrapped in io::Error, sometimes twice, and
// io::Error::source() skips the error it wraps, so look inside with get_ref()
// as well.
fn tls(e: &reqwest::Error) -> bool {
    e.source().is_some_and(rustls_in)
}

fn rustls_in(err: &(dyn std::error::Error + 'static)) -> bool {
    err.is::<rustls::Error>()
        || err
            .downcast_ref::<std::io::Error>()
            .and_then(std::io::Error::get_ref)
            .is_some_and(|inner| rustls_in(inner))
        || err.source().is_some_and(rustls_in)
}

fn receipt(map: &Map<String, Value>) -> Option<Receipt> {
    let text = |name: &str| map.get(name).and_then(Value::as_str).map(str::to_owned);
    Some(Receipt {
        event_id: text("event_id")?,
        sequence_num: map.get("sequence_num")?.as_u64()?,
        event_hash: text("event_hash")?,
        stream: text("stream"),
        content_mode: text("content_mode"),
    })
}

fn decoded(body: &[u8]) -> Map<String, Value> {
    match serde_json::from_slice(body) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

fn refused(status: u16, map: &Map<String, Value>) -> Error {
    let code = match map.get("error") {
        Some(Value::String(code)) => code.clone(),
        _ => "unknown".to_owned(),
    };
    Error::Refused { status, code }
}

fn unavailable(reason: Reason, source: Option<Source>) -> Error {
    Error::Unavailable { reason, source }
}

// A leading non-negative integer is seconds; anything else is one second.
fn retry_after(value: Option<&HeaderValue>) -> Duration {
    let digits: Vec<u8> = value
        .map(|v| {
            v.as_bytes()
                .iter()
                .copied()
                .take_while(u8::is_ascii_digit)
                .collect()
        })
        .unwrap_or_default();
    if digits.is_empty() {
        return Duration::from_secs(1);
    }
    let secs = std::str::from_utf8(&digits)
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(u64::MAX);
    Duration::from_secs(secs)
}

fn jitter() -> Duration {
    let n = getrandom::u32().unwrap_or(0) % JITTER_MS + 1;
    Duration::from_millis(u64::from(n))
}

fn events_url(raw: &str) -> Option<String> {
    let url = Url::parse(raw).ok()?;
    let loopback = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    let secure = url.scheme() == "https" || (url.scheme() == "http" && loopback);
    let bare = url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none();
    (secure && bare && url.has_host())
        .then(|| format!("{}/v1/events", url.as_str().trim_end_matches('/')))
}

fn valid(key: &str) -> bool {
    key.starts_with("vtn_") && key.bytes().all(|b| (33..=126).contains(&b))
}

fn env_key(name: &str) -> Option<String> {
    if name.is_empty() || name.contains(['=', '\0']) {
        return None;
    }
    std::env::var(name).ok().filter(|k| valid(k))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(s: &str) -> HeaderValue {
        HeaderValue::from_str(s).unwrap()
    }

    #[test]
    fn retry_after_values() {
        let secs = |v: Option<&str>| retry_after(v.map(header).as_ref());
        assert_eq!(secs(Some("1")), Duration::from_secs(1));
        assert_eq!(secs(Some("0")), Duration::ZERO);
        assert_eq!(secs(Some("3")), Duration::from_secs(3));
        assert_eq!(secs(Some("2abc")), Duration::from_secs(2));
        assert_eq!(secs(None), Duration::from_secs(1));
        assert_eq!(secs(Some("abc")), Duration::from_secs(1));
        assert_eq!(secs(Some("-1")), Duration::from_secs(1));
        assert_eq!(
            secs(Some("99999999999999999999999")),
            Duration::from_secs(u64::MAX)
        );
    }

    #[test]
    fn jitter_range() {
        for _ in 0..1000 {
            let j = jitter();
            assert!(j >= Duration::from_millis(1) && j <= Duration::from_millis(250));
        }
    }

    #[test]
    fn urls() {
        let ok = [
            ("https://h", "https://h/v1/events"),
            ("https://h/", "https://h/v1/events"),
            ("https://h/base//", "https://h/base/v1/events"),
            ("https://h:8443/base", "https://h:8443/base/v1/events"),
            ("http://localhost:4000", "http://localhost:4000/v1/events"),
            ("http://127.0.0.1", "http://127.0.0.1/v1/events"),
            ("http://[::1]:4000/", "http://[::1]:4000/v1/events"),
        ];
        for (raw, want) in ok {
            assert_eq!(events_url(raw).as_deref(), Some(want), "{raw}");
        }
        for raw in [
            "http://h",
            "http://10.0.0.1",
            "ftp://h",
            "https://u@h",
            "https://u:p@h",
            "https://h?q=1",
            "https://h?",
            "https://h#f",
            "h",
            "",
            "file:///tmp",
        ] {
            assert_eq!(events_url(raw), None, "{raw}");
        }
    }

    #[test]
    fn keys() {
        assert!(valid("vtn_abc"));
        assert!(valid("vtn_~!"));
        assert!(!valid("vtn abc"));
        assert!(!valid("abc"));
        assert!(!valid("vtn_a b"));
        assert!(!valid("vtn_\u{e9}"));
        assert!(!valid("vtn_\u{7f}"));
        assert!(env_key("").is_none());
        assert!(env_key("A=B").is_none());
        assert!(env_key("A\0B").is_none());
    }
}
