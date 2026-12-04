//! Unit tests for the server error type.

use std::io;

use super::Error;

#[test]
fn a_bind_error_names_the_address() {
    let error = Error::Bind {
        addr: "127.0.0.1:7878".parse().unwrap_or_else(|_| unreachable!()),
        source: io::Error::from(io::ErrorKind::AddrInUse),
    };
    assert!(
        error
            .to_string()
            .starts_with("cannot listen on 127.0.0.1:7878: ")
    );
}

#[test]
fn a_serve_error_renders_its_cause() {
    let error = Error::Serve(io::Error::other("listener closed"));
    assert_eq!(error.to_string(), "server stopped: listener closed");
}

#[test]
fn a_data_directory_error_names_the_directory_and_the_cause() {
    let error = Error::DataDir {
        path: "/srv/gw".into(),
        source: graftwood_core::Error::Storage {
            operation: "open",
            message: "database is locked".to_owned(),
        },
    };
    assert_eq!(
        error.to_string(),
        "cannot open the data directory /srv/gw: storage failed during open: database is locked"
    );
}
