//! Unit tests for the Unix-socket transport: connection reuse, a pooled
//! connection the other side closed, and a timeout.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ureq::config::Config;

use super::{UnixConnector, agent, agent_with};

/// A socket in a fresh directory, and how many connections it has accepted.
fn listener(name: &str) -> (UnixListener, PathBuf) {
    let dir = std::env::temp_dir().join(format!("gwu-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("s.sock");
    (UnixListener::bind(&path).unwrap(), path)
}

/// Reads one request, headers and body, from `stream`. `None` at end of input.
fn read_request(reader: &mut BufReader<UnixStream>) -> Option<()> {
    let mut length = 0;
    let mut first = true;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        if line.trim().is_empty() && !first {
            break;
        }
        first = false;
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().unwrap();
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    Some(())
}

const OK: &[u8] = b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok";

/// Serves each connection until the client closes it, or, when `close_after`
/// is set, closes it after that many answers.
fn serve(listener: UnixListener, accepted: Arc<AtomicUsize>, close_after: Option<usize>) {
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let stream = stream.unwrap();
            accepted.fetch_add(1, Ordering::SeqCst);
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut stream = stream;
                let mut answered = 0;
                while read_request(&mut reader).is_some() {
                    stream.write_all(OK).unwrap();
                    answered += 1;
                    if close_after == Some(answered) {
                        return;
                    }
                }
            });
        }
    });
}

fn get(agent: &ureq::Agent) -> String {
    agent
        .get("http://anywhere.invalid/x")
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap()
}

#[test]
fn the_url_host_is_ignored_and_a_quiet_connection_is_reused() {
    let (socket, path) = listener("reuse");
    let accepted = Arc::new(AtomicUsize::new(0));
    serve(socket, Arc::clone(&accepted), None);
    let agent = agent(path);
    assert_eq!(get(&agent), "ok");
    assert_eq!(get(&agent), "ok");
    assert_eq!(accepted.load(Ordering::SeqCst), 1, "one connection, twice");
}

#[test]
fn a_connection_the_daemon_closed_is_not_reused() {
    let (socket, path) = listener("closed");
    let accepted = Arc::new(AtomicUsize::new(0));
    serve(socket, Arc::clone(&accepted), Some(1));
    let agent = agent(path);
    assert_eq!(get(&agent), "ok");
    // Give the other side time to close its end.
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(get(&agent), "ok");
    assert_eq!(accepted.load(Ordering::SeqCst), 2, "a fresh connection");
}

#[test]
fn a_daemon_that_never_answers_times_out() {
    let (socket, path) = listener("silent");
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for stream in socket.incoming() {
            held.push(stream.unwrap());
        }
    });
    let config = Config::builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_millis(100)))
        .build();
    let error = agent_with(path, config)
        .get("http://anywhere.invalid/x")
        .call()
        .unwrap_err();
    assert!(matches!(error, ureq::Error::Timeout(_)), "{error}");
}

#[test]
fn a_missing_socket_is_an_io_error() {
    let error = agent(PathBuf::from("/nonexistent/gw.sock"))
        .get("http://anywhere.invalid/x")
        .call()
        .unwrap_err();
    assert!(matches!(error, ureq::Error::Io(_)), "{error}");
}

#[test]
fn the_connector_names_its_socket_when_debugged() {
    let connector = UnixConnector {
        path: PathBuf::from("/s.sock"),
    };
    assert!(format!("{connector:?}").contains("/s.sock"));
}
