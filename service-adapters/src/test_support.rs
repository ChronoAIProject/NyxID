//! Local TLS fixture. Never contacts IFTTT; DNS for maker.ifttt.com is pinned
//! to this listener and only its ephemeral certificate is trusted.

use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio_rustls::{TlsAcceptor, rustls};

pub struct Fixture {
    pub client: crate::ifttt::Client,
    pub requests: mpsc::UnboundedReceiver<Vec<u8>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub async fn fixture(response: &str) -> Fixture {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let cert = rcgen::generate_simple_self_signed(vec!["maker.ifttt.com".into()]).unwrap();
    let provider = rustls::crypto::CryptoProvider::get_default().unwrap();
    let config = rustls::ServerConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.cert.der().clone()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()).into(),
        )
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = crate::ifttt::Client::new(
        reqwest::Client::builder()
            .no_proxy()
            .resolve("maker.ifttt.com", listener.local_addr().unwrap())
            .add_root_certificate(reqwest::Certificate::from_der(cert.cert.der()).unwrap()),
    )
    .unwrap();
    let (tx, requests) = mpsc::unbounded_channel();
    let response = response.as_bytes().to_vec();
    let task = tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let mut stream = acceptor.accept(socket).await.unwrap();
            let mut request = Vec::new();
            loop {
                let mut buffer = [0; 4096];
                let count = stream.read(&mut buffer).await.unwrap();
                if count == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..count]);
                if let Some(end) = request.windows(4).position(|b| b == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&request[..end]);
                    let length = headers
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    if request.len() >= end + 4 + length {
                        break;
                    }
                }
            }
            tx.send(request).unwrap();
            if !response.is_empty() {
                stream.write_all(&response).await.unwrap();
            }
            let _ = stream.shutdown().await;
        }
    });
    Fixture {
        client,
        requests,
        task,
    }
}

/// A bounded sequence of responses for multi-request protocols such as MCP/OAuth.
pub struct ScriptedFixture {
    pub address: std::net::SocketAddr,
    pub certificate: reqwest::Certificate,
    pub builder: Option<reqwest::ClientBuilder>,
    pub requests: mpsc::UnboundedReceiver<Vec<u8>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for ScriptedFixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub async fn scripted_fixture(host: &str, responses: Vec<String>) -> ScriptedFixture {
    scripted_fixture_inner(host, responses, None).await
}

pub async fn scripted_fixture_paused(
    host: &str,
    responses: Vec<String>,
) -> (
    ScriptedFixture,
    Arc<tokio::sync::Notify>,
    Arc<tokio::sync::Notify>,
) {
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let fixture =
        scripted_fixture_inner(host, responses, Some((entered.clone(), release.clone()))).await;
    (fixture, entered, release)
}

async fn scripted_fixture_inner(
    host: &str,
    responses: Vec<String>,
    mut pause: Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
) -> ScriptedFixture {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let cert = rcgen::generate_simple_self_signed(vec![host.into()]).unwrap();
    let provider = rustls::crypto::CryptoProvider::get_default().unwrap();
    let config = rustls::ServerConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.cert.der().clone()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()).into(),
        )
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let certificate = reqwest::Certificate::from_der(cert.cert.der()).unwrap();
    let builder = reqwest::Client::builder()
        .no_proxy()
        .resolve(host, address)
        .add_root_certificate(certificate.clone());
    let (tx, requests) = mpsc::unbounded_channel();
    let task = tokio::spawn(async move {
        let mut responses = std::collections::VecDeque::from(responses);
        while let Ok((socket, _)) = listener.accept().await {
            let Ok(mut stream) = acceptor.accept(socket).await else {
                continue;
            };
            let mut request = Vec::new();
            loop {
                let mut buffer = [0; 4096];
                let count = stream.read(&mut buffer).await.unwrap();
                if count == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..count]);
                if let Some(end) = request.windows(4).position(|b| b == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&request[..end]);
                    let length = headers
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    if request.len() >= end + 4 + length {
                        break;
                    }
                }
            }
            if tx.send(request).is_err() {
                break;
            }
            if let Some((entered, release)) = pause.take() {
                entered.notify_one();
                release.notified().await;
            }
            if let Some(response) = responses.pop_front() {
                let _ = stream.write_all(response.as_bytes()).await;
            }
            let _ = stream.shutdown().await;
        }
    });
    ScriptedFixture {
        address,
        certificate,
        builder: Some(builder),
        requests,
        task,
    }
}
