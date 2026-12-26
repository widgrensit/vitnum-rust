use std::fmt;
use std::sync::Arc;

/// The underlying error of an [`Error::Unavailable`], shared so that `Error`
/// stays `Clone`.
pub type Source = Arc<dyn std::error::Error + Send + Sync>;

/// Why a send failed.
///
/// The five cases are the whole Vitnum contract, the same in every client, so
/// this enum is deliberately exhaustive: a match on it needs no wildcard, and
/// a new case would be a breaking change. [`Reason`] can grow.
#[derive(Clone, Debug)]
pub enum Error {
    /// The server refused the key (401).
    Unauthorized,
    /// The server holds a different event under this `event_id` (409).
    EventIdConflict,
    /// The server refused one field of the event (400 `invalid_event`), or
    /// the client refused it before sending: `kind` with code `reserved_kind`
    /// for a kind starting `vitnum.`, or `ai_system` with code
    /// `other_ai_system` for an event a [`NumberedSource`](crate::NumberedSource) does not
    /// send for.
    InvalidEvent {
        /// The field the server named.
        field: String,
        /// The server's reason code.
        code: String,
    },
    /// Any other answer that retrying cannot change, redirects included, such
    /// as 409 `source_closed`.
    Refused {
        /// The HTTP status.
        status: u16,
        /// The body's `"error"` string, or `"unknown"`.
        code: String,
    },
    /// No receipt. The underlying transport error, if any, is
    /// [`source`](std::error::Error::source); it holds neither the request,
    /// its URL nor the key.
    Unavailable {
        /// Why.
        reason: Reason,
        /// The underlying error, if any.
        source: Option<Source>,
    },
}

impl Error {
    /// The reason of an `Unavailable` error.
    pub fn reason(&self) -> Option<Reason> {
        match self {
            Error::Unavailable { reason, .. } => Some(*reason),
            _ => None,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Unauthorized => f.write_str("unauthorized"),
            Error::EventIdConflict => f.write_str("event id conflict"),
            Error::InvalidEvent { field, code } => write!(f, "invalid event: {field}: {code}"),
            Error::Refused { status, code } => write!(f, "refused: {status} {code}"),
            Error::Unavailable { reason, .. } => write!(f, "unavailable: {reason}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Unavailable {
                source: Some(source),
                ..
            } => Some(source.as_ref()),
            _ => None,
        }
    }
}

/// Why a send gave no receipt. Displayed as the same names in every Vitnum
/// client, e.g. `status_503` or `timeout`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Reason {
    /// 429, and the wait asked for was too long or retries ran out.
    Status429,
    /// 502, and retries ran out.
    Status502,
    /// 503, and the wait asked for was too long or retries ran out.
    Status503,
    /// 504, and retries ran out.
    Status504,
    /// The last attempt timed out.
    Timeout,
    /// The connection was refused, reset or lost, or the name did not resolve.
    Connection,
    /// A certificate or TLS failure. Not retried.
    Tls,
    /// Bad local configuration found at send time. Not retried.
    Config,
    /// A 200 or 201 whose body is not a receipt for the event sent: a
    /// different `event_id`, an `event_hash` that is not 64 lowercase hex
    /// digits, a `sequence_num` that is not an integer >= 0, a `stream` or
    /// `content_mode` that is not 1-64 printable ASCII, or a body over 64 KiB.
    MalformedReceipt,
    /// The environment key was missing or invalid at send time; nothing was
    /// sent.
    KeyUnavailable,
    /// The [`NumberedSource`](crate::NumberedSource) is closed; nothing was sent.
    SourceClosed,
}

impl Reason {
    /// The reason's name, e.g. `status_503`.
    pub fn as_str(self) -> &'static str {
        match self {
            Reason::Status429 => "status_429",
            Reason::Status502 => "status_502",
            Reason::Status503 => "status_503",
            Reason::Status504 => "status_504",
            Reason::Timeout => "timeout",
            Reason::Connection => "connection",
            Reason::Tls => "tls",
            Reason::Config => "config",
            Reason::MalformedReceipt => "malformed_receipt",
            Reason::KeyUnavailable => "key_unavailable",
            Reason::SourceClosed => "source_closed",
        }
    }
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// An argument the caller got wrong: a refused builder option, a short
/// commitment key, or a value that has no canonical JSON form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArgError(&'static str);

impl ArgError {
    pub(crate) fn new(what: &'static str) -> Self {
        ArgError(what)
    }

    /// What was wrong, e.g. `url`, `key`, `timeout`.
    pub fn what(&self) -> &'static str {
        self.0
    }
}

impl fmt::Display for ArgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid argument: {}", self.0)
    }
}

impl std::error::Error for ArgError {}
