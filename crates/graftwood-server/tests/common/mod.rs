//! Helpers for the tests that run the `graftwood-server` binary: starting it
//! over a data directory, stopping it politely or not, and calling its API.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use graftwood_core::{
    Change, ChangesetInfo, CreateChangeset, EntryKind, FrameWriter, ObjectId, ObjectKind, RefValue,
    RepoPath, StoredObjects, UpdateRef, object_id,
};
use serde_json::Value;

pub(crate) const BINARY: &str = env!("CARGO_BIN_EXE_graftwood-server");

/// A fresh directory under the system temporary directory, removed on drop.
#[derive(Debug)]
pub(crate) struct Scratch(PathBuf);

impl Scratch {
    pub(crate) fn new(name: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "graftwood-server-{}-{name}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }

    /// The data directory a server is pointed at: it must not exist yet, or
    /// be empty, so it is a child of the scratch directory.
    pub(crate) fn data(&self) -> PathBuf {
        self.0.join("data")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A running server process.
#[derive(Debug)]
pub(crate) struct Running {
    child: Child,
    stdout: BufReader<ChildStdout>,
    pub(crate) base: String,
}

/// Starts the server with `args`, waits for its first line, and returns it.
/// `None` means the server exited before it listened.
pub(crate) fn try_start(args: &[&str]) -> Option<Running> {
    let mut child = Command::new(BINARY)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    let Some(base) = line.trim().strip_prefix("graftwood-server listening on ") else {
        let _ = child.wait();
        return None;
    };
    Some(Running {
        base: base.to_owned(),
        child,
        stdout,
    })
}

/// Starts a server over the data directory `dir` on a free port.
pub(crate) fn start_on(dir: &Path) -> Running {
    try_start(&[
        "--listen",
        "127.0.0.1:0",
        "--data-dir",
        dir.to_str().unwrap(),
    ])
    .expect("the server started")
}

impl Running {
    /// The next line the server printed after its address.
    pub(crate) fn next_line(&mut self) -> String {
        let mut line = String::new();
        self.stdout.read_line(&mut line).unwrap();
        line.trim().to_owned()
    }

    /// Asks the server to shut down as a service manager would, and waits.
    #[cfg(unix)]
    pub(crate) fn terminate(mut self) -> ExitStatus {
        let killed = Command::new("kill")
            .args(["-TERM", &self.child.id().to_string()])
            .status()
            .unwrap();
        assert!(killed.success());
        self.child.wait().unwrap()
    }

    /// Kills the server with `SIGKILL`: no shutdown, no flush, no cleanup.
    #[cfg(unix)]
    pub(crate) fn kill9(&mut self) {
        let killed = Command::new("kill")
            .args(["-KILL", &self.child.id().to_string()])
            .status()
            .unwrap();
        assert!(killed.success());
        let _ = self.child.wait();
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(crate) fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
}

pub(crate) fn get_json(url: &str) -> (u16, Value) {
    let mut response = agent().get(url).call().unwrap();
    (
        response.status().as_u16(),
        response.body_mut().read_json().unwrap(),
    )
}

pub(crate) fn post_json(url: &str, body: &impl serde::Serialize) -> (u16, Value) {
    let mut response = agent().post(url).send_json(body).unwrap();
    (
        response.status().as_u16(),
        response.body_mut().read_json().unwrap(),
    )
}

pub(crate) fn get_bytes(url: &str) -> (u16, Vec<u8>) {
    let mut response = agent().get(url).call().unwrap();
    (
        response.status().as_u16(),
        response.body_mut().read_to_vec().unwrap(),
    )
}

pub(crate) fn upload(base: &str, bytes: &[u8]) -> ObjectId {
    let id = object_id(ObjectKind::Blob, bytes);
    let mut frames = FrameWriter::new();
    frames.push(id, bytes);
    let mut response = agent()
        .post(format!("{base}/v1/blobs"))
        .send(&frames.finish()[..])
        .unwrap();
    assert_eq!(response.status().as_u16(), 200);
    let stored: StoredObjects = response.body_mut().read_json().unwrap();
    assert_eq!(stored.ids, [id]);
    id
}

/// Uploads `bytes` and commits it as `path` on `parents`.
pub(crate) fn commit(
    base: &str,
    parents: Vec<ObjectId>,
    path: &str,
    bytes: &[u8],
) -> ChangesetInfo {
    let blob = upload(base, bytes);
    let change = Change::Upsert {
        path: RepoPath::new(path).unwrap(),
        kind: EntryKind::File,
        blob,
    };
    let request = CreateChangeset::new(parents, vec![change], "test", format!("add {path}"));
    let (status, body) = post_json(&format!("{base}/v1/changesets"), &request);
    assert_eq!(status, 200, "{body}");
    serde_json::from_value(body).unwrap()
}

pub(crate) fn move_ref(base: &str, expected: Option<ObjectId>, new: ObjectId) -> RefValue {
    let (status, body) = post_json(
        &format!("{base}/v1/refs/main"),
        &UpdateRef::new(expected, new),
    );
    assert_eq!(status, 200, "{body}");
    serde_json::from_value(body).unwrap()
}

pub(crate) fn main_ref(base: &str) -> RefValue {
    let (status, body) = get_json(&format!("{base}/v1/refs/main"));
    assert_eq!(status, 200, "{body}");
    serde_json::from_value(body).unwrap()
}
