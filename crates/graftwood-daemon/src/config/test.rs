//! Unit tests for the daemon's command-line configuration.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use clap::Parser;

use super::{
    DEFAULT_FENCE_TIMEOUT_MS, DEFAULT_JOURNAL_BOUND, DEFAULT_UPSTREAM,
    DEFAULT_UPSTREAM_CONCURRENCY, DEFAULT_UPSTREAM_QUEUE, DaemonConfig,
};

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

#[test]
fn a_count_that_is_not_a_positive_number_is_refused() {
    for args in [
        ["--upstream-concurrency", "many"],
        ["--journal-bound", "0"],
        ["--journal-bound", "-3"],
    ] {
        let mut full = vec!["graftwood-daemon"];
        full.extend(args);
        assert!(DaemonConfig::try_parse_from(full).is_err(), "{args:?}");
    }
}

#[test]
fn watching_defaults_can_be_changed_by_flag_or_builder() {
    let config = DaemonConfig::try_parse_from(["graftwood-daemon"]).unwrap();
    assert_eq!(config.journal_bound, DEFAULT_JOURNAL_BOUND);
    assert_eq!(config.fence_timeout_ms, DEFAULT_FENCE_TIMEOUT_MS);

    let flagged = DaemonConfig::try_parse_from([
        "graftwood-daemon",
        "--journal-bound",
        "50",
        "--fence-timeout-ms",
        "250",
    ])
    .unwrap();
    assert_eq!(
        flagged,
        DaemonConfig::try_parse_from(["graftwood-daemon"])
            .unwrap()
            .with_watching(50, 250)
    );
}

#[test]
fn the_store_directory_can_be_set_by_flag_or_builder() {
    let default = DaemonConfig::try_parse_from(["graftwood-daemon"]).unwrap();
    assert_eq!(default.store, None);
    let flagged =
        DaemonConfig::try_parse_from(["graftwood-daemon", "--store", "/var/cache/gw"]).unwrap();
    assert_eq!(
        flagged,
        DaemonConfig::try_parse_from(["graftwood-daemon"])
            .unwrap()
            .with_store("/var/cache/gw")
    );
}
