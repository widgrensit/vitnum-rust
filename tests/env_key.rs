mod common;

use common::{Server, event, ok};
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
}
