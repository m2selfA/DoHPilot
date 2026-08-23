//! Local RFC 8484 forwarding service and upstream reachability checks.
use crate::config::{AppConfig, ReachabilityResult};
use axum::{
    Router,
    extract::{Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::Response,
    routing::get,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::Client;
use serde::Deserialize;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::watch;
#[derive(Clone)]
pub struct ServiceState {
    pub config: Arc<RwLock<AppConfig>>,
    pub client: Client,
}
#[derive(Deserialize)]
struct DnsQuery {
    dns: String,
}
#[derive(Default)]
pub struct DohService {
    stop_tx: Option<watch::Sender<bool>>,
}
impl DohService {
    pub fn new() -> Self {
        Self::default()
    }
    pub async fn start_tls(
        &mut self,
        config: Arc<RwLock<AppConfig>>,
        cert_path: std::path::PathBuf,
        key_path: std::path::PathBuf,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        if self.stop_tx.is_some() {
            return Ok(());
        }
        ensure_certificate(&cert_path, &key_path)?;
        let (tx, mut rx) = watch::channel(false);
        let (addr, client) = {
            let cfg = config.read().map_err(|_| "config lock poisoned")?;
            (
                format!("{}:{}", cfg.local_bind_address, cfg.port),
                Client::builder().timeout(Duration::from_secs(10)).build()?,
            )
        };
        let app = Router::new()
            .route("/dns-query", get(handle_get).post(handle_post))
            .with_state(ServiceState { config, client });
        let tls = axum_server::tls_rustls::RustlsConfig::from_pem_file(cert_path, key_path).await?;
        let addr: std::net::SocketAddr = addr.parse()?;
        tokio::spawn(async move {
            let server = axum_server::bind_rustls(addr, tls).serve(app.into_make_service());
            tokio::pin!(server);
            tokio::select! { _ = &mut server => {}, _ = rx.changed() => {} }
        });
        self.stop_tx = Some(tx);
        Ok(())
    }
    pub fn stop(&mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(true);
        }
    }
    pub fn running(&self) -> bool {
        self.stop_tx.is_some()
    }
}

fn ensure_certificate(
    cert_path: &std::path::Path,
    key_path: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    if cert_path.exists() && key_path.exists() {
        return Ok(());
    }
    if let Some(parent) = cert_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let key = rcgen::KeyPair::generate()?;
    let params = rcgen::CertificateParams::new(vec!["127.0.0.1".into(), "localhost".into()])?;
    let cert = params.self_signed(&key)?;
    std::fs::write(cert_path, cert.pem())?;
    std::fs::write(key_path, key.serialize_pem())?;
    Ok(())
}
fn response(status: StatusCode, body: Vec<u8>) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/dns-message"),
    );
    let mut response = Response::new(body.into());
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    response
}
async fn handle_get(State(state): State<ServiceState>, Query(query): Query<DnsQuery>) -> Response {
    match URL_SAFE_NO_PAD.decode(query.dns.as_bytes()) {
        Ok(msg) => forward(state, msg).await,
        Err(_) => response(StatusCode::BAD_REQUEST, b"invalid dns parameter".to_vec()),
    }
}
async fn handle_post(State(state): State<ServiceState>, body: axum::body::Bytes) -> Response {
    forward(state, body.to_vec()).await
}
async fn forward(state: ServiceState, msg: Vec<u8>) -> Response {
    let endpoint = state
        .config
        .read()
        .ok()
        .and_then(|cfg| cfg.selected_upstream().map(|s| s.url.clone()))
        .or_else(|| {
            state
                .config
                .read()
                .ok()
                .and_then(|cfg| cfg.upstreams.first().map(|s| s.url.clone()))
        });
    let Some(endpoint) = endpoint else {
        return response(
            StatusCode::SERVICE_UNAVAILABLE,
            b"no upstream configured".to_vec(),
        );
    };
    match state
        .client
        .post(endpoint)
        .header(header::CONTENT_TYPE, "application/dns-message")
        .body(msg)
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => match r.bytes().await {
            Ok(b) => response(StatusCode::OK, b.to_vec()),
            Err(_) => response(StatusCode::BAD_GATEWAY, b"upstream body error".to_vec()),
        },
        Ok(r) => response(
            StatusCode::BAD_GATEWAY,
            format!("upstream status {}", r.status()).into_bytes(),
        ),
        Err(e) => response(StatusCode::BAD_GATEWAY, e.to_string().into_bytes()),
    }
}
pub async fn test_upstream(client: &Client, endpoint: &str, domain: &str) -> ReachabilityResult {
    let started = Instant::now();
    let query = build_query(domain);
    match client
        .post(endpoint)
        .header(header::CONTENT_TYPE, "application/dns-message")
        .body(query)
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => {
            ReachabilityResult::success(domain, started.elapsed().as_millis() as u64)
        }
        Ok(r) => ReachabilityResult::failure(domain, format!("HTTP {}", r.status())),
        Err(e) => ReachabilityResult::failure(domain, e.to_string()),
    }
}
fn build_query(domain: &str) -> Vec<u8> {
    let mut q = vec![
        0x12, 0x34, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ];
    for label in domain.trim_end_matches('.').split('.') {
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    q.extend_from_slice(&[0, 0, 1, 0, 1]);
    q
}
