use std::fmt;

/// Why a send failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The server refused the key (401).
    Unauthorized,
    /// The server holds a different event under this `event_id` (409).
    EventIdConflict,
    /// The server refused one field of the event (400 `invalid_event`).
    InvalidEvent {
        /// The field the server named.
        field: String,
        /// The server's reason code.
        code: String,
    },
    /// Any other answer that retrying cannot change, redirects included.
    Refused {
        /// The HTTP status.
        status: u16,
        /// The body's `"error"` string, or `"unknown"`.
        code: String,
    },
    /// No receipt: retries ran out, the deadline passed, TLS failed, the
    /// environment key was missing, or the server's receipt was malformed.
    Unavailable {
        /// A short description, e.g. `malformed_receipt`, `key_unavailable`,
        /// `status 503`, `timeout`.
        reason: String,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Unauthorized => f.write_str("unauthorized"),
            Error::EventIdConflict => f.write_str("event id conflict"),
            Error::InvalidEvent { field, code } => write!(f, "invalid event: {field}: {code}"),
            Error::Refused { status, code } => write!(f, "refused: {status} {code}"),
            Error::Unavailable { reason } => write!(f, "unavailable: {reason}"),
        }
    }
}

impl std::error::Error for Error {}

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
