mod actions;
mod config;
mod health_api;
mod internal_https;
mod monitor;
mod operations;
mod rcon;
mod web;

use std::{
    fs::{self, File, OpenOptions, Permissions},
    io,
    os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

use axum::serve;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    signal::unix::{SignalKind, signal},
    sync::watch,
    time::timeout,
};

#[tokio::main]
async fn main() -> std::process::ExitCode {
    let mut args = std::env::args();
    let _program = args.next();
    let result = match (args.next().as_deref(), args.next()) {
        (None | Some("serve"), None) => run().await,
        (Some("health"), None) => health().await,
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "usage: astro-checker [serve|health]",
        )),
    };
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("astro-checker: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

async fn run() -> io::Result<()> {
    let settings = config::Settings::load()?;
    let mut term = signal(SignalKind::terminate())?;
    let (tx, rx) = watch::channel(monitor::Snapshot::starting(settings.server_id.clone()));
    let health = health_api::bind(rx.clone()).await?;
    let (listener, _socket_guard) = bind(&settings.socket).await?;
    let owner_uid = fs::metadata(&settings.socket)?.uid();
    let (store, _operations_lock) =
        operations::Store::open(&settings.state_dir, &settings.server_id)?;
    let management =
        if let Some(address) = internal_https::Config::address("CHECKER_MANAGEMENT_LISTEN")? {
            let config = internal_https::Config::load(address, "management", "CHECKER_MANAGEMENT")?;
            let routes = web::management_router(rx.clone(), store.clone());
            Some(internal_https::Server::bind(config, routes).await?)
        } else {
            None
        };
    let router = web::router(rx, store.clone(), owner_uid)
        .into_make_service_with_connect_info::<web::Peer>();
    let mut worker = tokio::spawn(monitor::run(settings, tx, store));
    let result = tokio::select! {
        result = serve(listener, router) => result,
        result = serve_https(health) => result,
        result = serve_https(management) => result,
        _ = &mut worker => return Err(io::Error::other("server monitor exited unexpectedly")),
        _ = term.recv() => Ok(()),
        result = tokio::signal::ctrl_c() => result,
    };
    worker.abort();
    let _ = worker.await;
    result
}

async fn serve_https(server: Option<internal_https::Server>) -> io::Result<()> {
    match server {
        Some(server) => server.serve().await,
        None => std::future::pending().await,
    }
}

async fn health() -> io::Result<()> {
    let ready = timeout(Duration::from_secs(2), async {
        let mut socket = UnixStream::connect(config::socket_path()).await?;
        socket
            .write_all(b"GET /readyz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await?;
        let mut response = BufReader::new(socket);
        let mut status = String::new();
        response.read_line(&mut status).await?;
        Ok::<_, io::Error>(status.split_whitespace().nth(1) == Some("200"))
    })
    .await??;
    if ready {
        Ok(())
    } else {
        Err(io::Error::other("server is not ready"))
    }
}

struct BoundSocket {
    path: PathBuf,
    _lock: File,
}

impl Drop for BoundSocket {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

async fn bind(path: &Path) -> io::Result<(UnixListener, BoundSocket)> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| io::Error::other("socket path must include its directory"))?;
    let directory = fs::metadata(parent)?;
    if !directory.is_dir() || directory.mode() & 0o002 != 0 {
        return Err(io::Error::other(
            "socket directory must not be world-writable",
        ));
    }
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path.with_extension("lock"))?;
    lock.try_lock()
        .map_err(|_| io::Error::other("another checker holds the socket lock"))?;
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_socket() => match UnixStream::connect(path).await {
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    "checker socket is in use",
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {
                fs::remove_file(path)?
            }
            Err(error) => return Err(error),
        },
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "checker socket path is not a socket",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let listener = UnixListener::bind(path)?;
    let guard = BoundSocket {
        path: path.to_owned(),
        _lock: lock,
    };
    fs::set_permissions(path, Permissions::from_mode(0o660))?;
    Ok((listener, guard))
}
