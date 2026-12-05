//! Unit tests for the daemon's command-line configuration.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use clap::Parser;

use super::{DEFAULT_UPSTREAM, DEFAULT_UPSTREAM_CONCURRENCY, DEFAULT_UPSTREAM_QUEUE, DaemonConfig};

#[test]
fn the_defaults_forward_to_the_default_server_with_the_default_bounds() {
    let config = DaemonConfig::try_parse_from(["graftwood-daemon"]).unwrap();
    assert_eq!(config.socket, None);
    assert_eq!(config.upstream, DEFAULT_UPSTREAM);
    assert_eq!(config.upstream_concurrency, DEFAULT_UPSTREAM_CONCURRENCY);
    assert_eq!(config.upstream_queue, DEFAULT_UPSTREAM_QUEUE);
}

#[test]
fn every_option_can_be_set() {
    let config = DaemonConfig::try_parse_from([
        "graftwood-daemon",
        "--socket",
        "/s/daemon.sock",
        "--upstream",
        "http://server:1",
        "--upstream-concurrency",
        "3",
        "--upstream-queue",
        "0",
    ])
    .unwrap();
    assert_eq!(
        config,
        DaemonConfig::new("/s/daemon.sock", "http://server:1").with_bounds(3, 0)
    );
}

#[test]
fn zero_requests_in_flight_is_refused() {
    assert!(
        DaemonConfig::try_parse_from(["graftwood-daemon", "--upstream-concurrency", "0"]).is_err()
    );
}
