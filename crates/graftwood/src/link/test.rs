//! Unit tests for finding the daemon and talking through it. The daemons here
//! are small fakes on a Unix socket, so each test controls exactly what the
//! daemon says.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use graftwood_core::{DaemonInfo, ErrorBody, PROTOCOL_VERSION, ServerInfo, StoredObjects};

use super::{Link, normalize, same_server};
use crate::test_support::{real_server, unreachable_server};
use crate::{Error, ServerClient};

/// What a fake daemon was asked.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Seen {
    method: String,
    target: String,
    body: Vec<u8>,
}

/// A fake daemon: answers `/v1/daemon` with `upstream`, and everything else
/// with whatever `answer` says for the request and how many it has seen.
struct Fake {
    socket: PathBuf,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Fake {
    fn start(
        upstream: &str,
        answer: impl Fn(&Seen, usize) -> (u16, Vec<u8>) + Send + Sync + 'static,
    ) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "gwl-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let socket = dir.join("d.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let info = serde_json::to_vec(&DaemonInfo::new(upstream, "fake")).unwrap();
        let log = Arc::clone(&seen);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut head = String::new();
                reader.read_line(&mut head).unwrap();
                let mut parts = head.split_whitespace();
                let (method, target) = (
                    parts.next().unwrap().to_owned(),
                    parts.next().unwrap().to_owned(),
                );
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line.trim().is_empty() {
                        break;
                    }
                    if let Some((name, value)) = line.split_once(':')
                        && name.eq_ignore_ascii_case("content-length")
                    {
                        length = value.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let request = Seen {
                    method,
                    target,
                    body,
                };
                let (status, payload) = if request.target == "/v1/daemon" {
                    (200, info.clone())
                } else {
                    let count = {
                        let mut log = log.lock().unwrap();
                        log.push(request.clone());
                        log.len()
                    };
                    answer(&request, count)
                };
                write!(
                    stream,
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    payload.len()
                )
                .unwrap();
                stream.write_all(&payload).unwrap();
            }
        });
        Self { socket, seen }
    }

    fn requests(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    fn link(&self) -> Link {
        Link::at(&self.socket).with_backoff(4, Duration::from_millis(1))
    }
}

fn info_body(version: &str) -> Vec<u8> {
    serde_json::to_vec(&ServerInfo::new(version, PROTOCOL_VERSION)).unwrap()
}

fn unavailable() -> Vec<u8> {
    serde_json::to_vec(&ErrorBody::new("Unavailable", "busy")).unwrap()
}

#[test]
fn urls_are_compared_by_scheme_host_and_port() {
    assert_eq!(
        normalize("http://Host:7878/"),
        Some("http://host:7878".into())
    );
    assert_eq!(normalize("http://host"), Some("http://host:80".into()));
    assert_eq!(
        normalize("HTTPS://host/x/y?q"),
        Some("https://host:443".into())
    );
    assert_eq!(normalize("http://u:p@host:1"), Some("http://host:1".into()));
    assert_eq!(normalize("http://[::1]:9"), Some("http://[::1]:9".into()));
    assert_eq!(normalize("ftp://host"), None);
    assert_eq!(normalize("host:7878"), None);
    assert_eq!(normalize("http://host:notaport"), None);
    assert_eq!(normalize("http://:80"), None);
}

#[test]
fn the_same_server_is_recognized_however_it_is_spelled() {
    assert!(same_server(
        "http://127.0.0.1:7878",
        "http://127.0.0.1:7878///"
    ));
    assert!(same_server("http://Example.com", "http://example.com:80/"));
    assert!(!same_server("http://a:1", "http://a:2"));
    assert!(!same_server("http://a:1", "https://a:1"));
    assert!(!same_server("http://localhost:1", "http://127.0.0.1:1"));
    assert!(!same_server("nonsense", "nonsense"));
}

#[test]
fn the_link_follows_the_flags_and_the_environment_value() {
    assert_eq!(Link::find(Some("/s/d.sock"), true), Link::direct());
    assert_eq!(Link::find(Some("off"), false), Link::direct());
    assert_eq!(Link::find(Some("/s/d.sock"), false), Link::at("/s/d.sock"));
    // An empty value is "not set", which means the default location.
    assert_eq!(Link::find(Some(""), false), Link::find(None, false));
}

#[test]
fn with_no_socket_the_client_talks_to_the_server_directly() {
    let server = real_server();
    let missing = std::env::temp_dir().join(format!("gwl-none-{}", std::process::id()));
    for link in [Link::direct(), Link::at(missing.join("d.sock"))] {
        let client = link.client(&server);
        assert!(!client.is_through_daemon());
        assert_eq!(
            client.info().unwrap().server_version,
            env!("CARGO_PKG_VERSION")
        );
    }
}

#[test]
fn a_socket_nobody_listens_on_means_direct() {
    let server = real_server();
    let fake = Fake::start(&server, |_, _| (200, Vec::new()));
    let stale = fake.socket.with_file_name("stale.sock");
    drop(UnixListener::bind(&stale).unwrap());
    assert!(stale.exists());
    assert!(!Link::at(&stale).client(&server).is_through_daemon());
}

#[test]
fn something_that_is_not_a_daemon_means_direct() {
    // Whatever answers `/v1/daemon` with a 404, as a server would, is not a
    // daemon.
    let dir = std::env::temp_dir().join(format!("gwl-notd-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let socket = dir.join("d.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap() > 2 {
                line.clear();
            }
            stream
                .write_all(b"HTTP/1.1 404 X\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                .unwrap();
        }
    });
    let server = real_server();
    assert!(!Link::at(&socket).client(&server).is_through_daemon());
}

#[test]
fn a_daemon_for_another_server_is_not_used() {
    let server = real_server();
    let fake = Fake::start("http://somewhere-else:1", |_, _| (200, info_body("fake")));
    let client = fake.link().client(&server);
    assert!(!client.is_through_daemon());
    assert_eq!(
        client.info().unwrap().server_version,
        env!("CARGO_PKG_VERSION")
    );
    assert_eq!(fake.requests(), Vec::<Seen>::new());
}

#[test]
fn a_daemon_for_this_server_carries_every_request() {
    let server = real_server();
    let fake = Fake::start(&server, |_, _| (200, info_body("via-the-daemon")));
    let client = fake.link().client(&server);
    assert!(client.is_through_daemon());
    assert_eq!(
        client.base(),
        server,
        "the server's address is still the base"
    );
    assert_eq!(client.info().unwrap().server_version, "via-the-daemon");
    assert_eq!(fake.requests().len(), 1);
    assert_eq!(fake.requests()[0].target, "/v1/version");
}

#[test]
fn a_busy_daemon_is_asked_again_and_a_post_body_is_sent_every_time() {
    let server = unreachable_server();
    let stored = serde_json::to_vec(&StoredObjects::new(vec![])).unwrap();
    let fake = Fake::start(&server, move |_, count| {
        if count < 3 {
            (503, unavailable())
        } else {
            (200, stored.clone())
        }
    });
    let client = fake.link().client(&server);
    assert!(client.is_through_daemon());
    client.upload_blobs(b"frames").unwrap();
    let seen = fake.requests();
    assert_eq!(seen.len(), 3);
    assert!(
        seen.iter()
            .all(|r| r.method == "POST" && r.body == b"frames")
    );
}

#[test]
fn a_daemon_that_stays_busy_is_never_bypassed() {
    // The server is unreachable: a client that went around the daemon would
    // fail with a request error, not with the daemon's `Unavailable`.
    let server = unreachable_server();
    let fake = Fake::start(&server, |_, _| (503, unavailable()));
    let client = fake.link().client(&server);
    let error = client.info().unwrap_err();
    assert!(
        matches!(&error, Error::Server { status: 503, code, .. } if code == "Unavailable"),
        "{error:?}"
    );
    assert_eq!(fake.requests().len(), 4, "every attempt went to the daemon");
}

#[test]
fn other_errors_are_not_retried() {
    let server = unreachable_server();
    let body = serde_json::to_vec(&ErrorBody::new("NotFound", "no such ref")).unwrap();
    let fake = Fake::start(&server, move |_, _| (404, body.clone()));
    let client = fake.link().client(&server);
    assert!(matches!(
        client.get_ref("main"),
        Err(Error::Server { status: 404, .. })
    ));
    assert_eq!(fake.requests().len(), 1);
}

#[test]
fn a_direct_client_does_not_retry() {
    let server = real_server();
    assert!(matches!(
        ServerClient::new(&server).get_ref("missing"),
        Err(Error::Server { status: 404, .. })
    ));
}
