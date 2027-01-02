use std::{
    fs, io,
    net::SocketAddr,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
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
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream, UdpSocket, UnixStream},
    task::JoinSet,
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

#[tokio::test]
async fn unix_status_reports_only_complete_events_from_the_bounded_log_tail() {
    let checker = Checker::spawn(&[("CHECKER_GAME_LOG", "events.log")], |dir| {
        let mut events = "x".repeat(65536);
        events.push_str("\n2026-12-25T12:00:00Z Game saved!\n");
        events.push_str("2026-12-25T12:00:01Z Game saved!");
        fs::write(dir.join("events.log"), events).unwrap();
    });
    let status = timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(mut socket) = UnixStream::connect(checker.dir.join("checker.sock")).await {
                let status = status_body(&request(&mut socket, "GET", "/status").await.unwrap());
                if !status["last_saved_at"].is_null() {
                    break status;
                }
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(status["last_saved_at"], "2026-12-25T12:00:00Z");
    assert_eq!(status["local"]["reason"], "settings_missing");
}

struct Certificates {
    server_ca: Certificate,
    server: Certificate,
    server_key: KeyPair,
    router_ca: Certificate,
    router: Certificate,
    router_key: KeyPair,
    management_ca: Certificate,
    other_client: Certificate,
    other_client_key: KeyPair,
}

impl Certificates {
    fn new() -> Self {
        let (server_ca, server_issuer) = certificate_authority();
        let (router_ca, router_issuer) = certificate_authority();
        let (management_ca, management_issuer) = certificate_authority();
        let (server, server_key) = certificate(&server_issuer, ExtendedKeyUsagePurpose::ServerAuth);
        let (router, router_key) = certificate(&router_issuer, ExtendedKeyUsagePurpose::ClientAuth);
        let (other_client, other_client_key) =
            certificate(&management_issuer, ExtendedKeyUsagePurpose::ClientAuth);
        Self {
            server_ca,
            server,
            server_key,
            router_ca,
            router,
            router_key,
            management_ca,
            other_client,
            other_client_key,
        }
    }

    fn write(&self, dir: &Path, server_key: &KeyPair) {
        fs::write(dir.join("server.pem"), self.server.pem()).unwrap();
        fs::write(dir.join("server-key.pem"), server_key.serialize_pem()).unwrap();
        fs::write(dir.join("router-ca.pem"), self.router_ca.pem()).unwrap();
        fs::write(dir.join("management-ca.pem"), self.management_ca.pem()).unwrap();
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
    assert!(first.get("fps_history").is_none());
    assert!(first.get("last_saved_at").is_none());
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
    assert_eq!(unix["fps_history"]["sample_count"], 0);
    assert_eq!(unix["fps_history"]["recent"], serde_json::json!([]));
    assert!(unix["last_saved_at"].is_null());
    assert!(unix.get("pod_uid").is_none());
    assert_eq!(
        unix["local"]["probe_started_at"],
        first["local"]["probe_started_at"]
    );
    assert_eq!(unix["local"]["checked_at"], first["local"]["checked_at"]);
    let age = unix["local"]["sample_age_ms"].as_u64().unwrap();
    assert!(age >= second["local"]["sample_age_ms"].as_u64().unwrap());

    sleep(Duration::from_millis(20)).await;
    let mut socket = UnixStream::connect(checker.dir.join("checker.sock"))
        .await
        .unwrap();
    let next = status_body(&request(&mut socket, "GET", "/status").await.unwrap());
    assert_eq!(
        next["local"]["probe_started_at"],
        unix["local"]["probe_started_at"]
    );
    assert_eq!(next["local"]["checked_at"], unix["local"]["checked_at"]);
    assert!(next["local"]["sample_age_ms"].as_u64().unwrap() > age);

    let mut events = UnixStream::connect(checker.dir.join("checker.sock"))
        .await
        .unwrap();
    events
        .write_all(b"GET /events HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .unwrap();
    let mut lines = BufReader::new(events).lines();
    let snapshot = timeout(Duration::from_secs(2), async {
        loop {
            let line = lines.next_line().await.unwrap().unwrap();
            if let Some(data) = line.strip_prefix("data: ") {
                break serde_json::from_str::<Value>(data).unwrap();
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(snapshot["local"]["checked_at"], unix["local"]["checked_at"]);
    assert!(snapshot["local"].get("probe_started_at").is_none());
    assert!(snapshot["local"].get("sample_age_ms").is_none());
}

fn management_settings(address: &str) -> [(&str, &str); 4] {
    [
        ("CHECKER_MANAGEMENT_LISTEN", address),
        ("CHECKER_MANAGEMENT_TLS_CERT_FILE", "server.pem"),
        ("CHECKER_MANAGEMENT_TLS_KEY_FILE", "server-key.pem"),
        ("CHECKER_MANAGEMENT_CLIENT_CA_FILE", "management-ca.pem"),
    ]
}

#[test]
fn enabled_management_listener_refuses_incomplete_configuration() {
    Checker::spawn(&[("CHECKER_MANAGEMENT_LISTEN", "127.0.0.1:0")], |_| {})
        .assert_startup_failed("CHECKER_MANAGEMENT_TLS_CERT_FILE");
}

async fn management_request(
    connector: &TlsConnector,
    address: SocketAddr,
    method: &str,
    path: &str,
    delegation: &str,
    body: &str,
) -> io::Result<String> {
    timeout(Duration::from_secs(3), async {
        let socket = TcpStream::connect(address).await?;
        let mut stream = connector
            .connect(ServerName::try_from("localhost").unwrap(), socket)
            .await?;
        stream
            .write_all(
                format!(
                    "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n{delegation}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await?;
        let mut response = String::new();
        stream.read_to_string(&mut response).await?;
        Ok(response)
    })
    .await?
}

#[tokio::test]
async fn management_checks_certificate_delegation_permissions_and_server_scope() {
    let certs = Certificates::new();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let checker = Checker::spawn(&management_settings(&address.to_string()), |dir| {
        certs.write(dir, &certs.server_key)
    });
    let api = certs.connector(Some((&certs.other_client, &certs.other_client_key)));
    let view =
        "X-Astro-Actor: user-1\r\nX-Astro-Permission: view\r\nX-Astro-Server-Id: test-server\r\n";
    let ready = timeout(Duration::from_secs(3), async {
        loop {
            match management_request(&api, address, "GET", "/status", view, "").await {
                Ok(response) => return response,
                Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {
                    sleep(Duration::from_millis(20)).await;
                }
                Err(error) => panic!("management request failed ({error})"),
            }
        }
    })
    .await
    .unwrap();
    let status = status_body(&ready);
    assert_eq!(status["server_id"], "test-server");
    assert_eq!(status["fps_history"]["window_seconds"], 3600);
    assert!(status["local"].get("probe_started_at").is_none());
    assert!(status["local"].get("sample_age_ms").is_none());

    for identity in [None, Some((&certs.router, &certs.router_key))] {
        let client = certs.connector(identity);
        assert!(
            management_request(&client, address, "GET", "/status", view, "")
                .await
                .is_err()
        );
    }
    let wrong_server = view.replace("test-server", "other-server");
    let duplicate = format!("{view}X-Astro-Actor: user-2\r\n");
    let operate = view.replace("view", "operate") + "Idempotency-Key: fixture-1\r\n";
    for (method, path, delegation, body, code) in [
        ("GET", "/players", view, "", "503"),
        ("GET", "/saves", view, "", "503"),
        ("GET", "/status", "", "", "403"),
        ("GET", "/status", &duplicate, "", "403"),
        ("GET", "/status", &wrong_server, "", "404"),
        ("GET", "/rcon/statistics", view, "", "404"),
        ("POST", "/actions", view, r#"{"type":"save_world"}"#, "403"),
        (
            "POST",
            "/actions",
            &operate,
            r#"{"type":"save_world"}"#,
            "503",
        ),
        ("GET", "/operations/missing", view, "", "404"),
    ] {
        let response = management_request(&api, address, method, path, delegation, body)
            .await
            .unwrap();
        assert!(
            response.starts_with(&format!("HTTP/1.1 {code}")),
            "{response}"
        );
    }

    let mut socket = UnixStream::connect(checker.dir.join("checker.sock"))
        .await
        .unwrap();
    assert_eq!(
        status_body(&request(&mut socket, "GET", "/status").await.unwrap())["server_id"],
        "test-server"
    );
}

#[tokio::test]
async fn management_reads_and_executes_an_operation_only_for_its_issuing_actor() {
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let rcon = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let udp_port = udp.local_addr().unwrap().port();
    let rcon_port = rcon.local_addr().unwrap().port().to_string();
    let command_count = Arc::new(AtomicUsize::new(0));
    let commands = command_count.clone();
    let fixture = tokio::spawn(async move {
        let mut clients = JoinSet::new();
        let whitelist = Arc::new(AtomicBool::new(false));
        loop {
            tokio::select! {
                result = rcon.accept() => {
                    let (socket, _) = result.unwrap();
                    let whitelist = whitelist.clone();
                    let commands = commands.clone();
                    clients.spawn(async move {
                        let mut stream = BufReader::new(socket);
                        let mut line = String::new();
                        stream.read_line(&mut line).await.unwrap();
                        assert_eq!(line, "fixture-password\n");
                        loop {
                            line.clear();
                            if stream.read_line(&mut line).await.unwrap() == 0 {
                                return;
                            }
                            let reply = match line.trim_end() {
                                "DSServerStatistics" => serde_json::json!({
                                    "build": "fixture",
                                    "serverName": "fixture",
                                    "saveGameName": "world",
                                    "isEnforcingWhitelist": whitelist.load(Ordering::Relaxed),
                                }),
                                "DSListPlayers" => serde_json::json!({"playerInfo": []}),
                                "DSListGames" => serde_json::json!({
                                    "activeSaveName": "world",
                                    "gameList": [{"name": "world", "date": "fixture"}],
                                }),
                                "DSSetDenyUnlisted true" => {
                                    commands.fetch_add(1, Ordering::Relaxed);
                                    whitelist.store(true, Ordering::Relaxed);
                                    continue;
                                }
                                unexpected => panic!("unexpected RCON fixture command {unexpected}"),
                            };
                            stream.write_all(reply.to_string().as_bytes()).await.unwrap();
                        }
                    });
                }
                Some(result) = clients.join_next() => result.unwrap(),
            }
        }
    });

    let certs = Certificates::new();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let address_text = address.to_string();
    let mut settings = management_settings(&address_text).to_vec();
    settings.push(("CHECKER_RCON_PORT", &rcon_port));
    let checker = Checker::spawn(&settings, |dir| {
        certs.write(dir, &certs.server_key);
        fs::write(dir.join("Engine.ini"), format!("[URL]\nPort={udp_port}\n")).unwrap();
        fs::write(
            dir.join("AstroServerSettings.ini"),
            "[/Script/Astro.AstroServerSettings]\nConsolePassword=fixture-password\n",
        )
        .unwrap();
    });
    let api = certs.connector(Some((&certs.other_client, &certs.other_client_key)));
    let view =
        "X-Astro-Actor: user-1\r\nX-Astro-Permission: view\r\nX-Astro-Server-Id: test-server\r\n";
    let operate = view.replace("view", "operate") + "Idempotency-Key: fixture-1\r\n";
    timeout(Duration::from_secs(3), async {
        loop {
            match management_request(&api, address, "GET", "/status", view, "").await {
                Ok(response) if status_body(&response)["local"]["state"] == "ready" => break,
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {}
                Err(error) => panic!("management request failed ({error})"),
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();

    let players = management_request(&api, address, "GET", "/players", view, "")
        .await
        .unwrap();
    assert_eq!(status_body(&players), serde_json::json!([]));
    let saves = management_request(&api, address, "GET", "/saves", view, "")
        .await
        .unwrap();
    assert_eq!(status_body(&saves)["active_save_name"], "world");

    let action = r#"{"type":"set_whitelist","enabled":true}"#;
    let created = management_request(&api, address, "POST", "/actions", &operate, action)
        .await
        .unwrap();
    let (headers, body) = created.split_once("\r\n\r\n").unwrap();
    assert!(headers.starts_with("HTTP/1.1 202"), "{created}");
    let operation: Value = serde_json::from_str(body).unwrap();
    let id = operation["operation_id"].as_str().unwrap();
    let path = format!("/operations/{id}");
    let replay = management_request(&api, address, "POST", "/actions", &operate, action)
        .await
        .unwrap();
    assert_eq!(status_body(&replay)["operation_id"], id);
    let conflict = management_request(
        &api,
        address,
        "POST",
        "/actions",
        &operate,
        r#"{"type":"set_whitelist","enabled":false}"#,
    )
    .await
    .unwrap();
    assert!(conflict.starts_with("HTTP/1.1 409"), "{conflict}");
    let foreign = view.replace("user-1", "user-2");
    let foreign = management_request(&api, address, "GET", &path, &foreign, "")
        .await
        .unwrap();
    assert!(foreign.starts_with("HTTP/1.1 404"), "{foreign}");
    let mut socket = UnixStream::connect(checker.dir.join("checker.sock"))
        .await
        .unwrap();
    let local = request(&mut socket, "GET", &path).await.unwrap();
    assert!(local.starts_with("HTTP/1.1 404"), "{local}");

    timeout(Duration::from_secs(3), async {
        loop {
            let response = management_request(&api, address, "GET", &path, view, "")
                .await
                .unwrap();
            if status_body(&response)["state"] == "succeeded" {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(command_count.load(Ordering::Relaxed), 1);
    fixture.abort();
}
