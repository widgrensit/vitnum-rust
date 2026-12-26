mod common;

use std::time::Duration;

use common::{KEY, Server, builder, receipt, reply};
use serde_json::Value;
use tokio::time::{Instant, sleep};
use vitnum::{Error, Event, NumberedSource, Reason};

const SYSTEM: &str = "claims-triage";

fn event(id: &str) -> Event {
    Event::new(id, SYSTEM, "model.call", "2026-12-23T09:00:00Z")
}

fn source(server: &Server) -> NumberedSource {
    let client = builder(&server.url())
        .attempts(1)
        .deadline(Duration::from_secs(1))
        .build()
        .unwrap();
    NumberedSource::new(client, SYSTEM)
}

async fn stored(interval: Option<u32>) -> Server {
    Server::answering(move |b| receipt(b, interval)).await
}

fn numbers(server: &Server) -> Vec<(String, u64)> {
    numbered(&server.bodies())
}

fn numbered(bodies: &[Value]) -> Vec<(String, u64)> {
    bodies
        .iter()
        .map(|b| {
            (
                b["kind"].as_str().unwrap().to_owned(),
                b["source_seq"].as_u64().unwrap(),
            )
        })
        .collect()
}

fn has(server: &Server, kind: &str, seq: u64) -> bool {
    numbers(server).contains(&(kind.to_owned(), seq))
}

async fn wait_for(done: impl Fn() -> bool) -> bool {
    let until = Instant::now() + Duration::from_secs(5);
    while Instant::now() < until {
        if done() {
            return true;
        }
        sleep(Duration::from_millis(50)).await;
    }
    false
}

#[tokio::test]
async fn events_are_numbered_from_one() {
    let server = stored(None).await;
    let source = source(&server);
    for id in ["a", "b", "c"] {
        source.send(&event(id)).await.unwrap();
    }
    let bodies = server.bodies();
    let seqs: Vec<u64> = bodies
        .iter()
        .map(|b| b["source_seq"].as_u64().unwrap())
        .collect();
    assert_eq!(seqs, [1, 2, 3]);
    assert!(bodies.iter().all(|b| b["source"] == source.id()));
    assert_eq!(source.id().len(), 26);
    assert!(
        source
            .id()
            .bytes()
            .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b))
    );
    assert_ne!(source.id(), self::source(&server).id());
}

#[tokio::test]
async fn a_retry_keeps_its_number() {
    let server = Server::answering(|_| reply(502, "")).await;
    let source = source(&server);
    let lost = source.send(&event("a")).await.unwrap_err();
    assert_eq!(lost.reason(), Some(Reason::Status502));
    server.answer(|b| receipt(b, None));
    source.send(&event("a")).await.unwrap();
    source.send(&event("b")).await.unwrap();
    let seqs: Vec<(String, u64)> = server
        .bodies()
        .iter()
        .map(|b| {
            (
                b["event_id"].as_str().unwrap().to_owned(),
                b["source_seq"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(seqs, [("a".into(), 1), ("a".into(), 1), ("b".into(), 2)]);
}

#[tokio::test]
async fn a_refused_number_is_recorded_as_refused() {
    let server = Server::answering(|b| {
        if b["kind"] == "bad.kind" {
            reply(
                400,
                r#"{"error":"invalid_event","field":"kind","code":"invalid_kind"}"#,
            )
        } else {
            receipt(b, None)
        }
    })
    .await;
    let source = source(&server);
    let mut bad = event("a");
    bad.kind = "bad.kind".into();
    bad.content = vitnum::Content::Hash("ab".repeat(32));
    let refused = source.send(&bad).await.unwrap_err();
    assert_eq!(refused.to_string(), "invalid event: kind: invalid_kind");
    assert!(wait_for(|| has(&server, "vitnum.refused", 1)).await);
    source.send(&event("b")).await.unwrap();
    assert_eq!(numbers(&server).last().unwrap(), &("model.call".into(), 2));
    let filler = server
        .bodies()
        .into_iter()
        .find(|b| b["kind"] == "vitnum.refused")
        .unwrap();
    assert!(filler.get("payload").is_none() && filler.get("payload_hash").is_none());
    assert_eq!(filler["source"], source.id());
}

#[tokio::test]
async fn only_a_4xx_answer_is_refused() {
    let server = Server::answering(|b| match b["event_id"].as_str().unwrap() {
        "seq" => reply(409, r#"{"error":"source_seq_conflict"}"#),
        "key" => reply(401, ""),
        "taken" => reply(409, r#"{"error":"event_id_conflict"}"#),
        "down" => reply(500, ""),
        "edge" => reply(499, ""),
        _ => receipt(b, None),
    })
    .await;
    let source = source(&server);
    for id in ["seq", "key", "taken", "down", "edge"] {
        let _ = source.send(&event(id)).await;
    }
    let refused = || {
        let mut seqs: Vec<u64> = numbers(&server)
            .into_iter()
            .filter(|(k, _)| k == "vitnum.refused")
            .map(|(_, n)| n)
            .collect();
        seqs.sort_unstable();
        seqs
    };
    assert!(wait_for(|| refused().len() >= 3).await);
    sleep(Duration::from_millis(200)).await;
    assert_eq!(refused(), [2, 3, 5]);
}

#[tokio::test]
async fn a_quiet_source_sends_heartbeats() {
    let server = stored(Some(1)).await;
    let source = source(&server);
    let receipt = source.send(&event("a")).await.unwrap();
    assert_eq!(receipt.heartbeat_interval, Some(1));
    assert!(wait_for(|| has(&server, "vitnum.heartbeat", 2)).await);
    let beat = server
        .bodies()
        .into_iter()
        .find(|b| b["kind"] == "vitnum.heartbeat")
        .unwrap();
    assert_eq!(beat["source"], source.id());
    assert_eq!(beat["ai_system"], SYSTEM);
    assert!(beat.get("payload").is_none() && beat.get("payload_hash").is_none());
}

#[tokio::test]
async fn a_number_puts_the_heartbeat_off() {
    let server = stored(Some(1)).await;
    let source = source(&server);
    source.send(&event("a")).await.unwrap();
    sleep(Duration::from_millis(600)).await;
    source.send(&event("b")).await.unwrap();
    sleep(Duration::from_millis(600)).await;
    assert_eq!(numbers(&server).len(), 2);
    assert!(wait_for(|| has(&server, "vitnum.heartbeat", 3)).await);
}

// During an outage the waiting heartbeat is sent again with the same body,
// and no number is taken for another, so the outage leaves no gap.
#[tokio::test]
async fn a_heartbeat_that_does_not_arrive_is_sent_again() {
    let server = stored(Some(1)).await;
    let source = source(&server);
    source.send(&event("a")).await.unwrap();
    server.answer(|_| reply(502, ""));
    sleep(Duration::from_millis(2600)).await;
    let during: Vec<Vec<u8>> = server
        .requests()
        .into_iter()
        .filter(|r| r.body.windows(16).any(|w| w == b"vitnum.heartbeat"))
        .map(|r| r.body)
        .collect();
    assert!(during.len() >= 2, "sent again: {}", during.len());
    assert!(during.iter().all(|b| *b == during[0]), "the same body");
    let seen = server.requests().len();
    server.answer(|b| receipt(b, Some(1)));
    assert!(
        wait_for(|| numbered(&server.bodies()[seen..])
            .iter()
            .any(|(k, _)| k == "vitnum.heartbeat"))
        .await
    );
    source.send(&event("b")).await.unwrap();
    let mut seqs: Vec<u64> = numbers(&server).into_iter().map(|(_, n)| n).collect();
    seqs.sort_unstable();
    seqs.dedup();
    assert_eq!(seqs, (1..=seqs.len() as u64).collect::<Vec<_>>());
    let last = *seqs.last().unwrap();
    assert!(has(&server, "model.call", last));
}

#[tokio::test]
async fn close_sends_the_last_number() {
    let server = stored(Some(1)).await;
    let source = source(&server);
    source.send(&event("a")).await.unwrap();
    source.send(&event("b")).await.unwrap();
    source.close().await.unwrap();
    assert_eq!(
        numbers(&server).last().unwrap(),
        &("vitnum.source_closed".into(), 3)
    );
    let closed = server.bodies().pop().unwrap();
    let hex = closed["event_id"]
        .as_str()
        .unwrap()
        .strip_prefix("vitnum-")
        .unwrap()
        .to_owned();
    assert_eq!(hex.len(), 32);
    assert!(
        hex.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    );

    let after = source.send(&event("c")).await.unwrap_err();
    assert_eq!(after.reason(), Some(Reason::SourceClosed));
    let again = source.close().await.unwrap_err();
    assert_eq!(again.reason(), Some(Reason::SourceClosed));
    sleep(Duration::from_millis(1500)).await;
    assert_eq!(server.requests().len(), 3, "no heartbeat after the close");
}

#[tokio::test]
async fn close_sends_what_is_waiting_first() {
    let server = stored(Some(1)).await;
    let source = source(&server);
    source.send(&event("a")).await.unwrap();
    server.answer(|_| reply(502, ""));
    assert!(wait_for(|| has(&server, "vitnum.heartbeat", 2)).await);
    sleep(Duration::from_millis(100)).await;
    let seen = server.requests().len();
    server.answer(|b| receipt(b, Some(1)));
    source.close().await.unwrap();
    let after = numbered(&server.bodies()[seen..]);
    assert_eq!(after.last().unwrap(), &("vitnum.source_closed".into(), 3));
    assert!(after.contains(&("vitnum.heartbeat".into(), 2)));
}

#[tokio::test]
async fn a_refusal_just_before_close_is_still_filled() {
    let server = Server::answering(|b| {
        if b["kind"] == "bad.kind" {
            reply(400, r#"{"error":"invalid_event"}"#)
        } else {
            receipt(b, None)
        }
    })
    .await;
    let source = source(&server);
    let mut bad = event("a");
    bad.kind = "bad.kind".into();
    source.send(&bad).await.unwrap_err();
    source.close().await.unwrap();
    let after = numbers(&server);
    let refused = after
        .iter()
        .position(|n| *n == ("vitnum.refused".into(), 1));
    let closed = after
        .iter()
        .position(|n| *n == ("vitnum.source_closed".into(), 2));
    assert!(refused.unwrap() < closed.unwrap(), "{after:?}");
}

#[tokio::test]
async fn a_failed_close_is_an_error() {
    let server = Server::answering(|_| reply(422, r#"{"error":"nope"}"#)).await;
    let err = source(&server).close().await.unwrap_err();
    assert!(matches!(err, Error::Refused { status: 422, ref code } if code == "nope"));
}

#[tokio::test]
async fn another_system_or_a_reserved_kind_is_refused() {
    let server = stored(None).await;
    let source = source(&server);
    let mut other = event("a");
    other.ai_system = "other".into();
    let err = source.send(&other).await.unwrap_err();
    assert_eq!(err.to_string(), "invalid event: ai_system: other_ai_system");
    for kind in ["vitnum.heartbeat", "vitnum.refused", "vitnum.other"] {
        let mut own = event("b");
        own.kind = kind.into();
        let err = source.send(&own).await.unwrap_err();
        assert_eq!(err.to_string(), "invalid event: kind: reserved_kind");
    }
    assert!(server.requests().is_empty());
    source.send(&event("c")).await.unwrap();
    assert_eq!(numbers(&server), [("model.call".into(), 1)]);
}

#[tokio::test]
async fn a_dropped_source_stops_sending() {
    let server = stored(Some(1)).await;
    let source = source(&server);
    source.send(&event("a")).await.unwrap();
    drop(source);
    sleep(Duration::from_millis(1500)).await;
    assert_eq!(numbers(&server), [("model.call".into(), 1)]);
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_between_tasks() {
    fn shareable<T: Clone + Send + Sync + 'static>() {}
    shareable::<NumberedSource>();
    let server = stored(None).await;
    let source = source(&server);
    let tasks: Vec<_> = (0..20)
        .map(|n| {
            let source = source.clone();
            tokio::spawn(async move { source.send(&event(&format!("e{n}"))).await })
        })
        .collect();
    for task in tasks {
        task.await.unwrap().unwrap();
    }
    let mut seqs: Vec<u64> = numbers(&server).into_iter().map(|(_, n)| n).collect();
    seqs.sort_unstable();
    assert_eq!(seqs, (1..=20).collect::<Vec<_>>());
}

#[tokio::test]
async fn the_key_is_kept_out() {
    let server = Server::answering(|_| reply(401, "")).await;
    let source = source(&server);
    let shown = format!("{source:?}");
    assert!(!shown.contains(KEY), "{shown}");
    assert!(shown.contains(source.id()));
    let err = source.send(&event("a")).await.unwrap_err();
    assert!(!format!("{err:?} {err}").contains(KEY));
    let err = source.close().await.unwrap_err();
    assert!(!format!("{err:?} {err}").contains(KEY));
}
