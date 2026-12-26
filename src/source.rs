use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use tokio::sync::Notify;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::Instant;

use crate::client::{own_kind, unavailable};
use crate::error::Reason;
use crate::mac::hex;
use crate::{Client, Error, Event, Receipt};

const PENDING: usize = 10_000;
const WAITING: usize = 1_000;
const IN_FLIGHT: usize = 64;
const RETRY: Duration = Duration::from_secs(5);
const HEARTBEAT: &str = "vitnum.heartbeat";
const CLOSED: &str = "vitnum.source_closed";
const REFUSED: &str = "vitnum.refused";
const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

/// A numbered source: one sender, from start to close, that numbers every
/// event it sends for one AI system, so the server can tell an event that
/// never arrived from one that never happened.
///
/// It makes a random source id when made, so a restarted service is a new
/// source, and gives each event the next `source_seq` once the event has
/// passed the client's checks. An event sent again with the same `event_id`
/// after `Unavailable` keeps its number, so the server stores it once; at
/// most 10,000 numbers are kept for a retry.
///
/// A number the server refused the event for (any 4xx but
/// `source_seq_conflict`) never reached the chain, so a `vitnum.refused`
/// event is sent with it instead: the chain shows that an event was refused
/// there, not what it held.
///
/// Each receipt carries the AI system's `heartbeat_interval`. While it is
/// set, the source sends a `vitnum.heartbeat` whenever it has numbered
/// nothing for that long. One that does not arrive is sent again with the
/// same body every five seconds and at the next interval, and no number is
/// taken for another while it waits. At most 64 are in flight and 1,000
/// wait.
///
/// [`close`](Self::close) sends what still waits, then `vitnum.source_closed`
/// last. Dropping the last clone without closing stops its background task
/// and sends nothing; the server then reports the source silent.
///
/// Cheap to clone and safe to share between tasks. Needs a Tokio runtime.
#[derive(Clone)]
pub struct NumberedSource {
    owner: Arc<Owner>,
}

struct Owner {
    shared: Arc<Shared>,
    pump: Mutex<Pump>,
}

enum Pump {
    Idle,
    Running(JoinHandle<()>),
    Closed,
}

impl Drop for Owner {
    fn drop(&mut self) {
        let pump = self.pump.get_mut().unwrap_or_else(PoisonError::into_inner);
        if let Pump::Running(task) = pump {
            task.abort();
        }
    }
}

struct Shared {
    client: Client,
    ai_system: String,
    id: String,
    state: Mutex<State>,
    wake: Notify,
}

impl fmt::Debug for NumberedSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let shared = &self.owner.shared;
        f.debug_struct("NumberedSource")
            .field("id", &shared.id)
            .field("ai_system", &shared.ai_system)
            .field("client", &shared.client)
            .finish()
    }
}

impl NumberedSource {
    /// A new source for `ai_system`, sending with `client`.
    ///
    /// # Panics
    ///
    /// If the operating system has no random source.
    pub fn new(client: Client, ai_system: impl Into<String>) -> Self {
        NumberedSource {
            owner: Arc::new(Owner {
                shared: Arc::new(Shared {
                    client,
                    ai_system: ai_system.into(),
                    id: random_id(),
                    state: Mutex::new(State::new()),
                    wake: Notify::new(),
                }),
                pump: Mutex::new(Pump::Idle),
            }),
        }
    }

    /// The source's random id, as the chain shows it: 26 characters of
    /// `[a-z2-7]`.
    pub fn id(&self) -> &str {
        &self.owner.shared.id
    }

    /// Number and send one event, as [`Client::send`] does.
    ///
    /// # Errors
    ///
    /// As [`Client::send`], and `InvalidEvent` with field `ai_system` and
    /// code `other_ai_system` for an event of another AI system. Once the
    /// source is closed, `Unavailable` with reason `source_closed`.
    pub async fn send(&self, event: &Event) -> Result<Receipt, Error> {
        let shared = &self.owner.shared;
        own_kind(&event.kind)?;
        if event.ai_system != shared.ai_system {
            return Err(Error::InvalidEvent {
                field: "ai_system".to_owned(),
                code: "other_ai_system".to_owned(),
            });
        }
        let base = event
            .body()
            .map_err(|e| unavailable(Reason::Config, Some(Arc::new(e))))?;
        let seq = {
            let mut state = shared.state();
            if state.closed {
                return Err(closed());
            }
            match state.pending.get(&event.event_id) {
                Some(&seq) => seq,
                None => {
                    let seq = state.take(Instant::now());
                    state.hold(&event.event_id, seq);
                    seq
                }
            }
        };
        self.start();
        let result = shared
            .client
            .post(numbered(&base, &shared.id, seq), &event.event_id)
            .await;
        let outcome = Outcome::of(&result);
        let filler = {
            let mut state = shared.state();
            if outcome != Outcome::Unknown && state.pending.get(&event.event_id) == Some(&seq) {
                state.pending.remove(&event.event_id);
            }
            state.learn(outcome);
            match outcome {
                Outcome::Refused => {
                    let filler = own(&shared.ai_system, &shared.id, REFUSED, seq);
                    if state.closed {
                        Some(filler)
                    } else {
                        state.wait(seq, filler);
                        None
                    }
                }
                _ => None,
            }
        };
        shared.wake.notify_one();
        // Closed meanwhile: the close may have gone, so send it from here.
        if let Some(filler) = filler {
            let _ = shared.client.post(filler.body, &filler.event_id).await;
        }
        result
    }

    /// Close the source: send any heartbeat or refusal still waiting, while
    /// the client's deadline allows, then `vitnum.source_closed` with the
    /// last number. Its background task has stopped when this returns.
    ///
    /// # Errors
    ///
    /// The close's own send error, or `Unavailable` with reason
    /// `source_closed` if it was already closed.
    pub async fn close(&self) -> Result<(), Error> {
        let shared = &self.owner.shared;
        let seq = {
            let mut state = shared.state();
            if state.closed {
                return Err(closed());
            }
            state.closed = true;
            state.take(Instant::now())
        };
        let pump = std::mem::replace(&mut *locked(&self.owner.pump), Pump::Closed);
        if let Pump::Running(task) = pump {
            shared.wake.notify_one();
            let _ = task.await;
        }
        let waiting = std::mem::take(&mut shared.state().waiting);
        let until = Instant::now().checked_add(shared.client.deadline());
        for filler in waiting.into_values() {
            if until.is_some_and(|u| Instant::now() >= u) {
                break;
            }
            let _ = shared.client.post(filler.body, &filler.event_id).await;
        }
        let last = own(&shared.ai_system, &shared.id, CLOSED, seq);
        shared
            .client
            .post(last.body, &last.event_id)
            .await
            .map(|_| ())
    }

    fn start(&self) {
        let mut pump = locked(&self.owner.pump);
        if let Pump::Idle = *pump {
            *pump = Pump::Running(tokio::spawn(run(self.owner.shared.clone())));
        }
    }
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        locked(&self.state)
    }

    async fn deliver(self: Arc<Self>, seq: u64, filler: Waiting) {
        let result = self.client.post(filler.body, &filler.event_id).await;
        let outcome = Outcome::of(&result);
        {
            let mut state = self.state();
            state.flying.remove(&seq);
            state.settle(seq, &filler.event_id, outcome, Instant::now());
            state.learn(outcome);
        }
        self.wake.notify_one();
    }
}

// The background task: heartbeats and resends, until the source closes.
async fn run(shared: Arc<Shared>) {
    let mut flying = JoinSet::new();
    loop {
        while flying.try_join_next().is_some() {}
        let (due, wake) = {
            let mut state = shared.state();
            if state.closed {
                break;
            }
            let now = Instant::now();
            state.beat(now, &shared.ai_system, &shared.id);
            (state.due(now), state.wake())
        };
        for (seq, filler) in due {
            flying.spawn(shared.clone().deliver(seq, filler));
        }
        match wake {
            Some(at) => {
                let _ = tokio::time::timeout_at(at, shared.wake.notified()).await;
            }
            None => shared.wake.notified().await,
        }
    }
    flying.shutdown().await;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    Stored(Option<u32>),
    Refused,
    Unknown,
}

impl Outcome {
    // Whether the server stored the event: a receipt says yes, a 4xx says no,
    // and anything else may be either.
    fn of(result: &Result<Receipt, Error>) -> Self {
        match result {
            Ok(receipt) => Outcome::Stored(receipt.heartbeat_interval),
            Err(Error::Refused { status: 409, code }) if code == "source_seq_conflict" => {
                Outcome::Unknown
            }
            Err(Error::Refused { status, .. }) if (400..500).contains(status) => Outcome::Refused,
            Err(Error::InvalidEvent { .. } | Error::Unauthorized | Error::EventIdConflict) => {
                Outcome::Refused
            }
            Err(_) => Outcome::Unknown,
        }
    }
}

#[derive(Clone, Debug)]
struct Waiting {
    event_id: String,
    body: Vec<u8>,
    due: Instant,
}

struct State {
    next: u64,
    pending: HashMap<String, u64>,
    interval: Option<Duration>,
    last: Option<Instant>,
    waiting: BTreeMap<u64, Waiting>,
    flying: HashSet<u64>,
    closed: bool,
}

impl State {
    fn new() -> Self {
        State {
            next: 1,
            pending: HashMap::new(),
            interval: None,
            last: None,
            waiting: BTreeMap::new(),
            flying: HashSet::new(),
            closed: false,
        }
    }

    fn take(&mut self, now: Instant) -> u64 {
        let seq = self.next;
        self.next += 1;
        self.last = Some(now);
        seq
    }

    // At most PENDING numbers wait for a retry; past that the lowest goes.
    fn hold(&mut self, event_id: &str, seq: u64) {
        if self.pending.len() >= PENDING {
            let lowest = self.pending.iter().min_by_key(|(_, s)| **s);
            if let Some(id) = lowest.map(|(id, _)| id.clone()) {
                self.pending.remove(&id);
            }
        }
        self.pending.insert(event_id.to_owned(), seq);
    }

    // At most WAITING events wait; past that the lowest is given up.
    fn wait(&mut self, seq: u64, filler: Waiting) {
        if self.waiting.len() >= WAITING && !self.waiting.contains_key(&seq) {
            self.waiting.pop_first();
        }
        self.waiting.insert(seq, filler);
    }

    fn learn(&mut self, outcome: Outcome) {
        if let Outcome::Stored(interval) = outcome {
            self.interval = interval.map(|s| Duration::from_secs(u64::from(s)));
        }
    }

    fn settle(&mut self, seq: u64, event_id: &str, outcome: Outcome, now: Instant) {
        let Some(filler) = self
            .waiting
            .get_mut(&seq)
            .filter(|f| f.event_id == event_id)
        else {
            return;
        };
        match outcome {
            Outcome::Unknown => filler.due = now + RETRY,
            _ => {
                self.waiting.remove(&seq);
            }
        }
    }

    // Once nothing has been numbered for one interval: a heartbeat, or, while
    // one waits, that one again.
    fn beat(&mut self, now: Instant, ai_system: &str, id: &str) {
        let (Some(interval), Some(last)) = (self.interval, self.last) else {
            return;
        };
        if now < last + interval {
            return;
        }
        if self.waiting.is_empty() {
            let seq = self.take(now);
            self.wait(seq, own(ai_system, id, HEARTBEAT, seq));
        } else {
            for filler in self.waiting.values_mut() {
                filler.due = now;
            }
            self.last = Some(now);
        }
    }

    fn due(&mut self, now: Instant) -> Vec<(u64, Waiting)> {
        let room = IN_FLIGHT.saturating_sub(self.flying.len());
        let due: Vec<(u64, Waiting)> = self
            .waiting
            .iter()
            .filter(|(seq, f)| f.due <= now && !self.flying.contains(seq))
            .take(room)
            .map(|(seq, f)| (*seq, f.clone()))
            .collect();
        self.flying.extend(due.iter().map(|(seq, _)| *seq));
        due
    }

    fn wake(&self) -> Option<Instant> {
        let beat = self.interval.zip(self.last).map(|(i, l)| l + i);
        let resend = (self.flying.len() < IN_FLIGHT)
            .then(|| {
                self.waiting
                    .iter()
                    .filter(|(seq, _)| !self.flying.contains(seq))
                    .map(|(_, f)| f.due)
                    .min()
            })
            .flatten();
        [beat, resend].into_iter().flatten().min()
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn closed() -> Error {
    unavailable(Reason::SourceClosed, None)
}

// The event's JSON object with `source` and `source_seq` added; neither needs
// escaping.
fn numbered(base: &[u8], id: &str, seq: u64) -> Vec<u8> {
    let mut body = base.strip_suffix(b"}").unwrap_or(base).to_vec();
    body.extend_from_slice(format!(r#","source":"{id}","source_seq":{seq}}}"#).as_bytes());
    body
}

// One of the source's own events, with no content.
fn own(ai_system: &str, id: &str, kind: &str, seq: u64) -> Waiting {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).expect("the OS random source is available");
    let event_id = format!("vitnum-{}", hex(&bytes));
    let event = Event::new(event_id.clone(), ai_system, kind, SystemTime::now());
    let base = event.body().expect("an event without content serialises");
    Waiting {
        event_id,
        body: numbered(&base, id, seq),
        due: Instant::now(),
    }
}

// 26 characters of lowercase base32, 130 random bits.
fn random_id() -> String {
    let mut bytes = [0u8; 17];
    getrandom::fill(&mut bytes).expect("the OS random source is available");
    (0..26)
        .map(|i| {
            let bit = i * 5;
            let pair = u16::from_be_bytes([bytes[bit / 8], bytes[bit / 8 + 1]]);
            let n = (pair >> (11 - bit % 8)) & 31;
            char::from(ALPHABET[usize::from(n)])
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn waiting(seq: u64, due: Instant) -> Waiting {
        Waiting {
            event_id: format!("w{seq}"),
            body: Vec::new(),
            due,
        }
    }

    #[test]
    fn ids_are_random_base32() {
        let ids: Vec<String> = (0..200).map(|_| random_id()).collect();
        assert!(ids.iter().all(|id| id.len() == 26));
        assert!(
            ids.iter()
                .all(|id| id.bytes().all(|b| ALPHABET.contains(&b)))
        );
        for p in 0..26 {
            let column: HashSet<u8> = ids.iter().map(|id| id.as_bytes()[p]).collect();
            assert!(column.len() > 1, "position {p}");
        }
        let seen: HashSet<u8> = ids.iter().flat_map(|id| id.bytes()).collect();
        assert_eq!(seen.len(), 32);
    }

    #[test]
    fn numbered_bodies() {
        let event = Event::new("e1", "sys", "k", "2026-12-23T09:00:00Z");
        let body = numbered(&event.body().unwrap(), "abc", 7);
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["source"], "abc");
        assert_eq!(value["source_seq"], 7);
        assert_eq!(value["event_id"], "e1");
    }

    #[test]
    fn own_events() {
        let filler = own("sys", "abc", REFUSED, 3);
        let value: Value = serde_json::from_slice(&filler.body).unwrap();
        let hex = filler.event_id.strip_prefix("vitnum-").unwrap();
        assert_eq!(hex.len(), 32);
        assert!(
            hex.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        );
        assert_eq!(value["event_id"], filler.event_id.as_str());
        assert_eq!(value["kind"], REFUSED);
        assert_eq!(value["source_seq"], 3);
        assert!(value.get("payload").is_none() && value.get("payload_hash").is_none());
    }

    #[test]
    fn outcomes() {
        let refused = |status, code: &str| {
            Outcome::of(&Err(Error::Refused {
                status,
                code: code.to_owned(),
            }))
        };
        assert_eq!(refused(409, "source_seq_conflict"), Outcome::Unknown);
        assert_eq!(refused(409, "source_closed"), Outcome::Refused);
        assert_eq!(refused(400, "x"), Outcome::Refused);
        assert_eq!(refused(499, "x"), Outcome::Refused);
        assert_eq!(refused(500, "x"), Outcome::Unknown);
        assert_eq!(refused(302, "x"), Outcome::Unknown);
        assert_eq!(Outcome::of(&Err(Error::Unauthorized)), Outcome::Refused);
        assert_eq!(Outcome::of(&Err(Error::EventIdConflict)), Outcome::Refused);
        assert_eq!(
            Outcome::of(&Err(unavailable(Reason::Timeout, None))),
            Outcome::Unknown
        );
        let mut receipt = Receipt::new("e", 1, "h");
        receipt.heartbeat_interval = Some(30);
        assert_eq!(Outcome::of(&Ok(receipt)), Outcome::Stored(Some(30)));
    }

    #[test]
    fn numbers_awaiting_a_retry_are_capped() {
        let mut state = State::new();
        let now = Instant::now();
        for _ in 0..=PENDING {
            let seq = state.take(now);
            state.hold(&seq.to_string(), seq);
        }
        assert_eq!(state.pending.len(), PENDING);
        assert!(!state.pending.contains_key("1"));
        assert_eq!(state.pending.get("10001"), Some(&10_001));
    }

    #[test]
    fn waiting_events_are_capped() {
        let mut state = State::new();
        let now = Instant::now();
        for seq in 1..=1001 {
            state.wait(seq, waiting(seq, now));
        }
        assert_eq!(state.waiting.len(), WAITING);
        assert!(!state.waiting.contains_key(&1));
        assert!(state.waiting.contains_key(&1001));
    }

    #[test]
    fn at_most_64_are_in_flight() {
        let mut state = State::new();
        let now = Instant::now();
        for seq in 1..=100 {
            state.wait(seq, waiting(seq, now));
        }
        let first = state.due(now);
        assert_eq!(first.len(), IN_FLIGHT);
        assert_eq!(first[0].0, 1);
        assert!(state.due(now).is_empty());
        assert_eq!(state.wake(), None, "no wake-up while all are in flight");
        state.flying.remove(&1);
        state.settle(1, "w1", Outcome::Stored(None), now);
        assert_eq!(state.due(now).iter().map(|d| d.0).collect::<Vec<_>>(), [65]);
    }

    #[test]
    fn a_failed_send_waits_to_be_retried() {
        let mut state = State::new();
        let now = Instant::now();
        state.wait(1, waiting(1, now));
        state.due(now);
        state.flying.remove(&1);
        state.settle(1, "w1", Outcome::Unknown, now);
        assert_eq!(state.waiting[&1].due, now + RETRY);
        state.settle(1, "other", Outcome::Stored(None), now);
        assert!(
            state.waiting.contains_key(&1),
            "only its own answer settles it"
        );
        state.settle(1, "w1", Outcome::Refused, now);
        assert!(state.waiting.is_empty());
    }

    #[test]
    fn a_beat_while_one_waits_takes_no_number() {
        let mut state = State::new();
        let start = Instant::now();
        state.take(start);
        state.learn(Outcome::Stored(Some(1)));
        assert_eq!(state.wake(), Some(start + Duration::from_secs(1)));
        state.beat(start, "sys", "abc");
        assert!(state.waiting.is_empty(), "not due yet");
        let later = start + Duration::from_secs(1);
        state.beat(later, "sys", "abc");
        assert_eq!(state.waiting.keys().collect::<Vec<_>>(), [&2]);
        state.due(later);
        state.flying.clear();
        let body = state.waiting[&2].body.clone();
        state.settle(
            2,
            &state.waiting[&2].event_id.clone(),
            Outcome::Unknown,
            later,
        );
        let again = later + Duration::from_secs(1);
        state.beat(again, "sys", "abc");
        assert_eq!(state.next, 3);
        assert_eq!(state.waiting[&2].due, again);
        assert_eq!(state.waiting[&2].body, body);
        state.learn(Outcome::Stored(None));
        assert_eq!(state.interval, None);
    }
}
