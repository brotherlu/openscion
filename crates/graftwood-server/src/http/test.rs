//! Tests for the HTTP surface, over a real socket.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use graftwood_core::{PROTOCOL_VERSION, ServerInfo};
use tokio::sync::oneshot;

use super::Server;
use crate::{Error, ServerConfig};

async fn start() -> (String, oneshot::Sender<()>, tokio::task::JoinHandle<()>) {
    let server = Server::bind(&ServerConfig::new("127.0.0.1:0".parse().unwrap()))
        .await
        .unwrap();
    let base = format!("http://{}", server.local_addr());
    let (stop, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        server
            .serve(async {
                let _ = stopped.await;
            })
            .await
            .unwrap();
    });
    (base, stop, task)
}

async fn get(url: String) -> (u16, String) {
    tokio::task::spawn_blocking(move || {
        let mut response = ureq::get(&url).call().unwrap();
        let status = response.status().as_u16();
        (status, response.body_mut().read_to_string().unwrap())
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn healthz_reports_ok() {
    let (base, stop, task) = start().await;
    assert_eq!(get(format!("{base}/healthz")).await, (200, "ok".to_owned()));
    stop.send(()).unwrap();
    task.await.unwrap();
}

#[tokio::test]
async fn version_reports_the_package_and_protocol_versions() {
    let (base, stop, task) = start().await;
    let (status, body) = get(format!("{base}/v1/version")).await;
    assert_eq!(status, 200);
    assert_eq!(
        serde_json::from_str::<ServerInfo>(&body).unwrap(),
        ServerInfo::new(env!("CARGO_PKG_VERSION"), PROTOCOL_VERSION)
    );
    stop.send(()).unwrap();
    task.await.unwrap();
}

#[tokio::test]
async fn binding_an_address_in_use_fails_with_bind() {
    let first = Server::bind(&ServerConfig::new("127.0.0.1:0".parse().unwrap()))
        .await
        .unwrap();
    let taken = ServerConfig::new(first.local_addr());
    let error = Server::bind(&taken).await.unwrap_err();
    assert!(matches!(error, Error::Bind { addr, .. } if addr == first.local_addr()));
}

/// A fresh directory under the system temporary directory, removed on drop.
struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "graftwood-server-http-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn the_data_directory_is_opened_before_the_address_is_bound() {
    let scratch = Scratch::new("order");
    // A directory the server must refuse, and an address that is taken: if the
    // address were bound first, the error would be about the address.
    let foreign = scratch.0.join("foreign");
    std::fs::create_dir(&foreign).unwrap();
    std::fs::write(foreign.join("notes.txt"), b"mine").unwrap();
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let config = ServerConfig::new(taken.local_addr().unwrap()).with_data_dir(&foreign);
    match Server::bind(&config).await.unwrap_err() {
        Error::DataDir { path, source } => {
            assert_eq!(path, foreign);
            assert_eq!(source.code(), "StorageError");
        }
        other => panic!("expected the data directory to fail first, got {other:?}"),
    }
}

#[tokio::test]
async fn a_server_over_a_data_directory_creates_it_and_serves() {
    let scratch = Scratch::new("create");
    let data = scratch.0.join("data");
    let server =
        Server::bind(&ServerConfig::new("127.0.0.1:0".parse().unwrap()).with_data_dir(&data))
            .await
            .unwrap();
    assert!(data.join("FORMAT").is_file());
    assert!(data.join("metadata.sqlite3").is_file());
    let base = format!("http://{}", server.local_addr());
    let (stop, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        server
            .serve(async {
                let _ = stopped.await;
            })
            .await
            .unwrap();
    });
    assert_eq!(get(format!("{base}/healthz")).await, (200, "ok".to_owned()));
    // While it runs, no second server gets the directory.
    let second =
        Server::bind(&ServerConfig::new("127.0.0.1:0".parse().unwrap()).with_data_dir(&data)).await;
    assert!(matches!(second, Err(Error::DataDir { .. })));
    stop.send(()).unwrap();
    task.await.unwrap();
    // After a graceful stop, the directory is free again.
    Server::bind(&ServerConfig::new("127.0.0.1:0".parse().unwrap()).with_data_dir(&data))
        .await
        .unwrap();
}
