//! Servers for the client's unit tests — a real `graftwood-server`, and a
//! canned one that answers every request with a fixed body — and a small
//! history to query.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use graftwood_core::{
    Change, CreateChangeset, DaemonInfo, EntryKind, FrameWriter, ObjectId, ObjectKind, RepoPath,
    UpdateRef, object_id,
};
use graftwood_server::{Server, ServerConfig};

use crate::{Link, ServerClient};

/// Starts a real server on a free loopback port and returns its base URL.
///
/// The server runs on its own runtime thread until the test process exits.
pub(crate) fn real_server() -> String {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let server = Server::bind(&ServerConfig::new("127.0.0.1:0".parse().unwrap()))
                .await
                .unwrap();
            sender.send(server.local_addr()).unwrap();
            server.serve(std::future::pending()).await.unwrap();
        });
    });
    format!("http://{}", receiver.recv().unwrap())
}

/// Starts a daemon in front of `upstream` on a socket of its own and returns
/// the socket's path. It runs on its own runtime thread until the test process
/// exits.
pub(crate) fn daemon_for(upstream: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("daemon");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    // A short name: a socket path is limited to about a hundred bytes.
    let socket = dir.join("d.sock");
    let config = graftwood_daemon::DaemonConfig::new(&socket, upstream);
    let (ready, bound) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let daemon = graftwood_daemon::Daemon::bind(&config).unwrap();
            ready.send(()).unwrap();
            daemon.serve(std::future::pending()).await.unwrap();
        });
    });
    bound.recv().unwrap();
    socket
}

/// A server over a data directory that can be stopped, so a test can start a
/// second one on the same directory, as a restart would.
#[derive(Debug)]
pub(crate) struct Durable {
    pub(crate) base: String,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// Starts a server on a free port that keeps its repository in the data
/// directory `dir`.
pub(crate) fn durable_server(dir: &std::path::Path) -> Durable {
    durable_server_at(dir, "127.0.0.1:0")
}

/// Starts a server on `listen` that keeps its repository in `dir`. A restart
/// uses the address the first run had, because a working copy remembers it.
pub(crate) fn durable_server_at(dir: &std::path::Path, listen: &str) -> Durable {
    let (sender, receiver) = std::sync::mpsc::channel();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let config = ServerConfig::new(listen.parse().unwrap()).with_data_dir(dir);
    let thread = std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let server = Server::bind(&config).await.unwrap();
            sender.send(server.local_addr()).unwrap();
            server
                .serve(async {
                    let _ = stopped.await;
                })
                .await
                .unwrap();
        });
    });
    Durable {
        base: format!("http://{}", receiver.recv().unwrap()),
        stop: Some(stop),
        thread: Some(thread),
    }
}

impl Durable {
    /// The `host:port` the server listens on.
    pub(crate) fn address(&self) -> &str {
        self.base.strip_prefix("http://").unwrap()
    }

    /// Shuts the server down and waits until it has released its directory.
    pub(crate) fn stop(mut self) {
        self.shut_down();
    }

    fn shut_down(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap();
        }
    }
}

impl Drop for Durable {
    fn drop(&mut self) {
        self.shut_down();
    }
}

/// Starts a server that answers every request with `status` and `body`, and
/// returns its base URL.
pub(crate) fn canned_server(status: u16, body: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            let mut length = 0;
            while reader.read_line(&mut line).unwrap() > 2 {
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
                line.clear();
            }
            // Read the request body too: closing with it unread would reset
            // the connection under a client still sending.
            std::io::copy(&mut reader.by_ref().take(length), &mut std::io::sink()).unwrap();
            write!(
                stream,
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    format!("http://{addr}")
}

/// A base URL nothing is listening on.
pub(crate) fn unreachable_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    format!("http://{addr}")
}

/// A fresh, empty scratch directory unique to this test.
pub(crate) fn scratch(name: &str) -> std::path::PathBuf {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "graftwood-test-{}-{name}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    if dir.exists() {
        std::fs::remove_dir_all(&dir).unwrap();
    }
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A file name with every character a URL gives a meaning to.
pub(crate) const ODD_PATH: &str = "odd/a b#c%d?e&f+é.txt";

/// The changesets of [`history`]:
///
/// ```text
/// root ── second ── merge      (merge's parents: second, side; `main`)
///    └── side ────────┘
/// ```
///
/// `root` holds `README.md`, `src/lib.rs`, and [`ODD_PATH`]; `second`
/// rewrites `src/lib.rs`; `side` adds `side.txt`.
pub(crate) struct History {
    pub(crate) root: ObjectId,
    pub(crate) second: ObjectId,
    pub(crate) side: ObjectId,
    pub(crate) merge: ObjectId,
}

/// Builds [`History`] on the server behind `client` and points `main` at
/// its merge.
pub(crate) fn history(client: &ServerClient) -> History {
    let blobs: [&[u8]; 5] = [b"readme", b"v1", b"odd", b"v2", b"side"];
    let mut frames = FrameWriter::new();
    for blob in blobs {
        frames.push(object_id(ObjectKind::Blob, blob), blob);
    }
    client.upload_blobs(&frames.finish()).unwrap();
    let file = |path: &str, blob: &[u8]| Change::Upsert {
        path: RepoPath::new(path).unwrap(),
        kind: EntryKind::File,
        blob: object_id(ObjectKind::Blob, blob),
    };
    let create = |parents: Vec<ObjectId>, changes: Vec<Change>, message: &str| {
        client
            .create_changeset(&CreateChangeset::new(parents, changes, "test", message))
            .unwrap()
            .id
    };
    let root = create(
        vec![],
        vec![
            file("README.md", b"readme"),
            file("src/lib.rs", b"v1"),
            file(ODD_PATH, b"odd"),
        ],
        "root",
    );
    let second = create(
        vec![root],
        vec![file("src/lib.rs", b"v2")],
        "second\n\nbody",
    );
    let side = create(vec![root], vec![file("side.txt", b"side")], "side");
    let merge = create(vec![second, side], vec![], "merge");
    client
        .update_ref("main", UpdateRef::new(None, merge))
        .unwrap();
    History {
        root,
        second,
        side,
        merge,
    }
}

/// Uploads `bytes` and commits it as `path` on `parent`, without moving any
/// ref. The message names the file and its content, so two branches that
/// differ only in content are two changesets.
pub(crate) fn branch(
    client: &ServerClient,
    parent: ObjectId,
    path: &str,
    bytes: &[u8],
) -> ObjectId {
    let blob = object_id(ObjectKind::Blob, bytes);
    let mut frames = FrameWriter::new();
    frames.push(blob, bytes);
    client.upload_blobs(&frames.finish()).unwrap();
    let change = Change::Upsert {
        path: RepoPath::new(path).unwrap(),
        kind: EntryKind::File,
        blob,
    };
    let message = format!("{path}: {}", String::from_utf8_lossy(bytes));
    client
        .create_changeset(&CreateChangeset::new(
            vec![parent],
            vec![change],
            "test",
            message,
        ))
        .unwrap()
        .id
}

/// What a fake daemon was asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Seen {
    pub(crate) method: String,
    pub(crate) target: String,
    pub(crate) body: Vec<u8>,
}

/// A fake daemon: answers `/v1/daemon` with `upstream`, and everything else
/// with whatever `answer` says for the request and how many it has seen.
pub(crate) struct Fake {
    pub(crate) socket: PathBuf,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Fake {
    pub(crate) fn start(
        upstream: &str,
        answer: impl Fn(&Seen, usize) -> (u16, Vec<u8>) + Send + Sync + 'static,
    ) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "gwf-{}-{}",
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

    pub(crate) fn requests(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    pub(crate) fn link(&self) -> Link {
        Link::at(&self.socket)
            .with_journal_floor(Some(0))
            .with_backoff(4, Duration::from_millis(1))
    }
}
