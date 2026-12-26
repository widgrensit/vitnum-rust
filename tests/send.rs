mod common;

use std::time::{Duration, Instant};

use common::{HASH, KEY, Reply, Server, builder, chain, event, ok, reply, shown};
use serde_json::{Map, Value, json};
use vitnum::{Client, Content, Error, Reason};

async fn send_to(replies: Vec<Reply>) -> (Result<vitnum::Receipt, Error>, Server) {
    let server = Server::start(replies).await;
    let client = builder(&server.url()).build().unwrap();
    (client.send(&event()).await, server)
}

#[tokio::test]
async fn created() {
    let (result, server) = send_to(vec![ok()]).await;
    let receipt = result.unwrap();
    assert_eq!(receipt.event_id, "e1");
    assert_eq!(receipt.sequence_num, 7);
    assert_eq!(receipt.event_hash, HASH);
    assert_eq!(receipt.stream, None);
    assert_eq!(receipt.content_mode, None);

    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    let r = &requests[0];
    assert_eq!(r.line(), "POST /v1/events HTTP/1.1");
    assert_eq!(r.header("authorization").unwrap(), format!("Bearer {KEY}"));
    assert_eq!(r.header("content-type").unwrap(), "application/json");
    assert_eq!(
        r.header("user-agent").unwrap(),
        concat!("vitnum-rust/", env!("CARGO_PKG_VERSION"))
    );
    let body: Value = serde_json::from_slice(&r.body).unwrap();
    assert_eq!(
        body,
        json!({
            "event_id": "e1",
            "ai_system": "claims-triage",
            "kind": "model.call",
            "occurred_at": "2026-12-19T14:11:49.123456Z"
        })
    );
}

#[tokio::test]
async fn stored_retry_gets_the_same_receipt() {
    let body = r#"{"event_id":"e1","sequence_num":0,"event_hash":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef","stream":"s","content_mode":"hashed","extra":1}"#;
    let (first, _) = send_to(vec![reply(201, body)]).await;
    let (again, _) = send_to(vec![reply(200, body)]).await;
    let receipt = again.unwrap();
    assert_eq!(first.unwrap(), receipt);
    assert_eq!(receipt.sequence_num, 0);
    assert_eq!(receipt.stream.as_deref(), Some("s"));
    assert_eq!(receipt.content_mode.as_deref(), Some("hashed"));
}

#[tokio::test]
async fn null_labels_are_absent() {
    let body = r#"{"event_id":"e1","sequence_num":1,"event_hash":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef","stream":null,"content_mode":null}"#;
    let receipt = send_to(vec![reply(201, body)]).await.0.unwrap();
    assert_eq!(receipt.stream, None);
    assert_eq!(receipt.content_mode, None);
}

#[tokio::test]
async fn malformed_receipts() {
    let h = HASH;
    let long = "x".repeat(65);
    for body in [
        "".to_owned(),
        "not json".to_owned(),
        "[]".to_owned(),
        format!(r#"{{"sequence_num":1,"event_hash":"{h}"}}"#),
        r#"{"event_id":"e1","sequence_num":1}"#.to_owned(),
        format!(r#"{{"event_id":"e1","event_hash":"{h}"}}"#),
        format!(r#"{{"event_id":1,"sequence_num":1,"event_hash":"{h}"}}"#),
        format!(r#"{{"event_id":"e2","sequence_num":1,"event_hash":"{h}"}}"#),
        format!(r#"{{"event_id":"e1","sequence_num":-1,"event_hash":"{h}"}}"#),
        format!(r#"{{"event_id":"e1","sequence_num":1.5,"event_hash":"{h}"}}"#),
        format!(r#"{{"event_id":"e1","sequence_num":"1","event_hash":"{h}"}}"#),
        r#"{"event_id":"e1","sequence_num":1,"event_hash":null}"#.to_owned(),
        format!(
            r#"{{"event_id":"e1","sequence_num":1,"event_hash":"{}"}}"#,
            h.to_uppercase()
        ),
        format!(
            r#"{{"event_id":"e1","sequence_num":1,"event_hash":"{}"}}"#,
            &h[1..]
        ),
        format!(r#"{{"event_id":"e1","sequence_num":1,"event_hash":"{h}0"}}"#),
        format!(
            r#"{{"event_id":"e1","sequence_num":1,"event_hash":"{}g"}}"#,
            &h[1..]
        ),
        format!(r#"{{"event_id":"e1","sequence_num":1,"event_hash":"{h}","stream":"a\u0001b"}}"#),
        format!(r#"{{"event_id":"e1","sequence_num":1,"event_hash":"{h}","stream":""}}"#),
        format!(r#"{{"event_id":"e1","sequence_num":1,"event_hash":"{h}","stream":5}}"#),
        format!(
            r#"{{"event_id":"e1","sequence_num":1,"event_hash":"{h}","content_mode":"{long}"}}"#
        ),
    ] {
        for status in [200, 201] {
            let (result, server) = send_to(vec![reply(status, &body)]).await;
            assert_eq!(
                shown(&result),
                "unavailable: malformed_receipt",
                "{status} {body}"
            );
            assert_eq!(server.requests().len(), 1);
        }
    }
}

#[tokio::test]
async fn unauthorized() {
    let (result, server) = send_to(vec![reply(401, r#"{"error":"unauthorized"}"#)]).await;
    assert!(matches!(result, Err(Error::Unauthorized)));
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test]
async fn conflict() {
    let (result, server) = send_to(vec![reply(409, "")]).await;
    assert!(matches!(result, Err(Error::EventIdConflict)));
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test]
async fn a_conflict_names_its_code() {
    for (body, shown_as) in [
        (r#"{"error":"event_id_conflict"}"#, "event id conflict"),
        (r#"{"error":5}"#, "event id conflict"),
        (r#"{"error":"source_closed"}"#, "refused: 409 source_closed"),
        (
            r#"{"error":"source_seq_conflict"}"#,
            "refused: 409 source_seq_conflict",
        ),
    ] {
        let (result, server) = send_to(vec![reply(409, body)]).await;
        assert_eq!(shown(&result), shown_as, "{body}");
        assert_eq!(server.requests().len(), 1);
    }
}

#[tokio::test]
async fn a_receipt_carries_the_heartbeat_interval() {
    let with = |v: &str| {
        format!(
            r#"{{"event_id":"e1","sequence_num":1,"event_hash":"{HASH}","heartbeat_interval":{v}}}"#
        )
    };
    for (value, interval) in [("1", Some(1)), ("86400", Some(86400)), ("null", None)] {
        let receipt = send_to(vec![reply(201, &with(value))]).await.0.unwrap();
        assert_eq!(receipt.heartbeat_interval, interval, "{value}");
    }
    let receipt = send_to(vec![ok()]).await.0.unwrap();
    assert_eq!(receipt.heartbeat_interval, None);
    for value in ["0", "86401", "-1", "1.5", r#""60""#, "[]", "4294967297"] {
        let (result, _) = send_to(vec![reply(201, &with(value))]).await;
        assert_eq!(shown(&result), "unavailable: malformed_receipt", "{value}");
    }
}

#[tokio::test]
async fn reserved_kinds_are_not_sent() {
    let server = Server::start(vec![ok()]).await;
    let client = builder(&server.url()).build().unwrap();
    for kind in ["vitnum.heartbeat", "vitnum.source_closed", "vitnum.x"] {
        let mut e = event();
        e.kind = kind.to_owned();
        let result = client.send(&e).await;
        assert_eq!(shown(&result), "invalid event: kind: reserved_kind");
    }
    assert!(server.requests().is_empty());
}

#[tokio::test]
async fn invalid_event() {
    let body = r#"{"error":"invalid_event","field":"occurred_at","code":"not_rfc3339"}"#;
    let (result, server) = send_to(vec![reply(400, body)]).await;
    let Err(Error::InvalidEvent { field, code }) = result else {
        panic!("{result:?}")
    };
    assert_eq!(
        (field.as_str(), code.as_str()),
        ("occurred_at", "not_rfc3339")
    );
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test]
async fn other_bad_requests() {
    for (body, code) in [
        (r#"{"error":"bad_json"}"#, "bad_json"),
        (
            r#"{"error":"invalid_event","field":1,"code":"c"}"#,
            "invalid_event",
        ),
        (r#"{"error":"invalid_event","field":"f"}"#, "invalid_event"),
        (r#"{"error":5}"#, "unknown"),
        ("[]", "unknown"),
        ("oops", "unknown"),
    ] {
        let (result, server) = send_to(vec![reply(400, body)]).await;
        assert_eq!(shown(&result), format!("refused: 400 {code}"), "{body}");
        assert_eq!(server.requests().len(), 1);
    }
}

#[tokio::test]
async fn busy_answers_are_retried() {
    for status in [429, 503] {
        for retry_after in [Some("1"), Some("0"), None, Some("abc")] {
            let busy = match retry_after {
                Some(v) => reply(status, "").header("retry-after", v),
                None => reply(status, ""),
            };
            let start = Instant::now();
            let (result, server) = send_to(vec![busy, ok()]).await;
            assert!(result.is_ok(), "{status} {retry_after:?}");
            assert_eq!(server.requests().len(), 2);
            let least = if retry_after == Some("0") { 1 } else { 1000 };
            assert!(start.elapsed() >= Duration::from_millis(least));
        }
    }
}

#[tokio::test]
async fn long_busy_waits_are_not_retried() {
    for status in [429, 503] {
        let busy = reply(status, "").header("retry-after", "3");
        let (result, server) = send_to(vec![busy, ok()]).await;
        assert_eq!(shown(&result), format!("unavailable: status_{status}"));
        assert!(std::error::Error::source(&result.unwrap_err()).is_none());
        assert_eq!(server.requests().len(), 1);
    }
}

#[tokio::test]
async fn gateway_errors_are_retried() {
    for status in [502, 504] {
        let start = Instant::now();
        let (result, server) = send_to(vec![reply(status, ""), ok()]).await;
        assert!(result.is_ok());
        assert_eq!(server.requests().len(), 2);
        assert!(start.elapsed() >= Duration::from_millis(251));
    }
}

#[tokio::test]
async fn everything_else_is_refused() {
    for status in [
        202, 301, 302, 303, 307, 308, 403, 404, 408, 413, 418, 500, 501,
    ] {
        for (body, code) in [(r#"{"error":"nope"}"#, "nope"), ("", "unknown")] {
            let (result, server) = send_to(vec![reply(status, body), ok()]).await;
            assert_eq!(shown(&result), format!("refused: {status} {code}"));
            assert_eq!(server.requests().len(), 1);
        }
    }
}

#[tokio::test]
async fn redirects_are_not_followed() {
    let other = Server::start(vec![ok()]).await;
    let location = format!("{}/v1/events", other.url());
    let (result, server) = send_to(vec![reply(307, "").header("location", &location)]).await;
    assert_eq!(shown(&result), "refused: 307 unknown");
    assert_eq!(server.requests().len(), 1);
    assert_eq!(other.connections(), 0);
}

#[tokio::test]
async fn lost_connections_are_retried() {
    let (result, server) = send_to(vec![Reply::Drop, ok()]).await;
    assert!(result.is_ok());
    assert_eq!(server.requests().len(), 2);
}

#[tokio::test]
async fn bodies_cut_short_are_retried() {
    let (result, server) = send_to(vec![Reply::Truncated, ok()]).await;
    assert!(result.is_ok());
    assert_eq!(server.requests().len(), 2);
}

#[tokio::test]
async fn lost_connections_until_attempts_run_out() {
    let (result, server) = send_to(vec![Reply::Drop]).await;
    let err = result.unwrap_err();
    assert_eq!(err.to_string(), "unavailable: connection");
    assert!(std::error::Error::source(&err).is_some());
    assert_eq!(server.requests().len(), 3);
}

#[tokio::test]
async fn timeouts_are_retried() {
    let server = Server::start(vec![ok().delay(Duration::from_secs(3)), ok()]).await;
    let client = builder(&server.url())
        .timeout(Duration::from_millis(200))
        .build()
        .unwrap();
    assert!(client.send(&event()).await.is_ok());
    assert_eq!(server.requests().len(), 2);
}

#[tokio::test]
async fn refused_connections_are_retried() {
    let addr = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap()
    };
    let client = builder(&format!("http://{addr}"))
        .attempts(2)
        .build()
        .unwrap();
    let start = Instant::now();
    let result = client.send(&event()).await;
    let err = result.unwrap_err();
    assert_eq!(err.reason(), Some(Reason::Connection));
    let detail = chain(&err);
    assert!(detail.to_lowercase().contains("refused"), "{detail}");
    assert!(start.elapsed() >= Duration::from_millis(251));
}

#[tokio::test]
async fn every_attempt_sends_the_same_bytes() {
    let busy = reply(503, "").header("retry-after", "0");
    let server = Server::start(vec![busy.clone(), reply(502, ""), ok()]).await;
    let client = builder(&server.url()).build().unwrap();
    let mut e = event();
    e.content = Content::Payload(Map::from_iter([("n".to_owned(), json!(1.5))]));
    e.occurred_at = std::time::SystemTime::now().into();
    assert!(client.send(&e).await.is_ok());
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    assert!(requests.iter().all(|r| r.body == requests[0].body));
}

#[tokio::test]
async fn attempts_are_honoured() {
    let busy = reply(503, "").header("retry-after", "0");
    let server = Server::start(vec![busy]).await;
    let client = builder(&server.url()).attempts(2).build().unwrap();
    let result = client.send(&event()).await;
    assert_eq!(result.unwrap_err().reason(), Some(Reason::Status503));
    assert_eq!(server.requests().len(), 2);

    let one = builder(&server.url()).attempts(1).build().unwrap();
    let result = one.send(&event()).await;
    assert_eq!(result.unwrap_err().reason(), Some(Reason::Status503));
    assert_eq!(server.requests().len(), 3);
}

#[tokio::test]
async fn deadline_stops_retries() {
    let busy = reply(503, "").header("retry-after", "1");
    let server = Server::start(vec![busy]).await;
    let client = builder(&server.url())
        .attempts(10)
        .deadline(Duration::from_millis(1500))
        .build()
        .unwrap();
    let start = Instant::now();
    assert_eq!(
        shown(&client.send(&event()).await),
        "unavailable: status_503"
    );
    assert!(start.elapsed() < Duration::from_millis(1500));
    assert_eq!(server.requests().len(), 2);
}

#[tokio::test]
async fn an_attempt_gets_only_the_time_left() {
    let server = Server::start(vec![ok().delay(Duration::from_secs(3))]).await;
    let client = builder(&server.url())
        .deadline(Duration::from_millis(300))
        .build()
        .unwrap();
    let start = Instant::now();
    let err = client.send(&event()).await.unwrap_err();
    assert_eq!(err.reason(), Some(Reason::Timeout));
    assert!(std::error::Error::source(&err).is_some());
    assert!(start.elapsed() < Duration::from_millis(1000));
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test]
async fn huge_deadline() {
    let server = Server::start(vec![reply(502, ""), ok()]).await;
    let client = builder(&server.url())
        .deadline(Duration::MAX)
        .timeout(Duration::MAX)
        .build()
        .unwrap();
    assert!(client.send(&event()).await.is_ok());
    assert_eq!(server.requests().len(), 2);
}

fn padded(json: &str, len: usize) -> String {
    format!("{json}{}", " ".repeat(len - json.len()))
}

#[tokio::test]
async fn bodies_up_to_64_kib_are_read() {
    let (result, _) = send_to(vec![reply(201, &padded(common::RECEIPT, 64 * 1024))]).await;
    assert!(result.is_ok());
}

#[tokio::test]
async fn larger_bodies_are_not_read() {
    let big = padded(common::RECEIPT, 64 * 1024 + 1);
    let (result, server) = send_to(vec![reply(201, &big)]).await;
    assert_eq!(shown(&result), "unavailable: malformed_receipt");
    assert_eq!(server.requests().len(), 1);

    let mut raw = b"HTTP/1.1 200 X\r\nconnection: close\r\n\r\n".to_vec();
    raw.extend_from_slice(big.as_bytes());
    let (result, server) = send_to(vec![Reply::Raw(raw)]).await;
    assert_eq!(shown(&result), "unavailable: malformed_receipt");
    assert_eq!(server.requests().len(), 1);

    let refusal = padded(r#"{"error":"nope"}"#, 1 << 20);
    let (result, _) = send_to(vec![reply(404, &refusal)]).await;
    assert_eq!(shown(&result), "refused: 404 unknown");

    let busy = reply(503, &refusal).header("retry-after", "0");
    let (result, server) = send_to(vec![busy, ok()]).await;
    assert!(result.is_ok());
    assert_eq!(server.requests().len(), 2);
}

#[tokio::test]
async fn server_text_is_checked() {
    let long = "x".repeat(65);
    for (status, body, want) in [
        (
            400,
            r#"{"error":"invalid_event","field":"a b","code":"c"}"#.to_owned(),
            "refused: 400 unknown",
        ),
        (
            400,
            r#"{"error":"invalid_event","field":"f","code":"\u00e5"}"#.to_owned(),
            "invalid event: f: unknown",
        ),
        (
            404,
            format!(r#"{{"error":"{long}"}}"#),
            "refused: 404 unknown",
        ),
        (
            404,
            r#"{"error":"a\nb"}"#.to_owned(),
            "refused: 404 unknown",
        ),
        (
            404,
            r#"{"error":"not_found"}"#.to_owned(),
            "refused: 404 not_found",
        ),
    ] {
        let (result, _) = send_to(vec![reply(status, &body)]).await;
        assert_eq!(shown(&result), want, "{body}");
    }
}

#[tokio::test]
async fn retry_after_two_seconds_is_retried() {
    let start = Instant::now();
    let busy = reply(429, "").header("retry-after", " 2 ");
    let (result, server) = send_to(vec![busy, ok()]).await;
    assert!(result.is_ok());
    assert_eq!(server.requests().len(), 2);
    assert!(start.elapsed() >= Duration::from_secs(2));
}

#[tokio::test]
async fn deadline_bounds_a_slow_body() {
    let server = Server::start(vec![Reply::Dribble]).await;
    let client = builder(&server.url())
        .deadline(Duration::from_millis(600))
        .build()
        .unwrap();
    let start = Instant::now();
    let err = client.send(&event()).await.unwrap_err();
    assert_eq!(err.reason(), Some(Reason::Timeout));
    assert!(
        start.elapsed() < Duration::from_millis(1500),
        "{:?}",
        start.elapsed()
    );
}

#[test]
fn receipt_for_mocks() {
    let r = vitnum::Receipt::new("e1", 3, HASH);
    assert_eq!(
        (r.event_id.as_str(), r.sequence_num, r.event_hash.as_str()),
        ("e1", 3, HASH)
    );
    assert_eq!((r.stream, r.content_mode), (None, None));
}

#[test]
fn builder_debug_hides_user_info_and_query() {
    let b = Client::builder("https://user:secret@h/base?token=abc#frag").key(KEY);
    let shown = format!("{b:?}");
    assert!(
        !shown.contains("secret") && !shown.contains("abc") && !shown.contains(KEY),
        "{shown}"
    );
    assert!(shown.contains("https://h/base"), "{shown}");
}

#[tokio::test]
async fn base_path_is_kept() {
    let server = Server::start(vec![ok()]).await;
    let client = builder(&format!("{}/base//", server.url()))
        .build()
        .unwrap();
    assert!(client.send(&event()).await.is_ok());
    assert_eq!(server.requests()[0].line(), "POST /base/v1/events HTTP/1.1");
}

#[tokio::test]
async fn optional_fields_are_sent() {
    let server = Server::start(vec![ok()]).await;
    let client = builder(&server.url()).build().unwrap();
    let mut e = event();
    e.occurred_at = String::from("2026-12-19T14:11:49Z").into();
    e.trace_id = Some("t1".into());
    e.parent_event_id = Some("p1".into());
    e.content = Content::Hash("ab".repeat(32));
    client.send(&e).await.unwrap();
    let body: Value = serde_json::from_slice(&server.requests()[0].body).unwrap();
    assert_eq!(body["occurred_at"], "2026-12-19T14:11:49Z");
    assert_eq!(body["trace_id"], "t1");
    assert_eq!(body["parent_event_id"], "p1");
    assert_eq!(body["payload_hash"], "ab".repeat(32));
    assert!(body.get("payload").is_none());
}

#[tokio::test]
async fn payload_is_sent_as_it_is() {
    let server = Server::start(vec![ok()]).await;
    let client = builder(&server.url()).build().unwrap();
    let mut e = event();
    e.content = Content::Payload(Map::from_iter([("model".to_owned(), json!("m"))]));
    client.send(&e).await.unwrap();
    let body: Value = serde_json::from_slice(&server.requests()[0].body).unwrap();
    assert_eq!(body["payload"], json!({"model": "m"}));
    assert!(body.get("payload_hash").is_none());
}

#[tokio::test]
async fn shared_between_tasks() {
    fn shareable<T: Clone + Send + Sync + 'static>() {}
    shareable::<Client>();

    let server = Server::start(vec![ok()]).await;
    let client = builder(&server.url()).build().unwrap();
    let tasks: Vec<_> = (0..8)
        .map(|_| {
            let c = client.clone();
            tokio::spawn(async move { c.send(&event()).await })
        })
        .collect();
    for t in tasks {
        assert!(t.await.unwrap().is_ok());
    }
    assert_eq!(server.requests().len(), 8);
}

#[test]
fn url_rules() {
    for url in [
        "https://vitnum.example.eu",
        "https://vitnum.example.eu/base/",
        "http://localhost:4000",
        "http://127.0.0.1:4000",
        "http://[::1]:4000",
    ] {
        assert!(builder(url).build().is_ok(), "{url}");
    }
    for url in [
        "http://vitnum.example.eu",
        "http://192.168.1.1",
        "https://user@vitnum.example.eu",
        "https://user:pw@vitnum.example.eu",
        "https://vitnum.example.eu/?a=1",
        "https://vitnum.example.eu/#top",
        "ws://localhost",
        "vitnum.example.eu",
        "",
    ] {
        assert_eq!(builder(url).build().unwrap_err().what(), "url", "{url}");
    }
}

#[test]
fn literal_key_rules() {
    for key in [
        "",
        "vtn",
        "abc_123",
        "vtn_a b",
        "vtn_\u{e9}",
        "vtn_a\nb",
        "VTN_abc",
    ] {
        let err = Client::builder("https://h").key(key).build().unwrap_err();
        assert_eq!(err.what(), "key", "{key:?}");
    }
    assert!(Client::builder("https://h").key("vtn_!~").build().is_ok());
}

#[test]
fn options_must_be_positive() {
    let err = |b: vitnum::Builder| b.build().unwrap_err().what();
    assert_eq!(err(builder("https://h").timeout(Duration::ZERO)), "timeout");
    assert_eq!(err(builder("https://h").attempts(0)), "attempts");
    assert_eq!(
        err(builder("https://h").deadline(Duration::ZERO)),
        "deadline"
    );
    assert!(
        builder("https://h")
            .timeout(Duration::from_micros(1))
            .attempts(1)
            .deadline(Duration::from_micros(1))
            .build()
            .is_ok()
    );
}

#[tokio::test]
async fn key_is_never_printed() {
    let b = builder("https://h");
    assert!(!format!("{b:?}").contains(KEY));
    let client = b.build().unwrap();
    assert!(!format!("{client:?}").contains(KEY));
    assert!(format!("{client:?}").contains("<redacted>"));

    let server = Server::start(vec![
        reply(401, ""),
        reply(409, ""),
        reply(400, r#"{"error":"invalid_event","field":"f","code":"c"}"#),
        reply(404, ""),
        reply(200, "{}"),
    ])
    .await;
    let client = builder(&server.url()).build().unwrap();
    for _ in 0..5 {
        let err = client.send(&event()).await.unwrap_err();
        assert!(!format!("{err:?} {err}").contains(KEY));
    }
    let gone = builder("http://127.0.0.1:1").attempts(1).build().unwrap();
    let err = gone.send(&event()).await.unwrap_err();
    assert!(!format!("{err:?} {}", chain(&err)).contains(KEY));
    assert!(
        !format!("{err:?}").contains("/v1/events"),
        "the cause holds no URL"
    );
}

#[test]
fn errors_display() {
    let shown: Vec<String> = [
        Error::Unauthorized,
        Error::EventIdConflict,
        Error::InvalidEvent {
            field: "f".into(),
            code: "c".into(),
        },
        Error::Refused {
            status: 404,
            code: "unknown".into(),
        },
        Error::Unavailable {
            reason: Reason::Timeout,
            source: None,
        },
    ]
    .iter()
    .map(ToString::to_string)
    .collect();
    assert_eq!(
        shown,
        [
            "unauthorized",
            "event id conflict",
            "invalid event: f: c",
            "refused: 404 unknown",
            "unavailable: timeout"
        ]
    );
    let names: Vec<&str> = [
        Reason::Status429,
        Reason::Status502,
        Reason::Status503,
        Reason::Status504,
        Reason::Timeout,
        Reason::Connection,
        Reason::Tls,
        Reason::Config,
        Reason::MalformedReceipt,
        Reason::KeyUnavailable,
        Reason::SourceClosed,
    ]
    .iter()
    .map(|r| r.as_str())
    .collect();
    assert_eq!(
        names,
        [
            "status_429",
            "status_502",
            "status_503",
            "status_504",
            "timeout",
            "connection",
            "tls",
            "config",
            "malformed_receipt",
            "key_unavailable",
            "source_closed"
        ]
    );
    assert_eq!(Reason::Tls.to_string(), "tls");
    assert_eq!(Error::Unauthorized.reason(), None);
    let arg = builder("ftp://h").build().unwrap_err();
    assert_eq!(arg.to_string(), "invalid argument: url");
    let _: &dyn std::error::Error = &arg;
}
