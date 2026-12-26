#![allow(dead_code)]

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tokio_rustls::rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use vitnum::{Builder, Client, Error, Event, Receipt};

pub const KEY: &str = "vtn_test-key_0123456789";

#[derive(Clone)]
pub enum Reply {
    Http {
        status: u16,
        headers: Vec<(String, String)>,
        body: String,
        delay: Duration,
    },
    Drop,
    Truncated,
    /// These bytes as the whole answer, then close.
    Raw(Vec<u8>),
    /// A 201 head, then one body byte every 100 ms.
    Dribble,
}

pub fn reply(status: u16, body: &str) -> Reply {
    Reply::Http {
        status,
        headers: Vec::new(),
        body: body.to_owned(),
        delay: Duration::ZERO,
    }
}

pub fn ok() -> Reply {
    reply(201, RECEIPT)
}

pub const HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

pub const RECEIPT: &str = r#"{"event_id":"e1","sequence_num":7,"event_hash":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"}"#;

impl Reply {
    pub fn header(mut self, name: &str, value: &str) -> Self {
        if let Reply::Http { headers, .. } = &mut self {
            headers.push((name.to_owned(), value.to_owned()));
        }
        self
    }

    pub fn delay(mut self, d: Duration) -> Self {
        if let Reply::Http { delay, .. } = &mut self {
            *delay = d;
        }
        self
    }
}

#[derive(Clone, Debug)]
pub struct Request {
    pub head: String,
    pub body: Vec<u8>,
}

impl Request {
    pub fn line(&self) -> &str {
        self.head.lines().next().unwrap_or("")
    }

    pub fn header(&self, name: &str) -> Option<String> {
        self.head.lines().skip(1).find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case(name).then(|| v.trim().to_owned())
        })
    }
}

/// Answers a posted JSON body.
pub type Answer = Arc<dyn Fn(&Value) -> Reply + Send + Sync>;

enum Replies {
    List(Vec<Reply>),
    By(Answer),
}

impl Replies {
    fn pick(&self, n: usize, body: &[u8]) -> Reply {
        match self {
            Replies::List(list) => list[n.min(list.len() - 1)].clone(),
            Replies::By(answer) => answer(&serde_json::from_slice(body).unwrap_or(Value::Null)),
        }
    }
}

/// A one-request-per-connection HTTP/1.1 server answering the n-th request
/// with the n-th reply, repeating the last one, or by a function of the body.
pub struct Server {
    pub addr: SocketAddr,
    scheme: &'static str,
    requests: Arc<Mutex<Vec<Request>>>,
    connections: Arc<AtomicUsize>,
    replies: Arc<Mutex<Replies>>,
}

impl Server {
    pub async fn start(replies: Vec<Reply>) -> Server {
        Self::run(Replies::List(replies), None).await
    }

    pub async fn start_tls(replies: Vec<Reply>, tls: TlsAcceptor) -> Server {
        Self::run(Replies::List(replies), Some(tls)).await
    }

    pub async fn answering(answer: impl Fn(&Value) -> Reply + Send + Sync + 'static) -> Server {
        Self::run(Replies::By(Arc::new(answer)), None).await
    }

    /// Answer from now on by this function.
    pub fn answer(&self, answer: impl Fn(&Value) -> Reply + Send + Sync + 'static) {
        *self.replies.lock().unwrap() = Replies::By(Arc::new(answer));
    }

    async fn run(replies: Replies, tls: Option<TlsAcceptor>) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = Server {
            addr: listener.local_addr().unwrap(),
            scheme: if tls.is_some() { "https" } else { "http" },
            requests: Arc::default(),
            connections: Arc::default(),
            replies: Arc::new(Mutex::new(replies)),
        };
        let requests = server.requests.clone();
        let connections = server.connections.clone();
        let replies = server.replies.clone();
        tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = listener.accept().await else {
                    return;
                };
                connections.fetch_add(1, Ordering::SeqCst);
                let requests = requests.clone();
                let replies = replies.clone();
                let tls = tls.clone();
                tokio::spawn(async move {
                    match tls {
                        Some(acceptor) => {
                            if let Ok(stream) = acceptor.accept(tcp).await {
                                handle(stream, &requests, &replies).await;
                            }
                        }
                        None => handle(tcp, &requests, &replies).await,
                    }
                });
            }
        });
        server
    }

    pub fn url(&self) -> String {
        format!("{}://{}", self.scheme, self.addr)
    }

    pub fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }

    pub fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    /// The posted bodies, in the order they came.
    pub fn bodies(&self) -> Vec<Value> {
        self.requests()
            .iter()
            .map(|r| serde_json::from_slice(&r.body).unwrap_or(Value::Null))
            .collect()
    }
}

/// A 201 receipt for the posted event, with this heartbeat interval.
pub fn receipt(body: &Value, interval: Option<u32>) -> Reply {
    let receipt = json!({
        "event_id": body["event_id"],
        "sequence_num": 1,
        "event_hash": HASH,
        "heartbeat_interval": interval,
    });
    reply(201, &receipt.to_string())
}

async fn handle<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    requests: &Mutex<Vec<Request>>,
    replies: &Mutex<Replies>,
) {
    let Some(request) = read(&mut stream).await else {
        return;
    };
    let reply = {
        let mut all = requests.lock().unwrap();
        let reply = replies.lock().unwrap().pick(all.len(), &request.body);
        all.push(request);
        reply
    };
    match &reply {
        Reply::Drop => {}
        Reply::Truncated => {
            let head = "HTTP/1.1 201 X\r\ncontent-length: 100\r\nconnection: close\r\n\r\n{";
            let _ = stream.write_all(head.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
        Reply::Raw(bytes) => {
            let _ = stream.write_all(bytes).await;
            let _ = stream.shutdown().await;
        }
        Reply::Dribble => {
            let head = "HTTP/1.1 201 X\r\ncontent-length: 1000\r\nconnection: close\r\n\r\n";
            let _ = stream.write_all(head.as_bytes()).await;
            for _ in 0..1000 {
                if stream.write_all(b" ").await.is_err() || stream.flush().await.is_err() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        Reply::Http {
            status,
            headers,
            body,
            delay,
        } => {
            tokio::time::sleep(*delay).await;
            let mut out = format!(
                "HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n",
                body.len()
            );
            for (k, v) in headers {
                out.push_str(&format!("{k}: {v}\r\n"));
            }
            out.push_str("\r\n");
            out.push_str(body);
            let _ = stream.write_all(out.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    }
}

async fn read<S: AsyncRead + Unpin>(stream: &mut S) -> Option<Request> {
    let mut buf = Vec::new();
    let mut chunk = [0; 4096];
    let end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8(buf[..end].to_vec()).ok()?;
    let mut body = buf[end + 4..].to_vec();
    let length: usize = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse().ok())?
        })
        .unwrap_or(0);
    while body.len() < length {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    Some(Request { head, body })
}

pub fn builder(url: &str) -> Builder {
    Client::builder(url).key(KEY)
}

pub fn event() -> Event {
    Event::new(
        "e1",
        "claims-triage",
        "model.call",
        "2026-12-19T14:11:49.123456Z",
    )
}

/// A test CA and a server certificate it signed for `names`.
pub struct Pki {
    pub ca_pem: String,
    pub acceptor: TlsAcceptor,
}

pub fn pki(names: &[&str]) -> Pki {
    let ca_key = KeyPair::generate().unwrap();
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "vitnum test ca");
    let ca = ca_params.self_signed(&ca_key).unwrap();
    let issuer = Issuer::new(ca_params, ca_key);

    let leaf_key = KeyPair::generate().unwrap();
    let names: Vec<String> = names.iter().map(|s| (*s).to_owned()).collect();
    let leaf = CertificateParams::new(names)
        .unwrap()
        .signed_by(&leaf_key, &issuer)
        .unwrap();

    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der()));
    let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![leaf.der().clone()], key)
        .unwrap();
    Pki {
        ca_pem: ca.pem(),
        acceptor: TlsAcceptor::from(Arc::new(config)),
    }
}

/// The error as displayed, or `ok`.
pub fn shown(result: &Result<Receipt, Error>) -> String {
    match result {
        Ok(_) => "ok".to_owned(),
        Err(e) => e.to_string(),
    }
}

/// The error and all its sources, as displayed.
pub fn chain(err: &Error) -> String {
    let mut out = err.to_string();
    let mut next = std::error::Error::source(err);
    while let Some(e) = next {
        out.push_str(" / ");
        out.push_str(&e.to_string());
        next = e.source();
    }
    out
}
