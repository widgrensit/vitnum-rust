mod common;

use common::{Server, builder, event, ok, pki};
use vitnum::Error;

fn tls_failure(result: Result<vitnum::Receipt, Error>) -> String {
    match result {
        Err(Error::Unavailable { reason }) if reason.starts_with("tls: ") => reason,
        other => panic!("not a TLS failure: {other:?}"),
    }
}

#[tokio::test]
async fn trusted_private_ca() {
    let pki = pki(&["127.0.0.1", "localhost"]);
    let server = Server::start_tls(vec![ok()], pki.acceptor).await;
    let client = builder(&server.url())
        .add_root_pem(&pki.ca_pem)
        .build()
        .unwrap();
    assert!(client.send(&event()).await.is_ok());
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test]
async fn private_ca_refused_by_system_store() {
    let pki = pki(&["127.0.0.1"]);
    let server = Server::start_tls(vec![ok()], pki.acceptor).await;
    let client = builder(&server.url()).build().unwrap();
    let reason = tls_failure(client.send(&event()).await);
    assert!(reason.to_lowercase().contains("certificate"), "{reason}");
    assert_eq!(server.connections(), 1, "TLS failures are not retried");
    assert!(server.requests().is_empty());
}

#[tokio::test]
async fn other_ca_refused() {
    let ours = pki(&["127.0.0.1"]);
    let theirs = pki(&["127.0.0.1"]);
    let server = Server::start_tls(vec![ok()], theirs.acceptor).await;
    let client = builder(&server.url())
        .add_root_pem(&ours.ca_pem)
        .build()
        .unwrap();
    tls_failure(client.send(&event()).await);
    assert_eq!(server.connections(), 1);
}

#[tokio::test]
async fn hostname_mismatch_refused() {
    let pki = pki(&["vitnum.example.eu"]);
    let server = Server::start_tls(vec![ok()], pki.acceptor).await;
    let client = builder(&server.url())
        .add_root_pem(&pki.ca_pem)
        .build()
        .unwrap();
    tls_failure(client.send(&event()).await);
    assert_eq!(server.connections(), 1);
    assert!(server.requests().is_empty());
}

#[test]
fn bad_root_pem() {
    let garbage = "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n";
    for pem in ["", "not a pem", garbage] {
        let err = builder("https://h").add_root_pem(pem).build().unwrap_err();
        assert_eq!(err.what(), "root_pem", "{pem:?}");
    }
    let good = pki(&["h"]).ca_pem;
    let err = builder("https://h")
        .add_root_pem(&good)
        .add_root_pem("nothing")
        .build()
        .unwrap_err();
    assert_eq!(err.what(), "root_pem");
}
