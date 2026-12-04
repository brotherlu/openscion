//! Servers for the client's unit tests — a real `graftwood-server`, and a
//! canned one that answers every request with a fixed body — and a small
//! history to query.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;

use graftwood_core::{
    Change, CreateChangeset, EntryKind, FrameWriter, ObjectId, ObjectKind, RepoPath, UpdateRef,
    object_id,
};
use graftwood_server::{Server, ServerConfig};

use crate::ServerClient;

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
