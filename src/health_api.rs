use std::{
    env, io,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use axum::{
    Json,
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Utc};
use hyper::{Request, body::Incoming, server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use rustls::{
    RootCertStore, ServerConfig,
    pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
    server::{NoServerSessionStorage, ParsedCertificate, WebPkiClientVerifier},
};
use serde::Serialize;
use tokio::{net::TcpListener, sync::watch, task::JoinSet, time::timeout};
use tokio_rustls::TlsAcceptor;

use crate::monitor::{Local, Snapshot};

const CONNECTION_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CONNECTIONS: usize = 64;

pub struct Config {
    address: SocketAddr,
    pod_uid: String,
    certificate: PathBuf,
    key: PathBuf,
    client_ca: PathBuf,
}

impl Config {
    pub fn load() -> io::Result<Option<Self>> {
        let address = match env::var("CHECKER_HEALTH_LISTEN") {
            Err(env::VarError::NotPresent) => return Ok(None),
            Ok(value) => value
                .parse()
                .map_err(|_| invalid("CHECKER_HEALTH_LISTEN must be a socket address"))?,
            Err(_) => return Err(invalid("CHECKER_HEALTH_LISTEN must be a socket address")),
        };
        let pod_uid = env::var("CHECKER_POD_UID")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| invalid("CHECKER_POD_UID is required for HTTPS health"))?;
        Ok(Some(Self {
            address,
            pod_uid,
            certificate: path_from_env("CHECKER_HEALTH_TLS_CERT_FILE")?,
            key: path_from_env("CHECKER_HEALTH_TLS_KEY_FILE")?,
            client_ca: path_from_env("CHECKER_HEALTH_CLIENT_CA_FILE")?,
        }))
    }

    fn tls_acceptor(&self) -> io::Result<TlsAcceptor> {
        let mut roots = RootCertStore::empty();
        for cert in read_certs(&self.client_ca, "invalid HTTPS health client CA PEM")? {
            roots
                .add(cert)
                .map_err(|_| invalid("invalid HTTPS health client CA certificate"))?;
        }
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let verifier =
            WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider.clone())
                .build()
                .map_err(|_| invalid("invalid HTTPS health client CA configuration"))?;
        let certs = read_certs(
            &self.certificate,
            "invalid HTTPS health server certificate PEM",
        )?;
        for cert in &certs {
            ParsedCertificate::try_from(cert)
                .map_err(|_| invalid("invalid HTTPS health server certificate"))?;
        }
        let key = PrivateKeyDer::from_pem_file(&self.key)
            .map_err(|_| invalid("invalid HTTPS health server key PEM"))?;
        let mut config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|_| invalid("invalid HTTPS health TLS configuration"))?
            .with_client_cert_verifier(verifier)
            .with_single_cert(certs, key)
            .map_err(|_| invalid("invalid HTTPS health server certificate or key"))?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        config.session_storage = Arc::new(NoServerSessionStorage {});
        config.send_tls13_tickets = 0;
        Ok(TlsAcceptor::from(Arc::new(config)))
    }
}

fn path_from_env(name: &str) -> io::Result<PathBuf> {
    env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| invalid(format!("{name} is required for HTTPS health")))
}

fn read_certs(path: &Path, error: &'static str) -> io::Result<Vec<CertificateDer<'static>>> {
    let certs = CertificateDer::pem_file_iter(path)
        .and_then(Iterator::collect::<Result<Vec<_>, _>>)
        .map_err(|_| invalid(error))?;
    if certs.is_empty() {
        return Err(invalid(error));
    }
    Ok(certs)
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

pub struct Server {
    listener: TcpListener,
    tls: TlsAcceptor,
    pod_uid: Arc<str>,
    rx: watch::Receiver<Snapshot>,
}

impl Server {
    pub async fn bind(config: Config, rx: watch::Receiver<Snapshot>) -> io::Result<Self> {
        let tls = config.tls_acceptor()?;
        let listener = TcpListener::bind(config.address).await.map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("could not bind HTTPS health listener ({error})"),
            )
        })?;
        Ok(Self {
            listener,
            tls,
            pod_uid: config.pod_uid.into(),
            rx,
        })
    }

    pub async fn serve(self) -> io::Result<()> {
        let mut connections = JoinSet::new();
        loop {
            tokio::select! {
                result = self.listener.accept(), if connections.len() < MAX_CONNECTIONS => {
                    let (socket, _) = match result {
                        Ok(connection) => connection,
                        Err(error) if matches!(error.kind(), io::ErrorKind::ConnectionAborted | io::ErrorKind::Interrupted) => continue,
                        Err(error) => return Err(error),
                    };
                    let tls = self.tls.clone();
                    let rx = self.rx.clone();
                    let pod_uid = self.pod_uid.clone();
                    connections.spawn(async move {
                        let _ = timeout(CONNECTION_TIMEOUT, async {
                            let Ok(stream) = tls.accept(socket).await else { return };
                            let service = service_fn(move |request| {
                                let response = handle(request, &rx, &pod_uid);
                                std::future::ready(Ok::<_, std::convert::Infallible>(response))
                            });
                            let _ = http1::Builder::new()
                                .keep_alive(false)
                                .header_read_timeout(None)
                                .serve_connection(TokioIo::new(stream), service)
                                .await;
                        }).await;
                    });
                }
                Some(_) = connections.join_next() => {},
            }
        }
    }
}

#[derive(Serialize)]
struct HealthStatus<'a> {
    server_id: &'a str,
    pod_uid: &'a str,
    local: HealthLocal<'a>,
    world: Option<HealthWorld<'a>>,
}

#[derive(Serialize)]
struct HealthLocal<'a> {
    #[serde(flatten)]
    local: &'a Local,
    probe_started_at: Option<DateTime<Utc>>,
    sample_age_ms: Option<u128>,
}

#[derive(Serialize)]
struct HealthWorld<'a> {
    name: Option<&'a str>,
}

fn handle(request: Request<Incoming>, rx: &watch::Receiver<Snapshot>, pod_uid: &str) -> Response {
    if request.uri().path() != "/status" {
        return StatusCode::NOT_FOUND.into_response();
    }
    if request.method() != Method::GET {
        return (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET")]).into_response();
    }

    let snapshot = rx.borrow();
    let status = HealthStatus {
        server_id: &snapshot.status.server_id,
        pod_uid,
        local: HealthLocal {
            local: &snapshot.status.local,
            probe_started_at: snapshot.probe_start.map(|start| start.utc),
            sample_age_ms: snapshot
                .probe_start
                .map(|start| start.monotonic.elapsed().as_millis()),
        },
        world: snapshot.status.world.as_ref().map(|world| HealthWorld {
            name: world.name.as_deref(),
        }),
    };
    ([(header::CACHE_CONTROL, "no-store")], Json(status)).into_response()
}
