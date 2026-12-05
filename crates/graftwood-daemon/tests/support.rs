//! Helpers shared by the daemon's integration tests: a real server, a daemon,
//! a stub upstream that can be held, and a bare HTTP/1.1 client for the
//! daemon's Unix socket.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use graftwood_daemon::{Daemon, DaemonConfig};
use graftwood_server::{Server, ServerConfig};

/// A fresh directory only its owner can enter.
pub(crate) fn private_dir(name: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "gwd-{}-{name}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

/// Starts a real server on a free port and returns its base URL.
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

/// Starts a daemon in front of `upstream` and returns its socket.
pub(crate) fn daemon(upstream: &str, concurrency: usize, queue: usize) -> PathBuf {
    daemon_configured(upstream, |config| config.with_bounds(concurrency, queue))
}

/// Starts a daemon in front of `upstream`, configured by `configure`, and
/// returns its socket.
pub(crate) fn daemon_configured(
    upstream: &str,
    configure: impl FnOnce(DaemonConfig) -> DaemonConfig,
) -> PathBuf {
    let socket = private_dir("daemon").join("daemon.sock");
    let config = configure(DaemonConfig::new(&socket, upstream));
    let (ready, bound) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let daemon = Daemon::bind(&config).unwrap();
            ready.send(()).unwrap();
            daemon.serve(std::future::pending()).await.unwrap();
        });
    });
    bound.recv().unwrap();
    socket
}

/// An answer, as the tests compare them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Answer {
    pub(crate) status: u16,
    pub(crate) content_type: Option<String>,
    pub(crate) body: Vec<u8>,
}

/// Sends one request over the daemon's socket and reads the whole answer.
pub(crate) fn ask(socket: &Path, method: &str, target: &str, body: &[u8]) -> Answer {
    let mut stream = UnixStream::connect(socket).unwrap();
    write!(
        stream,
        "{method} {target} HTTP/1.1\r\nhost: daemon\r\nconnection: close\r\ncontent-type: {}\r\ncontent-length: {}\r\n\r\n",
        content_type(body),
        body.len()
    )
    .unwrap();
    stream.write_all(body).unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let split = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .unwrap();
    let head = String::from_utf8(raw[..split].to_vec()).unwrap();
    let mut lines = head.lines();
    let status = lines
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let content_type = lines
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        .map(|(_, value)| value.trim().to_owned());
    Answer {
        status,
        content_type,
        body: raw[split + 4..].to_vec(),
    }
}

/// A JSON body, or a frame stream: the two kinds of body the server takes.
fn content_type(body: &[u8]) -> &'static str {
    if body.first() == Some(&b'{') {
        "application/json"
    } else {
        "application/octet-stream"
    }
}

/// The same request sent straight to the server, as an [`Answer`].
pub(crate) fn direct(base: &str, method: &str, target: &str, body: &[u8]) -> Answer {
    let url = format!("{base}{target}");
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let mut response = if method == "GET" {
        agent.get(&url).call().unwrap()
    } else {
        agent
            .post(&url)
            .header("content-type", content_type(body))
            .send(body)
            .unwrap()
    };
    Answer {
        status: response.status().as_u16(),
        content_type: response
            .headers()
            .get("content-type")
            .map(|value| value.to_str().unwrap().to_owned()),
        body: response
            .body_mut()
            .with_config()
            .limit(u64::MAX)
            .read_to_vec()
            .unwrap(),
    }
}

/// An upstream that accepts requests and answers none until it is opened.
#[derive(Debug, Clone)]
pub(crate) struct Stub {
    pub(crate) base: String,
    arrived: Arc<AtomicUsize>,
    gate: Arc<(Mutex<bool>, Condvar)>,
}

impl Stub {
    /// Starts the stub on a free port.
    pub(crate) fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let arrived = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let (seen, held) = (Arc::clone(&arrived), Arc::clone(&gate));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let (seen, held) = (Arc::clone(&seen), Arc::clone(&held));
                std::thread::spawn(move || {
                    let mut stream = stream.unwrap();
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut line = String::new();
                    while reader.read_line(&mut line).unwrap() > 2 {
                        line.clear();
                    }
                    seen.fetch_add(1, Ordering::SeqCst);
                    let (open, wake) = &*held;
                    let mut open = open.lock().unwrap();
                    while !*open {
                        open = wake.wait(open).unwrap();
                    }
                    write!(
                        stream,
                        "HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: 4\r\nconnection: close\r\n\r\nslow"
                    )
                    .unwrap();
                });
            }
        });
        Self {
            base,
            arrived,
            gate,
        }
    }

    /// How many requests have reached the stub.
    pub(crate) fn arrived(&self) -> usize {
        self.arrived.load(Ordering::SeqCst)
    }

    /// Lets every held request, and every later one, be answered.
    pub(crate) fn open(&self) {
        let (open, wake) = &*self.gate;
        *open.lock().unwrap() = true;
        wake.notify_all();
    }
}

/// A base URL nothing is listening on.
pub(crate) fn unreachable() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    format!("http://{addr}")
}

/// A working copy: a directory with `.gw/` in it, by its real path.
pub(crate) fn working_copy(name: &str) -> PathBuf {
    let root = private_dir(name);
    std::fs::create_dir_all(root.join(".gw")).unwrap();
    std::fs::canonicalize(root).unwrap()
}

/// Reads one HTTP request from `stream`: its method, target, and body.
fn read_request(stream: &std::net::TcpStream) -> (String, String, Vec<u8>) {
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
    (method, target, body)
}

fn respond(stream: &mut std::net::TcpStream, status: u16, content_type: &str, body: &[u8]) {
    write!(
        stream,
        "HTTP/1.1 {status} X\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    )
    .unwrap();
    stream.write_all(body).unwrap();
}

/// A server in front of a real one that counts the objects asked of it, and
/// can be slow about answering for them so that concurrent requests overlap.
#[derive(Debug, Clone)]
pub(crate) struct Counting {
    pub(crate) base: String,
    objects: Arc<AtomicUsize>,
    object_requests: Arc<AtomicUsize>,
}

impl Counting {
    pub(crate) fn start(server: &str, delay: std::time::Duration) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let objects = Arc::new(AtomicUsize::new(0));
        let object_requests = Arc::new(AtomicUsize::new(0));
        let (count, requests, server) = (
            Arc::clone(&objects),
            Arc::clone(&object_requests),
            server.to_owned(),
        );
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let (count, requests, server) =
                    (Arc::clone(&count), Arc::clone(&requests), server.clone());
                std::thread::spawn(move || {
                    let mut stream = stream.unwrap();
                    let (method, target, body) = read_request(&stream);
                    if target == "/v1/objects" {
                        requests.fetch_add(1, Ordering::SeqCst);
                        let asked: serde_json::Value = serde_json::from_slice(&body).unwrap();
                        count.fetch_add(asked["ids"].as_array().unwrap().len(), Ordering::SeqCst);
                        std::thread::sleep(delay);
                    }
                    let answer = direct(&server, &method, &target, &body);
                    respond(
                        &mut stream,
                        answer.status,
                        answer
                            .content_type
                            .as_deref()
                            .unwrap_or("application/octet-stream"),
                        &answer.body,
                    );
                });
            }
        });
        Self {
            base,
            objects,
            object_requests,
        }
    }

    /// How many objects were asked for, over every request.
    pub(crate) fn objects(&self) -> usize {
        self.objects.load(Ordering::SeqCst)
    }

    /// How many requests for objects there were.
    pub(crate) fn object_requests(&self) -> usize {
        self.object_requests.load(Ordering::SeqCst)
    }

    /// Starts counting from nothing.
    pub(crate) fn reset(&self) {
        self.objects.store(0, Ordering::SeqCst);
        self.object_requests.store(0, Ordering::SeqCst);
    }
}

/// A server that gives the same answer to everything, and counts the asking.
#[derive(Debug, Clone)]
pub(crate) struct Canned {
    pub(crate) base: String,
    hits: Arc<AtomicUsize>,
}

impl Canned {
    pub(crate) fn start(status: u16, content_type: &'static str, body: Vec<u8>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let hits = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&hits);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let _ = read_request(&stream);
                seen.fetch_add(1, Ordering::SeqCst);
                respond(&mut stream, status, content_type, &body);
            }
        });
        Self { base, hits }
    }

    /// How many requests it has answered.
    pub(crate) fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}
