//! Unit tests for the daemon's setup.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::os::unix::fs::PermissionsExt;

use super::{Daemon, instance_id};
use crate::{DaemonConfig, Error};

#[test]
fn an_instance_id_is_128_bits_of_hex_and_differs_every_time() {
    let first = instance_id();
    assert_eq!(first.len(), 32);
    assert!(first.bytes().all(|b| b.is_ascii_hexdigit()), "{first}");
    assert_ne!(first, instance_id());
}

#[tokio::test]
async fn binding_listens_on_the_configured_socket_and_serving_removes_it() {
    let dir = std::env::temp_dir().join(format!("gwd-bind-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    let socket = dir.join("daemon.sock");

    let daemon = Daemon::bind(&DaemonConfig::new(&socket, "http://127.0.0.1:1")).unwrap();
    assert_eq!(daemon.socket(), socket);
    assert!(socket.exists());
    daemon.serve(std::future::ready(())).await.unwrap();
    assert!(
        !socket.exists(),
        "the socket file is removed on the way out"
    );
}

#[tokio::test]
async fn binding_a_taken_socket_fails() {
    let dir = std::env::temp_dir().join(format!("gwd-taken-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    let config = DaemonConfig::new(dir.join("daemon.sock"), "http://127.0.0.1:1");
    let _first = Daemon::bind(&config).unwrap();
    assert!(matches!(
        Daemon::bind(&config),
        Err(Error::AlreadyRunning { .. })
    ));
}
