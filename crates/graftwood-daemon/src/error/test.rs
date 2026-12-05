//! Unit tests for the daemon's error type.

use std::io;
use std::path::PathBuf;

use super::Error;

fn path() -> PathBuf {
    PathBuf::from("/run/graftwood/daemon.sock")
}

#[test]
fn each_error_names_what_to_fix() {
    assert_eq!(
        Error::NoDefaultSocket.to_string(),
        "no socket path: pass --socket, or set XDG_RUNTIME_DIR"
    );
    let directory = Error::Directory {
        path: path(),
        source: io::Error::other("denied"),
    };
    assert_eq!(
        directory.to_string(),
        "cannot use the socket directory /run/graftwood/daemon.sock: denied"
    );
    assert!(
        Error::InsecureDirectory { path: path() }
            .to_string()
            .contains("mode 0700")
    );
    assert_eq!(
        Error::AlreadyRunning { path: path() }.to_string(),
        "a daemon is already listening on /run/graftwood/daemon.sock"
    );
    let bind = Error::Bind {
        path: path(),
        source: io::Error::from(io::ErrorKind::AddrInUse),
    };
    assert!(
        bind.to_string()
            .starts_with("cannot listen on /run/graftwood/daemon.sock: ")
    );
    assert!(
        Error::Serve(io::Error::other("closed"))
            .to_string()
            .starts_with("daemon stopped: ")
    );
}

#[test]
fn is_a_standard_error() {
    fn assert_error<E: std::error::Error + Send + Sync + 'static>() {}
    assert_error::<Error>();
}
