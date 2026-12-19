mod common;

use common::{KEY, Server, builder, event, ok, reply};
use std::time::{Duration, Instant};
use vitnum::{Client, Error, Reason};

// Changing the environment while another thread reads it is undefined
// behaviour, so every environment case runs in this one test, in its own
// test binary, and on a current-thread runtime.
#[tokio::test(flavor = "current_thread")]
async fn env_key() {
    const NAME: &str = "VITNUM_RUST_TEST_KEY";
    let set = |v: &str| unsafe { std::env::set_var(NAME, v) };
    let unset = || unsafe { std::env::remove_var(NAME) };

    unset();
    let err = Client::builder("https://h")
        .key_env(NAME)
        .build()
        .unwrap_err();
    assert_eq!(err.what(), "key");

    if std::env::var_os("VITNUM_KEY").is_none() {
        let err = Client::builder("https://h").build().unwrap_err();
        assert_eq!(err.what(), "key", "VITNUM_KEY is the default");
    }

    set("vtn_\u{e9}");
    let err = Client::builder("https://h")
        .key_env(NAME)
        .build()
        .unwrap_err();
    assert_eq!(err.what(), "key");

    set("not_a_key");
    assert!(Client::builder("https://h").key_env(NAME).build().is_err());
    assert!(Client::builder("https://h").key_env("").build().is_err());
    assert!(Client::builder("https://h").key_env("A=B").build().is_err());

    let server = Server::start(vec![ok()]).await;
    set("vtn_first");
    let client = Client::builder(server.url()).key_env(NAME).build().unwrap();
    assert!(!format!("{client:?}").contains("vtn_first"));
    assert!(format!("{client:?}").contains(NAME));

    client.send(&event()).await.unwrap();
    set("vtn_second");
    client.send(&event()).await.unwrap();
    let auth: Vec<_> = server
        .requests()
        .iter()
        .map(|r| r.header("authorization").unwrap())
        .collect();
    assert_eq!(auth, ["Bearer vtn_first", "Bearer vtn_second"]);

    set("vtn_bad key");
    let reason = |r: Result<vitnum::Receipt, Error>| r.unwrap_err().reason();
    assert_eq!(
        reason(client.send(&event()).await),
        Some(Reason::KeyUnavailable)
    );
    unset();
    assert_eq!(
        reason(client.send(&event()).await),
        Some(Reason::KeyUnavailable)
    );
    assert_eq!(server.requests().len(), 2);

    proxies().await;
}

const PROXY_VARS: [&str; 8] = [
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
    "NO_PROXY",
    "no_proxy",
];

fn clear_proxies() {
    for name in PROXY_VARS {
        unsafe { std::env::remove_var(name) };
    }
}

fn set_proxies(names: &[&str], value: &str) {
    clear_proxies();
    for name in names {
        unsafe { std::env::set_var(name, value) };
    }
}

async fn proxies() {
    // An http URL (loopback only) never goes through a proxy, so the key is
    // never sent in clear text to one.
    let proxy = Server::start(vec![ok()]).await;
    let server = Server::start(vec![ok()]).await;
    set_proxies(
        &["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"],
        &proxy.url(),
    );
    let client = builder(&server.url()).build().unwrap();
    client.send(&event()).await.unwrap();
    assert_eq!(server.requests().len(), 1);
    assert_eq!(proxy.connections(), 0);

    // An https URL still uses the proxy, through CONNECT, and the key stays
    // inside the tunnel.
    let proxy = Server::start(vec![reply(502, "")]).await;
    set_proxies(&["HTTPS_PROXY"], &proxy.url());
    let client = builder("https://vitnum.example.eu")
        .attempts(1)
        .build()
        .unwrap();
    let err = client.send(&event()).await.unwrap_err();
    assert_eq!(err.reason(), Some(Reason::Connection));
    let seen = proxy.requests();
    assert_eq!(seen.len(), 1);
    assert!(
        seen[0].line().starts_with("CONNECT vitnum.example.eu:443 "),
        "{}",
        seen[0].line()
    );
    assert!(!seen[0].head.contains(KEY));

    // A proxy scheme the client cannot speak is bad configuration: not retried.
    for scheme in ["socks5", "socks4"] {
        set_proxies(&["ALL_PROXY"], &format!("{scheme}://127.0.0.1:9"));
        let client = builder("https://vitnum.example.eu").build().unwrap();
        let start = Instant::now();
        let err = client.send(&event()).await.unwrap_err();
        assert_eq!(err.reason(), Some(Reason::Config), "{scheme}: {err:?}");
        assert!(
            start.elapsed() < Duration::from_millis(250),
            "{scheme} was retried"
        );
    }
    clear_proxies();
}
