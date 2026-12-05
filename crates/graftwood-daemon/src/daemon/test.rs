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

#[tokio::test]
async fn the_store_defaults_to_a_directory_beside_the_socket_and_can_be_moved() {
    let dir = std::env::temp_dir().join(format!("gwd-store-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();

    let beside = DaemonConfig::new(dir.join("a.sock"), "http://127.0.0.1:1");
    let _first = Daemon::bind(&beside).unwrap();
    assert!(dir.join("store").is_dir());

    let elsewhere = dir.join("elsewhere");
    let moved = DaemonConfig::new(dir.join("b.sock"), "http://127.0.0.1:1").with_store(&elsewhere);
    let _second = Daemon::bind(&moved).unwrap();
    assert!(elsewhere.is_dir());
}

#[tokio::test]
async fn a_store_that_cannot_be_opened_stops_the_daemon_before_it_listens() {
    let dir = std::env::temp_dir().join(format!("gwd-badstore-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    let in_the_way = dir.join("in-the-way");
    fs::write(&in_the_way, b"a file").unwrap();

    let socket = dir.join("c.sock");
    let config =
        DaemonConfig::new(&socket, "http://127.0.0.1:1").with_store(in_the_way.join("store"));
    assert!(matches!(Daemon::bind(&config), Err(Error::Store { .. })));
    assert!(!socket.exists(), "it never listened");
}

#[tokio::test]
async fn the_shutdown_signal_is_listening_from_the_moment_it_is_made() {
    // Made but not yet polled: a SIGTERM sent now must be remembered, not kill
    // the process, and resolve the future when it is finally awaited.
    let shutdown = super::shutdown_signal();
    let sent = std::process::Command::new("kill")
        .args(["-TERM", &std::process::id().to_string()])
        .status()
        .unwrap();
    assert!(sent.success());
    shutdown.await;
}

#[tokio::test]
async fn a_directory_others_can_enter_gets_neither_the_store_nor_the_socket() {
    let dir = std::env::temp_dir().join(format!("gwd-open-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    let config = DaemonConfig::new(dir.join("daemon.sock"), "http://127.0.0.1:1");
    assert!(matches!(
        Daemon::bind(&config),
        Err(Error::InsecureDirectory { .. })
    ));
    assert_eq!(
        fs::read_dir(&dir).unwrap().count(),
        0,
        "nothing was written"
    );
}
