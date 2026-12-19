use std::{
    fs, io,
    net::SocketAddr,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use rcgen::{
    BasicConstraints, Certificate, CertificateParams, ExtendedKeyUsagePurpose, IsCa, Issuer,
    KeyPair,
};
use rustls::{
    ClientConfig, RootCertStore,
    pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer, ServerName},
};
use serde_json::Value;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpStream, UnixStream},
    time::{sleep, timeout},
};
use tokio_rustls::TlsConnector;

struct Checker {
    child: Child,
    dir: PathBuf,
}

impl Checker {
    fn spawn(settings: &[(&str, &str)], write_files: impl FnOnce(&Path)) -> Self {
        let dir = std::env::temp_dir().join(format!("checker-health-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        write_files(&dir);
        let child = Command::new(env!("CARGO_BIN_EXE_astro-checker"))
            .current_dir(&dir)
            .env_clear()
            .env("CHECKER_SERVER_ID", "test-server")
            .env("CHECKER_CONFIG_DIR", &dir)
            .env("CHECKER_SOCKET", dir.join("checker.sock"))
            .env("CHECKER_STATE_DIR", &dir)
            .envs(settings.iter().copied())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        Self { child, dir }
    }

    fn assert_startup_failed(&mut self, message: &str) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(!status.success());
                let mut error = String::new();
                std::io::Read::read_to_string(self.child.stderr.as_mut().unwrap(), &mut error)
                    .unwrap();
                assert!(error.contains(message), "{error}");
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        panic!("checker stayed running despite invalid HTTPS configuration");
    }
}

impl Drop for Checker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn enabled_listener_refuses_incomplete_configuration() {
    Checker::spawn(&[("CHECKER_HEALTH_LISTEN", "127.0.0.1:0")], |_| {})
        .assert_startup_failed("CHECKER_POD_UID");
}

struct Certificates {
    server_ca: Certificate,
    server: Certificate,
    server_key: KeyPair,
    router_ca: Certificate,
    router: Certificate,
    router_key: KeyPair,
    other_client: Certificate,
    other_client_key: KeyPair,
}

impl Certificates {
    fn new() -> Self {
        let (server_ca, server_issuer) = certificate_authority();
        let (router_ca, router_issuer) = certificate_authority();
        let (server, server_key) = certificate(&server_issuer, ExtendedKeyUsagePurpose::ServerAuth);
        let (router, router_key) = certificate(&router_issuer, ExtendedKeyUsagePurpose::ClientAuth);
        let (other_client, other_client_key) =
            certificate(&server_issuer, ExtendedKeyUsagePurpose::ClientAuth);
        Self {
            server_ca,
            server,
            server_key,
            router_ca,
            router,
            router_key,
            other_client,
            other_client_key,
        }
    }

    fn write(&self, dir: &Path, server_key: &KeyPair) {
        fs::write(dir.join("server.pem"), self.server.pem()).unwrap();
        fs::write(dir.join("server-key.pem"), server_key.serialize_pem()).unwrap();
        fs::write(dir.join("router-ca.pem"), self.router_ca.pem()).unwrap();
    }

    fn connector(&self, identity: Option<(&Certificate, &KeyPair)>) -> TlsConnector {
        let mut roots = RootCertStore::empty();
        roots.add(self.server_ca.der().clone()).unwrap();
        let builder = ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots);
        let config = match identity {
            Some((cert, key)) => builder
                .with_client_auth_cert(
                    vec![cert.der().clone()],
                    PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der())),
                )
                .unwrap(),
            None => builder.with_no_client_auth(),
        };
        TlsConnector::from(Arc::new(config))
    }
}

fn certificate_authority() -> (Certificate, Issuer<'static, KeyPair>) {
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let key = KeyPair::generate().unwrap();
    (params.self_signed(&key).unwrap(), Issuer::new(params, key))
}

fn certificate(
    issuer: &Issuer<'_, KeyPair>,
    usage: ExtendedKeyUsagePurpose,
) -> (Certificate, KeyPair) {
    let key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::new(vec!["localhost".into()]).unwrap();
    params.extended_key_usages.push(usage);
    (params.signed_by(&key, issuer).unwrap(), key)
}

fn https_settings(address: &str) -> [(&str, &str); 6] {
    [
        ("CHECKER_HEALTH_LISTEN", address),
        ("CHECKER_POD_UID", "pod-instance"),
        ("CHECKER_HEALTH_TLS_CERT_FILE", "server.pem"),
        ("CHECKER_HEALTH_TLS_KEY_FILE", "server-key.pem"),
        ("CHECKER_HEALTH_CLIENT_CA_FILE", "router-ca.pem"),
        ("CHECKER_POLL_SECS", "300"),
    ]
}

#[test]
fn enabled_listener_refuses_a_mismatched_key_and_an_unavailable_address() {
    let certs = Certificates::new();
    Checker::spawn(&https_settings("127.0.0.1:0"), |dir| {
        certs.write(dir, &certs.router_key)
    })
    .assert_startup_failed("server certificate or key");

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    Checker::spawn(&https_settings(&address), |dir| {
        certs.write(dir, &certs.server_key)
    })
    .assert_startup_failed("could not bind HTTPS health listener");
}

async fn request(
    stream: &mut (impl AsyncWriteExt + AsyncReadExt + Unpin),
    method: &str,
    path: &str,
) -> io::Result<String> {
    stream
        .write_all(
            format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await?;
    let mut response = String::new();
    stream.read_to_string(&mut response).await?;
    Ok(response)
}

async fn https(
    connector: &TlsConnector,
    address: SocketAddr,
    method: &str,
    path: &str,
) -> io::Result<String> {
    timeout(Duration::from_secs(3), async {
        let socket = TcpStream::connect(address).await?;
        let mut stream = connector
            .connect(ServerName::try_from("localhost").unwrap(), socket)
            .await?;
        request(&mut stream, method, path).await
    })
    .await?
}

fn status_body(response: &str) -> Value {
    let (headers, body) = response.split_once("\r\n\r\n").unwrap();
    assert!(headers.starts_with("HTTP/1.1 200"), "{response}");
    serde_json::from_str(body).unwrap()
}

#[tokio::test]
async fn https_serves_only_status_to_the_router_ca_and_preserves_unix_status() {
    let certs = Certificates::new();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let checker = Checker::spawn(&https_settings(&address.to_string()), |dir| {
        certs.write(dir, &certs.server_key)
    });

    let router = certs.connector(Some((&certs.router, &certs.router_key)));
    let first = timeout(Duration::from_secs(3), async {
        loop {
            match https(&router, address, "GET", "/status").await {
                Ok(response) if !status_body(&response)["local"]["checked_at"].is_null() => {
                    break response;
                }
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {}
                Err(error) => panic!("router request failed ({error})"),
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(first.contains("\r\ncache-control: no-store\r\n"));
    let first = status_body(&first);
    assert_eq!(first["server_id"], "test-server");
    assert_eq!(first["pod_uid"], "pod-instance");
    assert_eq!(first["local"]["state"], "starting");
    assert_eq!(first["local"]["udp_bound"], false);
    assert_eq!(first["local"]["rcon_responded"], false);
    assert_eq!(first["local"]["reason"], "settings_missing");
    assert!(first["world"].is_null());
    let started_at =
        chrono::DateTime::parse_from_rfc3339(first["local"]["probe_started_at"].as_str().unwrap())
            .unwrap();
    let checked_at =
        chrono::DateTime::parse_from_rfc3339(first["local"]["checked_at"].as_str().unwrap())
            .unwrap();
    assert_eq!(started_at.offset().local_minus_utc(), 0);
    assert!(started_at <= checked_at);

    sleep(Duration::from_millis(50)).await;
    let second = status_body(&https(&router, address, "GET", "/status").await.unwrap());
    assert_eq!(second["local"]["checked_at"], first["local"]["checked_at"]);
    assert!(
        second["local"]["sample_age_ms"].as_u64().unwrap()
            > first["local"]["sample_age_ms"].as_u64().unwrap()
    );

    for (method, path, code) in [
        ("HEAD", "/status", "405"),
        ("POST", "/actions", "404"),
        ("GET", "/readyz", "404"),
    ] {
        let response = https(&router, address, method, path).await.unwrap();
        assert!(
            response.starts_with(&format!("HTTP/1.1 {code}")),
            "{response}"
        );
    }
    for identity in [None, Some((&certs.other_client, &certs.other_client_key))] {
        let untrusted = certs.connector(identity);
        assert!(https(&untrusted, address, "GET", "/status").await.is_err());
    }

    let mut socket = UnixStream::connect(checker.dir.join("checker.sock"))
        .await
        .unwrap();
    let unix = status_body(&request(&mut socket, "GET", "/status").await.unwrap());
    assert_eq!(unix["server_id"], "test-server");
    assert!(unix.get("pod_uid").is_none());
    assert!(unix["local"].get("probe_started_at").is_none());
    assert!(unix["local"].get("sample_age_ms").is_none());
}
