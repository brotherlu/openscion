//! A blocking HTTP client for the Graftwood server API.
//!
//! Each method maps to one endpoint and returns the decoded protocol payload.
//! The client checks the protocol version on [`ServerClient::info`], so a
//! caller that starts there never talks to a server it cannot understand.
//!
//! Query methods return one page at a time and leave following `next` to
//! the caller. Repository paths in a URL are percent-encoded here, and
//! query-string values by the HTTP client, so a file named `a b#c?.txt`
//! reaches the server intact.
//!
//! One client holds one connection pool, so the many requests of a clone or
//! an import reuse connections instead of opening one each.

use std::path::Path;
use std::time::Duration;

use graftwood_core::{
    ChangesRequest, ChangesResponse, ChangesetInfo, ChangesetRecord, CreateChangeset, DaemonInfo,
    DiffPage, DiffRequest, ErrorBody, FetchObjects, IsAncestorResponse, LandRequest, LandResponse,
    ListTreeRequest, LogPage, LogRequest, MAX_FETCH_OBJECTS, MergeBaseResponse, ObjectId,
    RebaseRequest, RebaseResponse, RefValue, RepoPath, RevertRequest, ServerInfo, StatEntry,
    StoredObjects, Token, TreePage, UpdateRef, WatchRequest, WatchResponse, is_compatible,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use ureq::Body;
use ureq::http::Response;

use crate::{Error, Result};

/// An upstream answer relayed without being decoded: what a daemon passes
/// back to its own client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Forwarded {
    /// The HTTP status the server answered.
    pub status: u16,
    /// The `content-type` header, when there was one.
    pub content_type: Option<String>,
    /// The body, byte for byte.
    pub body: Vec<u8>,
}

/// How a client that goes through a daemon retries a daemon that answers
/// `Unavailable`: how many times it asks in all, and how long it waits before
/// the second, doubling each time up to [`MAX_DELAY`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Backoff {
    pub(crate) attempts: u32,
    pub(crate) first_delay: Duration,
}

/// The longest wait between two attempts.
const MAX_DELAY: Duration = Duration::from_secs(2);

impl Backoff {
    /// What `gw` uses: eight attempts over about five seconds.
    pub(crate) const DEFAULT: Self = Self {
        attempts: 8,
        first_delay: Duration::from_millis(50),
    };
}

/// A client for one Graftwood server.
#[derive(Debug, Clone)]
pub struct ServerClient {
    base: String,
    agent: ureq::Agent,
    /// Set when requests go through a daemon, which may be busy: the retry
    /// policy for `Unavailable`. A direct client does not retry.
    retry: Option<Backoff>,
    /// Working copies with fewer tracked files than this are scanned, not
    /// looked up in the daemon's journal.
    journal_floor: usize,
}

impl ServerClient {
    /// Creates a client for the server at `base`, such as
    /// `http://127.0.0.1:7878`. A trailing `/` is ignored.
    ///
    /// # Examples
    ///
    /// ```
    /// # use graftwood::ServerClient;
    /// let client = ServerClient::new("http://127.0.0.1:7878/");
    /// assert_eq!(client.base(), "http://127.0.0.1:7878");
    /// ```
    #[must_use]
    pub fn new(base: impl Into<String>) -> Self {
        let mut base = base.into();
        while base.ends_with('/') {
            base.pop();
        }
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .into();
        Self {
            base,
            agent,
            retry: None,
            journal_floor: 0,
        }
    }

    /// Creates a client for the server at `base` whose requests go to the
    /// daemon listening on `socket`, which relays them. `base` is still the
    /// server's address, for display and for the working copies that remember
    /// it. A daemon that answers `Unavailable` is asked again, with `backoff`,
    /// and never bypassed.
    pub(crate) fn through(
        base: impl Into<String>,
        socket: &Path,
        backoff: Backoff,
        journal_floor: usize,
    ) -> Self {
        let mut client = Self::new(base);
        client.agent = crate::link::unix_agent(socket.to_path_buf());
        client.retry = Some(backoff);
        client.journal_floor = journal_floor;
        client
    }

    /// The fewest tracked files for which the daemon's journal is consulted.
    pub(crate) fn journal_floor(&self) -> usize {
        self.journal_floor
    }

    /// Whether requests go through a daemon.
    #[must_use]
    pub fn is_through_daemon(&self) -> bool {
        self.retry.is_some()
    }

    /// The server's base URL, without a trailing `/`.
    #[must_use]
    pub fn base(&self) -> &str {
        &self.base
    }

    /// Fetches `GET /v1/version` and checks that the protocol binds.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Request`] when the server cannot be reached or answers
    /// with an error status, [`Error::Decode`] when the body is not a
    /// [`ServerInfo`], and [`Error::IncompatibleProtocol`] when the server's
    /// protocol version does not bind to this client's.
    pub fn info(&self) -> Result<ServerInfo> {
        let url = self.url("/v1/version");
        let info: ServerInfo = self.retrying(|| json(&url, self.agent.get(&url).call()))?;
        if !is_compatible(info.protocol_version) {
            return Err(Error::IncompatibleProtocol {
                server: info.protocol_version,
            });
        }
        Ok(info)
    }

    /// Relays `GET path_and_query` and returns the answer as it came, whatever
    /// its status. A node daemon uses it to pass requests it does not answer
    /// itself.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Request`] when the server cannot be reached or its
    /// answer cannot be read.
    pub fn forward_get(&self, path_and_query: &str) -> Result<Forwarded> {
        let url = self.url(path_and_query);
        self.retrying(|| relayed(&url, self.agent.get(&url).call()))
    }

    /// Relays `POST path_and_query` with `body`, and returns the answer as it
    /// came, whatever its status.
    ///
    /// # Errors
    ///
    /// As for [`ServerClient::forward_get`].
    pub fn forward_post(
        &self,
        path_and_query: &str,
        content_type: Option<&str>,
        body: &[u8],
    ) -> Result<Forwarded> {
        let url = self.url(path_and_query);
        self.retrying(|| {
            let mut request = self.agent.post(&url);
            if let Some(content_type) = content_type {
                request = request.header("content-type", content_type);
            }
            relayed(&url, request.send(body))
        })
    }

    /// Asks a daemon what it is with `GET /v1/daemon`. A server answers
    /// `NotFound`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Request`] when nothing answers, [`Error::Server`] when
    /// what answers is not a daemon, and [`Error::Decode`] when its answer is
    /// not a [`DaemonInfo`].
    pub(crate) fn daemon_info(&self) -> Result<DaemonInfo> {
        let url = self.url("/v1/daemon");
        self.retrying(|| json(&url, self.agent.get(&url).call()))
    }

    /// Asks the daemon to watch the working copy at `root` and returns a point
    /// in its change journal, with `POST /v1/daemon/watch`. Asking again for a
    /// root already watched changes nothing.
    ///
    /// # Errors
    ///
    /// As for [`ServerClient::daemon_info`]; a server answers `NotFound`.
    pub(crate) fn watch(&self, root: &str) -> Result<Token> {
        let response: WatchResponse =
            self.post_json("/v1/daemon/watch", &WatchRequest::new(root))?;
        Ok(response.token)
    }

    /// Asks the daemon what changed in the working copy at `root` since
    /// `since`, with `POST /v1/daemon/changes`.
    ///
    /// # Errors
    ///
    /// As for [`ServerClient::daemon_info`].
    pub(crate) fn changes(&self, root: &str, since: &Token) -> Result<ChangesResponse> {
        self.post_json(
            "/v1/daemon/changes",
            &ChangesRequest::new(root, since.clone()),
        )
    }

    /// Uploads a frame stream of blobs with `POST /v1/blobs`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Request`] when the server cannot be reached,
    /// [`Error::Server`] when it rejects the upload, and [`Error::Decode`]
    /// when its answer is not a [`StoredObjects`].
    pub fn upload_blobs(&self, frames: &[u8]) -> Result<StoredObjects> {
        let url = self.url("/v1/blobs");
        self.retrying(|| {
            let request = self
                .agent
                .post(&url)
                .header("content-type", "application/octet-stream");
            json(&url, request.send(frames))
        })
    }

    /// Fetches trees and blobs by id with `POST /v1/objects`, returning the
    /// raw frame stream in request order.
    ///
    /// The server bounds each answer ([`MAX_FETCH_OBJECTS`] ids, and about
    /// [`graftwood_core::MAX_FETCH_BYTES`]), so this asks for at most
    /// [`MAX_FETCH_OBJECTS`] at a time and splits any request the server
    /// refuses with `LimitExceeded` until each part is answered. A single
    /// object is always answered.
    ///
    /// # Errors
    ///
    /// As for [`ServerClient::upload_blobs`].
    pub fn fetch_objects(&self, ids: &[ObjectId]) -> Result<Vec<u8>> {
        let url = self.url("/v1/objects");
        fetch_split(ids, &mut |part| {
            let request = FetchObjects::new(part.to_vec());
            self.retrying(|| bytes(&url, self.agent.post(&url).send_json(&request)))
        })
    }

    /// Creates a changeset with `POST /v1/changesets`.
    ///
    /// # Errors
    ///
    /// As for [`ServerClient::upload_blobs`].
    pub fn create_changeset(&self, request: &CreateChangeset) -> Result<ChangesetInfo> {
        self.post_json("/v1/changesets", request)
    }

    /// Reads a changeset with `GET /v1/changesets/{id}`.
    ///
    /// # Errors
    ///
    /// As for [`ServerClient::upload_blobs`].
    pub fn changeset(&self, id: ObjectId) -> Result<ChangesetRecord> {
        let url = self.url(&format!("/v1/changesets/{id}"));
        self.retrying(|| json(&url, self.agent.get(&url).call()))
    }

    /// Reads a ref with `GET /v1/refs/{name}`.
    ///
    /// # Errors
    ///
    /// As for [`ServerClient::upload_blobs`]; a missing ref is
    /// [`Error::Server`] with code `NotFound`.
    pub fn get_ref(&self, name: &str) -> Result<RefValue> {
        let url = self.url(&format!("/v1/refs/{name}"));
        self.retrying(|| json(&url, self.agent.get(&url).call()))
    }

    /// Moves a ref by compare-and-swap with `POST /v1/refs/{name}`.
    ///
    /// # Errors
    ///
    /// As for [`ServerClient::upload_blobs`]; a lost swap is
    /// [`Error::Server`] with code `RefConflict`.
    pub fn update_ref(&self, name: &str, update: UpdateRef) -> Result<RefValue> {
        self.post_json(&format!("/v1/refs/{name}"), &update)
    }

    /// Reads a page of first-parent history with `GET /v1/log`: by range,
    /// or only the changesets that changed `request.path` when it is set.
    ///
    /// # Errors
    ///
    /// As for [`ServerClient::upload_blobs`]; an `until` off `from`'s
    /// first-parent line is [`Error::Server`] with code
    /// `NotOnFirstParentLine`.
    pub fn log(&self, request: &LogRequest) -> Result<LogPage> {
        let url = self.url("/v1/log");
        self.retrying(|| {
            let mut call = self.agent.get(&url).query("from", request.from.to_string());
            if let Some(until) = request.until {
                call = call.query("until", until.to_string());
            }
            if let Some(path) = &request.path {
                call = call.query("path", path.as_str());
            }
            if let Some(limit) = request.limit {
                call = call.query("limit", limit.to_string());
            }
            json(&url, call.call())
        })
    }

    /// Asks whether `ancestor` is an ancestor of `descendant` with
    /// `GET /v1/ancestry/is-ancestor`. A changeset is its own ancestor.
    ///
    /// # Errors
    ///
    /// As for [`ServerClient::upload_blobs`].
    pub fn is_ancestor(
        &self,
        ancestor: ObjectId,
        descendant: ObjectId,
    ) -> Result<IsAncestorResponse> {
        let url = self.url("/v1/ancestry/is-ancestor");
        self.retrying(|| {
            let call = self
                .agent
                .get(&url)
                .query("ancestor", ancestor.to_string())
                .query("descendant", descendant.to_string());
            json(&url, call.call())
        })
    }

    /// Finds the best common ancestor of `a` and `b` with
    /// `GET /v1/ancestry/merge-base`.
    ///
    /// # Errors
    ///
    /// As for [`ServerClient::upload_blobs`].
    pub fn merge_base(&self, a: ObjectId, b: ObjectId) -> Result<MergeBaseResponse> {
        let url = self.url("/v1/ancestry/merge-base");
        self.retrying(|| {
            let call = self
                .agent
                .get(&url)
                .query("a", a.to_string())
                .query("b", b.to_string());
            json(&url, call.call())
        })
    }

    /// Reads a page of the changes between two snapshots with
    /// `POST /v1/diff`.
    ///
    /// # Errors
    ///
    /// As for [`ServerClient::upload_blobs`].
    pub fn diff(&self, request: &DiffRequest) -> Result<DiffPage> {
        self.post_json("/v1/diff", request)
    }

    /// Reads what lives at `path` in a changeset's snapshot with
    /// `GET /v1/changesets/{id}/stat/{path}`.
    ///
    /// # Errors
    ///
    /// As for [`ServerClient::upload_blobs`]; nothing at the path is
    /// [`Error::Server`] with code `NotFound`.
    pub fn stat(&self, changeset: ObjectId, path: &RepoPath) -> Result<StatEntry> {
        let url = self.url(&format!(
            "/v1/changesets/{changeset}/stat/{}",
            encode_path(path)
        ));
        self.retrying(|| json(&url, self.agent.get(&url).call()))
    }

    /// Reads a page of a directory listing with
    /// `GET /v1/changesets/{id}/tree[/{path}]`.
    ///
    /// # Errors
    ///
    /// As for [`ServerClient::upload_blobs`]; a path that is not a
    /// directory is [`Error::Server`] with code `NotFound`.
    pub fn list_tree(&self, request: &ListTreeRequest) -> Result<TreePage> {
        let url = match &request.path {
            None => self.url(&format!("/v1/changesets/{}/tree", request.changeset)),
            Some(path) => self.url(&format!(
                "/v1/changesets/{}/tree/{}",
                request.changeset,
                encode_path(path)
            )),
        };
        self.retrying(|| {
            let mut call = self.agent.get(&url);
            if request.recursive {
                call = call.query("recursive", "true");
            }
            if let Some(limit) = request.limit {
                call = call.query("limit", limit.to_string());
            }
            if let Some(after) = &request.after {
                call = call.query("after", after.as_str());
            }
            json(&url, call.call())
        })
    }

    /// Reads a file's bytes with `GET /v1/changesets/{id}/files/{path}`.
    ///
    /// # Errors
    ///
    /// As for [`ServerClient::upload_blobs`]; a path that is not a file is
    /// [`Error::Server`] with code `NotFound`.
    pub fn read_file(&self, changeset: ObjectId, path: &RepoPath) -> Result<Vec<u8>> {
        let url = self.url(&format!(
            "/v1/changesets/{changeset}/files/{}",
            encode_path(path)
        ));
        self.retrying(|| bytes(&url, self.agent.get(&url).call()))
    }

    /// Replays a changeset onto another with `POST /v1/rebase`.
    ///
    /// # Errors
    ///
    /// As for [`ServerClient::upload_blobs`]; conflicting changes are
    /// [`Error::MergeConflict`], and nothing was created.
    pub fn rebase(&self, request: &RebaseRequest) -> Result<RebaseResponse> {
        self.post_json("/v1/rebase", request)
    }

    /// Undoes a changeset on top of another with `POST /v1/revert`.
    ///
    /// # Errors
    ///
    /// As for [`ServerClient::rebase`].
    pub fn revert(&self, request: &RevertRequest) -> Result<RebaseResponse> {
        self.post_json("/v1/revert", request)
    }

    /// Moves a ref to include a changeset with `POST /v1/land`, which
    /// rebases the changeset after every lost race.
    ///
    /// # Errors
    ///
    /// As for [`ServerClient::rebase`]; a landing that lost every attempt is
    /// [`Error::Server`] with code `RefConflict`, and a missing ref is
    /// [`Error::Server`] with code `NotFound`.
    pub fn land(&self, request: &LandRequest) -> Result<LandResponse> {
        self.post_json("/v1/land", request)
    }

    fn post_json<T: DeserializeOwned>(&self, path: &str, body: &impl Serialize) -> Result<T> {
        let url = self.url(path);
        self.retrying(|| json(&url, self.agent.post(&url).send_json(body)))
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    /// Runs `attempt`, and runs it again while a daemon in the path answers
    /// `Unavailable` and attempts remain, waiting longer each time. An
    /// `Unavailable` that outlasts the attempts is returned as it is; the
    /// request is never sent anywhere else.
    fn retrying<T>(&self, attempt: impl Fn() -> Result<T>) -> Result<T> {
        let Some(backoff) = self.retry else {
            return attempt();
        };
        let mut delay = backoff.first_delay;
        let mut left = backoff.attempts.max(1);
        loop {
            left -= 1;
            match attempt() {
                Err(Error::Server { code, .. }) if code == "Unavailable" && left > 0 => {
                    std::thread::sleep(delay);
                    delay = (delay * 2).min(MAX_DELAY);
                }
                other => return other,
            }
        }
    }
}

/// Fetches `ids` with `fetch`, at most [`MAX_FETCH_OBJECTS`] at a time,
/// splitting any part the server refuses with `LimitExceeded` in two until
/// every part is answered, and returns the frames in the order of `ids`.
/// Frame streams have no header, so the parts' answers join end to end.
fn fetch_split(
    ids: &[ObjectId],
    fetch: &mut dyn FnMut(&[ObjectId]) -> Result<Vec<u8>>,
) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    // The parts still to ask for, the next one last.
    let mut pending: Vec<&[ObjectId]> = ids.chunks(MAX_FETCH_OBJECTS).rev().collect();
    while let Some(part) = pending.pop() {
        match fetch(part) {
            Ok(bytes) if out.is_empty() => out = bytes,
            Ok(bytes) => out.extend_from_slice(&bytes),
            Err(Error::Server { code, .. }) if code == "LimitExceeded" && part.len() > 1 => {
                let (first, second) = part.split_at(part.len() / 2);
                pending.push(second);
                pending.push(first);
            }
            Err(error) => return Err(error),
        }
    }
    Ok(out)
}

/// Turns a transport failure or an error status into an [`Error`].
fn checked(
    url: &str,
    response: std::result::Result<Response<Body>, ureq::Error>,
) -> Result<Response<Body>> {
    let mut response = response.map_err(|error| Error::Request {
        url: url.to_owned(),
        message: error.to_string(),
    })?;
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    match response.body_mut().read_json::<ErrorBody>() {
        Ok(body) if body.code == "MergeConflict" => Err(Error::MergeConflict {
            url: url.to_owned(),
            paths: body.paths,
        }),
        Ok(body) => Err(Error::Server {
            url: url.to_owned(),
            status: status.as_u16(),
            code: body.code,
            message: body.message,
        }),
        Err(_) => Err(Error::Request {
            url: url.to_owned(),
            message: format!("server answered {status}"),
        }),
    }
}

/// Reads an answer whole, keeping its status and content type.
fn relayed(
    url: &str,
    response: std::result::Result<Response<Body>, ureq::Error>,
) -> Result<Forwarded> {
    let mut response = response.map_err(|error| Error::Request {
        url: url.to_owned(),
        message: error.to_string(),
    })?;
    let status = response.status().as_u16();
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let body = response
        .body_mut()
        .with_config()
        .limit(u64::MAX)
        .read_to_vec()
        .map_err(|error| Error::Request {
            url: url.to_owned(),
            message: error.to_string(),
        })?;
    Ok(Forwarded {
        status,
        content_type,
        body,
    })
}

fn json<T: DeserializeOwned>(
    url: &str,
    response: std::result::Result<Response<Body>, ureq::Error>,
) -> Result<T> {
    checked(url, response)?
        .body_mut()
        .with_config()
        .limit(u64::MAX)
        .read_json()
        .map_err(|error| decode_error(url, &error))
}

fn bytes(url: &str, response: std::result::Result<Response<Body>, ureq::Error>) -> Result<Vec<u8>> {
    checked(url, response)?
        .body_mut()
        .with_config()
        .limit(u64::MAX)
        .read_to_vec()
        .map_err(|error| decode_error(url, &error))
}

/// Percent-encodes a repository path for a URL path, keeping its `/`s: every
/// byte but an unreserved character becomes `%XX`.
fn encode_path(path: &RepoPath) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(path.as_str().len());
    for byte in path.as_str().bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(HEX[usize::from(byte >> 4)]));
            encoded.push(char::from(HEX[usize::from(byte & 0xF)]));
        }
    }
    encoded
}

fn decode_error(url: &str, error: &ureq::Error) -> Error {
    Error::Decode {
        url: url.to_owned(),
        message: error.to_string(),
    }
}

#[cfg(test)]
mod test;
