use std::{
    env, io,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use axum::Router;
use hyper::server::conn::http1;
use hyper_util::{rt::TokioIo, service::TowerToHyperService};
use rustls::{
    RootCertStore, ServerConfig,
    pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
    server::{NoServerSessionStorage, ParsedCertificate, WebPkiClientVerifier},
};
use tokio::{net::TcpListener, task::JoinSet, time::timeout};
use tokio_rustls::TlsAcceptor;

const CONNECTION_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CONNECTIONS: usize = 64;

pub struct Config {
    address: SocketAddr,
    label: &'static str,
    certificate: PathBuf,
    key: PathBuf,
    client_ca: PathBuf,
}

impl Config {
    pub fn address(name: &str) -> io::Result<Option<SocketAddr>> {
        match env::var(name) {
            Err(env::VarError::NotPresent) => Ok(None),
            Ok(value) => value
                .parse()
                .map(Some)
                .map_err(|_| invalid(format!("{name} must be a socket address"))),
            Err(_) => Err(invalid(format!("{name} must be a socket address"))),
        }
    }

    pub fn load(address: SocketAddr, label: &'static str, prefix: &str) -> io::Result<Self> {
        Ok(Self {
            address,
            label,
            certificate: path_from_env(&format!("{prefix}_TLS_CERT_FILE"), label)?,
            key: path_from_env(&format!("{prefix}_TLS_KEY_FILE"), label)?,
            client_ca: path_from_env(&format!("{prefix}_CLIENT_CA_FILE"), label)?,
        })
    }

    fn tls_acceptor(&self) -> io::Result<TlsAcceptor> {
        let mut roots = RootCertStore::empty();
        for cert in read_certs(&self.client_ca, &self.message("invalid", "client CA PEM"))? {
            roots
                .add(cert)
                .map_err(|_| invalid(self.message("invalid", "client CA certificate")))?;
        }
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let verifier =
            WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider.clone())
                .build()
                .map_err(|_| invalid(self.message("invalid", "client CA configuration")))?;
        let certs = read_certs(
            &self.certificate,
            &self.message("invalid", "server certificate PEM"),
        )?;
        for cert in &certs {
            ParsedCertificate::try_from(cert)
                .map_err(|_| invalid(self.message("invalid", "server certificate")))?;
        }
        let key = PrivateKeyDer::from_pem_file(&self.key)
            .map_err(|_| invalid(self.message("invalid", "server key PEM")))?;
        let mut config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|_| invalid(self.message("invalid", "TLS configuration")))?
            .with_client_cert_verifier(verifier)
            .with_single_cert(certs, key)
            .map_err(|_| invalid(self.message("invalid", "server certificate or key")))?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        config.session_storage = Arc::new(NoServerSessionStorage {});
        config.send_tls13_tickets = 0;
        Ok(TlsAcceptor::from(Arc::new(config)))
    }

    fn message(&self, prefix: &str, detail: &str) -> String {
        format!("{prefix} HTTPS {} {detail}", self.label)
    }
}

fn path_from_env(name: &str, label: &str) -> io::Result<PathBuf> {
    env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| invalid(format!("{name} is required for HTTPS {label}")))
}

fn read_certs(path: &Path, error: &str) -> io::Result<Vec<CertificateDer<'static>>> {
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
    router: Router,
}

impl Server {
    pub async fn bind(config: Config, router: Router) -> io::Result<Self> {
        let tls = config.tls_acceptor()?;
        let listener = TcpListener::bind(config.address).await.map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("could not bind HTTPS {} listener ({error})", config.label),
            )
        })?;
        Ok(Self {
            listener,
            tls,
            router,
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
                    let service = TowerToHyperService::new(self.router.clone());
                    connections.spawn(async move {
                        let _ = timeout(CONNECTION_TIMEOUT, async {
                            let Ok(stream) = tls.accept(socket).await else { return };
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
