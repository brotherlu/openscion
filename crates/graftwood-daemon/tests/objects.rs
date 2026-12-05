//! The daemon's node object store, in front of a real server.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::fs;
use std::path::Path;
use std::sync::{Arc, Barrier};
use std::time::Duration;

use clap::Parser;
use graftwood::{Cli, run};
use graftwood_core::{
    ErrorBody, FetchObjects, FrameWriter, ObjectId, ObjectKind, decode_frames, object_id,
};
use graftwood_daemon::write_snapshot;
use support::{
    Canned, Counting, Stub, ask, daemon, daemon_configured, direct, real_server, unreachable,
    working_copy,
};

fn gw(args: &[&str]) -> String {
    let cli = Cli::try_parse_from(std::iter::once("gw").chain(args.iter().copied())).unwrap();
    let mut out = Vec::new();
    run(&cli, &mut out).unwrap();
    String::from_utf8(out).unwrap()
}

/// Every file under `root` outside `.gw`, with its contents.
fn tree(root: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.file_name().is_some_and(|name| name == ".gw") {
                continue;
            }
            if path.is_dir() {
                stack.push(path);
            } else {
                let relative = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_owned();
                files.push((relative, fs::read(&path).unwrap()));
            }
        }
    }
    files.sort();
    files
}

/// A source tree of many small files, imported through `base`.
fn imported(base: &str) -> std::path::PathBuf {
    let source = working_copy("objects-source");
    fs::remove_dir_all(source.join(".gw")).unwrap();
    for dir in 0..6 {
        for file in 0..10 {
            let path = source.join(format!("d{dir}/s/f{file}.txt"));
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, format!("contents {dir} {file}")).unwrap();
        }
    }
    gw(&[
        "--server",
        base,
        "--no-daemon",
        "import",
        source.to_str().unwrap(),
    ]);
    source
}

fn clone_through(socket: &Path, base: &str) -> std::path::PathBuf {
    let dest = working_copy("objects-clone").join("copy");
    gw(&[
        "--server",
        base,
        "--daemon",
        socket.to_str().unwrap(),
        "clone",
        dest.to_str().unwrap(),
    ]);
    dest
}

fn ids_body(ids: &[ObjectId]) -> Vec<u8> {
    serde_json::to_vec(&FetchObjects::new(ids.to_vec())).unwrap()
}

fn blob(text: &str) -> (ObjectId, Vec<u8>) {
    (
        object_id(ObjectKind::Blob, text.as_bytes()),
        text.as_bytes().to_vec(),
    )
}

#[test]
fn eight_concurrent_clones_cost_the_server_one_fetch_of_each_object() {
    let server = real_server();
    let counting = Counting::start(&server, Duration::from_millis(40));
    let source = imported(&counting.base);

    // One clone through a cold daemon: how many objects a clone needs.
    let alone = daemon(&counting.base, 16, 64);
    counting.reset();
    let first = clone_through(&alone, &counting.base);
    let needed = counting.objects();
    assert!(
        needed > 60,
        "a clone fetches the blobs and the trees: {needed}"
    );
    assert_eq!(tree(&first), tree(&source));

    // Eight at once through another cold daemon: no more than that.
    let shared = daemon(&counting.base, 16, 64);
    counting.reset();
    let start = Arc::new(Barrier::new(8));
    let clones: Vec<_> = (0..8)
        .map(|_| {
            let (shared, base, start) = (shared.clone(), counting.base.clone(), Arc::clone(&start));
            std::thread::spawn(move || {
                start.wait();
                clone_through(&shared, &base)
            })
        })
        .collect();
    for clone in clones {
        assert_eq!(tree(&clone.join().unwrap()), tree(&source));
    }
    assert_eq!(counting.objects(), needed, "each object fetched once");
}

#[test]
fn a_request_the_store_can_answer_never_reaches_the_server() {
    let server = real_server();
    let counting = Counting::start(&server, Duration::ZERO);
    let socket = daemon(&counting.base, 4, 4);
    let (id, payload) = blob("uploaded through the daemon");
    let mut frames = FrameWriter::new();
    frames.push(id, &payload);
    assert_eq!(
        ask(&socket, "POST", "/v1/blobs", &frames.finish()).status,
        200
    );

    let answer = ask(&socket, "POST", "/v1/objects", &ids_body(&[id, id]));
    assert_eq!(answer.status, 200);
    let frames = decode_frames(&answer.body).unwrap();
    assert_eq!(frames, vec![(id, &payload[..]), (id, &payload[..])]);
    assert_eq!(counting.object_requests(), 0, "the store held it");
}

#[test]
fn an_object_the_server_does_not_have_is_the_servers_answer_unchanged() {
    let server = real_server();
    let socket = daemon(&server, 4, 4);
    let (id, _) = blob("nobody has this");
    let body = ids_body(&[id]);
    let through = ask(&socket, "POST", "/v1/objects", &body);
    assert_eq!(through, direct(&server, "POST", "/v1/objects", &body));
    assert!(through.status >= 400);
}

#[test]
fn a_forged_object_is_refused_and_not_kept() {
    let (id, _) = blob("what was asked for");
    let mut frames = FrameWriter::new();
    frames.push(id, b"what the server sent instead");
    let forger = Canned::start(200, "application/octet-stream", frames.finish());
    let socket = daemon(&forger.base, 4, 4);

    for round in 1..=2 {
        let answer = ask(&socket, "POST", "/v1/objects", &ids_body(&[id]));
        assert_eq!(answer.status, 502);
        let error: ErrorBody = serde_json::from_slice(&answer.body).unwrap();
        assert_eq!(error.code, "CorruptObject");
        assert_eq!(
            forger.hits(),
            round,
            "nothing was kept, so it was asked again"
        );
    }
}

#[test]
fn an_upload_the_server_refuses_is_not_kept() {
    let refuser = Canned::start(
        500,
        "application/json",
        b"{\"code\":\"StorageError\"}".to_vec(),
    );
    let socket = daemon(&refuser.base, 4, 4);
    let (id, payload) = blob("refused");
    let mut frames = FrameWriter::new();
    frames.push(id, &payload);
    assert_eq!(
        ask(&socket, "POST", "/v1/blobs", &frames.finish()).status,
        500
    );

    // Asked for, it goes to the server (which also refuses): it was not stored.
    let answer = ask(&socket, "POST", "/v1/objects", &ids_body(&[id]));
    assert_eq!(answer.status, 500);
    assert_eq!(refuser.hits(), 2);
}

#[test]
fn objects_the_store_lacks_when_the_server_is_unreachable_are_unavailable() {
    let socket = daemon(&unreachable(), 4, 4);
    let (id, _) = blob("not here");
    let answer = ask(&socket, "POST", "/v1/objects", &ids_body(&[id]));
    assert_eq!(answer.status, 503);
    let error: ErrorBody = serde_json::from_slice(&answer.body).unwrap();
    assert_eq!(error.code, "Unavailable");
}

#[test]
fn a_fetch_that_finds_the_daemon_at_its_bound_is_unavailable() {
    let stub = Stub::start();
    let socket = daemon(&stub.base, 1, 0);
    let held = {
        let socket = socket.clone();
        std::thread::spawn(move || ask(&socket, "GET", "/v1/slow", b""))
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while stub.arrived() < 1 {
        assert!(
            std::time::Instant::now() < deadline,
            "the first request never arrived"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let (id, _) = blob("wanted while busy");
    let refused = ask(&socket, "POST", "/v1/objects", &ids_body(&[id]));
    assert_eq!(refused.status, 503);
    assert_eq!(stub.arrived(), 1, "the fetch never reached the server");
    stub.open();
    held.join().unwrap();
}

#[test]
fn a_small_bound_keeps_the_store_to_two_generations_and_clones_still_come_out_right() {
    let server = real_server();
    let counting = Counting::start(&server, Duration::ZERO);
    let source = imported(&counting.base);
    // Far smaller than one clone's objects, so the store rotates mid-clone.
    let socket = daemon_configured(&counting.base, |config| config.with_max_bytes(6_000));

    for _ in 0..3 {
        let copy = clone_through(&socket, &counting.base);
        assert_eq!(tree(&copy), tree(&source));
    }
    let generations = fs::read_dir(socket.parent().unwrap().join("store"))
        .unwrap()
        .count();
    assert_eq!(generations, 2, "the older generations were deleted");
    assert!(
        counting.objects() > 0,
        "what rotated out had to be fetched again"
    );
}

/// A daemon that has cloned the fixture through `counting`, and the snapshot it
/// can write of what it holds, taken while it is still running.
fn warmed(counting: &Counting, source: &Path) -> (std::path::PathBuf, usize) {
    let socket = daemon(&counting.base, 16, 64);
    assert_eq!(tree(&clone_through(&socket, &counting.base)), tree(source));
    let file = working_copy("snapshot-file").join("objects.snapshot");
    let exported = write_snapshot(&socket.parent().unwrap().join("store"), &file).unwrap();
    assert_eq!(exported.skipped, 0);
    (file, usize::try_from(exported.objects).unwrap())
}

#[test]
fn a_daemon_booted_from_a_snapshot_serves_a_clone_without_the_server() {
    let server = real_server();
    let counting = Counting::start(&server, Duration::ZERO);
    let source = imported(&counting.base);
    let (snapshot, objects) = warmed(&counting, &source);
    assert!(objects > 60);

    counting.reset();
    let booted = daemon_configured(&counting.base, |config| config.with_boot_from(&snapshot));
    let copy = clone_through(&booted, &counting.base);
    assert_eq!(tree(&copy), tree(&source));
    assert_eq!(counting.objects(), 0, "every object came from the snapshot");
    assert_eq!(counting.object_requests(), 0);
}

#[test]
fn a_snapshot_with_a_damaged_frame_boots_without_that_object_and_the_rest_works() {
    let server = real_server();
    let counting = Counting::start(&server, Duration::ZERO);
    let source = imported(&counting.base);
    let (snapshot, _) = warmed(&counting, &source);

    // Flip one byte in the middle of the file: one object's frame fails its hash.
    let mut bytes = fs::read(&snapshot).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 0xFF;
    fs::write(&snapshot, bytes).unwrap();

    counting.reset();
    let booted = daemon_configured(&counting.base, |config| config.with_boot_from(&snapshot));
    let copy = clone_through(&booted, &counting.base);
    assert_eq!(tree(&copy), tree(&source), "the clone is still right");
    assert_eq!(counting.objects(), 1, "only the damaged object was fetched");
}

#[test]
fn a_snapshot_never_stands_in_for_the_server_on_a_write() {
    let server = real_server();
    let counting = Counting::start(&server, Duration::ZERO);
    let source = imported(&counting.base);
    let (snapshot, _) = warmed(&counting, &source);
    let booted = daemon_configured(&counting.base, |config| config.with_boot_from(&snapshot));

    // Uploading a blob the snapshot already holds still reaches the server.
    let known = fs::read(source.join("d0/s/f0.txt")).unwrap();
    let id = object_id(ObjectKind::Blob, &known);
    let mut frames = FrameWriter::new();
    frames.push(id, &known);
    let answer = ask(&booted, "POST", "/v1/blobs", &frames.finish());
    assert_eq!(answer.status, 200);
    let stored: graftwood_core::StoredObjects = serde_json::from_slice(&answer.body).unwrap();
    assert_eq!(stored.ids, vec![id], "the server's own acknowledgement");
}
