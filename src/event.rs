use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::{Map, Value};

/// One AI event.
///
/// With [`Content::None`] only the fact that the event happened is recorded.
/// Optional fields left `None` are not sent.
///
/// Never put personal data in `event_id`, `kind`, `trace_id` or
/// `parent_event_id`: they are hashed into the chain in the clear.
///
/// Make one with [`Event::new`] and set the optional fields after it; the
/// struct may gain fields.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct Event {
    /// Your id for the event, the same on every retry. See [`new_event_id`](crate::new_event_id).
    pub event_id: String,
    /// The registered AI system's name.
    pub ai_system: String,
    /// What happened, e.g. `model.call` or `tool.call`.
    pub kind: String,
    /// When it happened.
    pub occurred_at: OccurredAt,
    /// Groups events of one run.
    pub trace_id: Option<String>,
    /// The event this one follows from.
    pub parent_event_id: Option<String>,
    /// What is sent about the content, if anything.
    pub content: Content,
}

impl Event {
    /// An event with the required fields and no content.
    pub fn new(
        event_id: impl Into<String>,
        ai_system: impl Into<String>,
        kind: impl Into<String>,
        occurred_at: impl Into<OccurredAt>,
    ) -> Self {
        Event {
            event_id: event_id.into(),
            ai_system: ai_system.into(),
            kind: kind.into(),
            occurred_at: occurred_at.into(),
            trace_id: None,
            parent_event_id: None,
            content: Content::None,
        }
    }

    pub(crate) fn body(&self) -> serde_json::Result<Vec<u8>> {
        let (payload, payload_hash) = match &self.content {
            Content::None => (None, None),
            Content::Payload(map) => (Some(map), None),
            Content::Hash(hash) => (None, Some(hash.as_str())),
        };
        let body = Body {
            event_id: &self.event_id,
            ai_system: &self.ai_system,
            kind: &self.kind,
            occurred_at: match &self.occurred_at {
                OccurredAt::Time(t) => rfc3339(*t),
                OccurredAt::Text(s) => s.clone(),
            },
            trace_id: self.trace_id.as_deref(),
            parent_event_id: self.parent_event_id.as_deref(),
            payload,
            payload_hash,
        };
        serde_json::to_vec(&body)
    }
}

/// An event's content: nothing, the content itself, or a hash of it.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Content {
    /// Only the fact that the event happened is recorded.
    #[default]
    None,
    /// The content, sent as `payload` as it is.
    Payload(Map<String, Value>),
    /// The content as 64 lowercase hex digits, sent as `payload_hash`, e.g.
    /// from [`commitment_of`](crate::commitment_of).
    Hash(String),
}

/// When an event happened: a time, written as UTC with six fractional digits,
/// or an RFC 3339 string sent as it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OccurredAt {
    /// A time.
    Time(SystemTime),
    /// An RFC 3339 string.
    Text(String),
}

impl From<SystemTime> for OccurredAt {
    fn from(t: SystemTime) -> Self {
        OccurredAt::Time(t)
    }
}

impl From<String> for OccurredAt {
    fn from(s: String) -> Self {
        OccurredAt::Text(s)
    }
}

impl From<&str> for OccurredAt {
    fn from(s: &str) -> Self {
        OccurredAt::Text(s.to_owned())
    }
}

#[derive(Serialize)]
struct Body<'a> {
    event_id: &'a str,
    ai_system: &'a str,
    kind: &'a str,
    occurred_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    trace_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_event_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    payload: Option<&'a Map<String, Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    payload_hash: Option<&'a str>,
}

fn rfc3339(t: SystemTime) -> String {
    let micros = match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_micros() as i128,
        Err(e) => -(e.duration().as_micros() as i128),
    };
    from_micros(micros)
}

fn from_micros(micros: i128) -> String {
    let secs = micros.div_euclid(1_000_000);
    let frac = micros.rem_euclid(1_000_000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{frac:06}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

// Howard Hinnant's civil_from_days: days since 1970-01-01 to (year, month, day).
fn civil(days: i128) -> (i128, i128, i128) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i128::from(m <= 2);
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn vectors() {
        let v: Value = serde_json::from_str(include_str!("../tests/vectors.json")).unwrap();
        for case in v["rfc3339"].as_array().unwrap() {
            let micros = case["unix_micros"].as_u64().unwrap();
            let t = UNIX_EPOCH + Duration::from_micros(micros);
            assert_eq!(rfc3339(t), case["text"].as_str().unwrap());
        }
    }

    #[test]
    fn dates() {
        assert_eq!(
            from_micros(951_782_400_000_000),
            "2000-02-29T00:00:00.000000Z"
        );
        assert_eq!(
            from_micros(4_107_542_399_999_999),
            "2100-02-28T23:59:59.999999Z"
        );
        assert_eq!(from_micros(-1), "1969-12-31T23:59:59.999999Z");
        let before = UNIX_EPOCH - Duration::from_micros(86_400_000_001);
        assert_eq!(rfc3339(before), "1969-12-30T23:59:59.999999Z");
    }

    #[test]
    fn body_leaves_out_absent_fields() {
        let e = Event::new("id", "sys", "model.call", "2026-12-19T14:11:49Z");
        let body: Value = serde_json::from_slice(&e.body().unwrap()).unwrap();
        assert_eq!(
            body,
            serde_json::json!({
                "event_id": "id",
                "ai_system": "sys",
                "kind": "model.call",
                "occurred_at": "2026-12-19T14:11:49Z"
            })
        );
    }

    #[test]
    fn body_with_every_field() {
        let mut e = Event::new("id", "sys", "k", UNIX_EPOCH + Duration::from_micros(1));
        e.trace_id = Some("t".into());
        e.parent_event_id = Some("p".into());
        e.content = Content::Payload(Map::from_iter([("a".to_owned(), Value::from(1))]));
        let body: Value = serde_json::from_slice(&e.body().unwrap()).unwrap();
        assert_eq!(body["occurred_at"], "1970-01-01T00:00:00.000001Z");
        assert_eq!(body["trace_id"], "t");
        assert_eq!(body["parent_event_id"], "p");
        assert_eq!(body["payload"], serde_json::json!({"a": 1}));
        assert!(body.get("payload_hash").is_none());
    }

    #[test]
    fn body_with_hash() {
        let mut e = Event::new("id", "sys", "k", "x");
        e.content = Content::Hash("ab".repeat(32));
        let body: Value = serde_json::from_slice(&e.body().unwrap()).unwrap();
        assert_eq!(body["payload_hash"], "ab".repeat(32));
        assert!(body.get("payload").is_none());
        assert_eq!(Content::default(), Content::None);
    }
}
