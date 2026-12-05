//! The daemon's payloads: registering a working copy and asking what changed.
//!
//! The node daemon serves every route the server does, and three of its own.
//! [`DaemonInfo`] says which upstream a daemon talks to, so a client can tell
//! whether the daemon is for its server. A client registers a working copy
//! with a [`WatchRequest`] and gets back a [`Token`]: a point in that working
//! copy's change journal. A [`ChangesRequest`] asks what changed since a
//! token, and the [`ChangesResponse`] either lists the paths to look at or
//! says [`Rescan`]: the daemon cannot vouch for the interval, so the client
//! must scan the whole tree. The server does not serve these routes.
//! `docs/specs/graftwood-client-daemon.md` has the rules.

mod types;

pub use types::{
    ChangesRequest, ChangesResponse, DaemonInfo, Rescan, Token, WatchRequest, WatchResponse,
};

#[cfg(test)]
mod test;
