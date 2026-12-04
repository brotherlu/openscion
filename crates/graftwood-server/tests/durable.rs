//! Runs the `graftwood-server` binary over a data directory the way an
//! operator would: it says whether it is durable, it keeps what it is given
//! across a restart, it refuses a directory it should not touch, and a second
//! server cannot share one.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::{
    BINARY, Scratch, agent, commit, get_bytes, get_json, main_ref, move_ref, post_json, start_on,
    try_start, upload,
};
use graftwood_core::{ChangesetRecord, LandRequest, LandResponse, LogPage, RevertRequest};

#[cfg(unix)]
#[test]
fn it_says_whether_it_is_durable_on_the_line_after_its_address() {
    let scratch = Scratch::new("announce");
    let data = scratch.data();
    let mut durable = start_on(&data);
    assert_eq!(
        durable.next_line(),
        format!("graftwood-server: data directory {}", data.display())
    );
    // The server installs its SIGTERM handler once it starts serving, which is
    // after it prints; answer a request first so the signal cannot arrive early.
    assert_eq!(
        get_bytes(&format!("{}/healthz", durable.base)),
        (200, b"ok".to_vec())
    );
    assert!(durable.terminate().success());

    let mut memory = try_start(&["--listen", "127.0.0.1:0"]).unwrap();
    assert_eq!(
        memory.next_line(),
        "graftwood-server: in memory, a restart starts empty"
    );
}

#[cfg(unix)]
#[test]
fn a_restart_serves_the_same_refs_history_and_files() {
    let scratch = Scratch::new("restart");
    let data = scratch.data();

    let first = start_on(&data);
    let base = first.base.clone();
    let root = commit(&base, vec![], "hello.txt", b"hello");
    move_ref(&base, None, root.id);
    let second = commit(&base, vec![root.id], "src/lib.rs", b"pub fn f() {}");
    // Landing from the tip moves the ref without a rebase.
    let landed: LandResponse = serde_json::from_value(
        post_json(
            &format!("{base}/v1/land"),
            &LandRequest::new(second.id, "main"),
        )
        .1,
    )
    .unwrap();
    assert!(landed.moved);
    // A revert, landed on top.
    let reverted: graftwood_core::RebaseResponse = serde_json::from_value(
        post_json(
            &format!("{base}/v1/revert"),
            &RevertRequest::new(second.id, second.id, "bot", "Revert it"),
        )
        .1,
    )
    .unwrap();
    assert!(reverted.created);
    let landed: LandResponse = serde_json::from_value(
        post_json(
            &format!("{base}/v1/land"),
            &LandRequest::new(reverted.id, "main"),
        )
        .1,
    )
    .unwrap();
    let before_ref = main_ref(&base);
    assert_eq!(before_ref.target, landed.landed);
    let (_, before_log) = get_json(&format!("{base}/v1/log?from={}", before_ref.target));
    let before_record = get_json(&format!("{base}/v1/changesets/{}", second.id)).1;
    let before_file = get_bytes(&format!("{base}/v1/changesets/{}/files/hello.txt", root.id));
    assert!(first.terminate().success());

    // The same directory, a new process.
    let restarted = start_on(&data);
    let base = restarted.base.clone();
    assert_eq!(main_ref(&base), before_ref);
    let (_, after_log) = get_json(&format!("{base}/v1/log?from={}", before_ref.target));
    assert_eq!(after_log, before_log);
    let page: LogPage = serde_json::from_value(after_log).unwrap();
    assert_eq!(page.changesets.len(), 3, "root, second, and the revert");
    assert_eq!(
        get_json(&format!("{base}/v1/changesets/{}", second.id)).1,
        before_record
    );
    let record: ChangesetRecord = serde_json::from_value(before_record).unwrap();
    assert_eq!(record.info.id, second.id);
    assert_eq!(
        get_bytes(&format!("{base}/v1/changesets/{}/files/hello.txt", root.id)),
        before_file
    );
    // And it keeps taking writes.
    let next = commit(
        &base,
        vec![before_ref.target],
        "after.txt",
        b"after the restart",
    );
    let moved = move_ref(&base, Some(before_ref.target), next.id);
    assert_eq!(moved.version, before_ref.version + 1);
    assert!(restarted.terminate().success());
}

#[cfg(unix)]
#[test]
fn a_second_server_cannot_share_a_data_directory_and_says_why() {
    let scratch = Scratch::new("shared");
    let data = scratch.data();
    let first = start_on(&data);
    let base = first.base.clone();
    let blob = upload(&base, b"held");

    let output = std::process::Command::new(BINARY)
        .args([
            "--listen",
            "127.0.0.1:0",
            "--data-dir",
            data.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    // It never listened.
    assert!(
        !String::from_utf8(output.stdout)
            .unwrap()
            .contains("listening")
    );
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.starts_with(&format!(
            "graftwood-server: cannot open the data directory {}: ",
            data.display()
        )),
        "{stderr}"
    );
    assert!(stderr.contains("locked"), "{stderr}");
    // The first server is undisturbed, and its uploaded blob survived.
    assert_eq!(upload(&base, b"held"), blob);
    assert!(first.terminate().success());
}

#[test]
fn a_directory_that_is_not_ours_stops_the_server_before_it_listens() {
    let scratch = Scratch::new("foreign");
    let foreign = scratch.path().join("foreign");
    std::fs::create_dir(&foreign).unwrap();
    std::fs::write(foreign.join("notes.txt"), b"mine").unwrap();

    let output = std::process::Command::new(BINARY)
        .args([
            "--listen",
            "127.0.0.1:0",
            "--data-dir",
            foreign.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        !String::from_utf8(output.stdout)
            .unwrap()
            .contains("listening")
    );
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("is not a graftwood data directory"),
        "{stderr}"
    );
    // Left exactly as it was.
    assert_eq!(std::fs::read(foreign.join("notes.txt")).unwrap(), b"mine");
    assert_eq!(std::fs::read_dir(&foreign).unwrap().count(), 1);
}

/// What the writer thread was told succeeded, in the order it heard.
#[cfg(unix)]
#[derive(Debug)]
enum Acknowledged {
    Changeset(graftwood_core::ObjectId),
    Ref(graftwood_core::RefValue),
}

/// One commit and one ref move. A failure comes back as the reason, not a
/// panic, because the server is about to be killed under it.
#[cfg(unix)]
fn step(
    base: &str,
    tip: graftwood_core::ObjectId,
    name: &str,
    sender: &std::sync::mpsc::Sender<Acknowledged>,
) -> Result<graftwood_core::ObjectId, String> {
    use graftwood_core::{
        Change, ChangesetInfo, CreateChangeset, EntryKind, FrameWriter, ObjectKind, RefValue,
        RepoPath, UpdateRef, object_id,
    };

    let bytes = format!("contents of {name}").into_bytes();
    let blob = object_id(ObjectKind::Blob, &bytes);
    let mut frames = FrameWriter::new();
    frames.push(blob, &bytes);
    let uploaded = agent()
        .post(format!("{base}/v1/blobs"))
        .send(&frames.finish()[..])
        .map_err(|error| format!("upload: {error}"))?;
    if uploaded.status().as_u16() != 200 {
        return Err(format!("upload answered {}", uploaded.status()));
    }
    let change = Change::Upsert {
        path: RepoPath::new(name).map_err(|error| error.to_string())?,
        kind: EntryKind::File,
        blob,
    };
    let request = CreateChangeset::new(vec![tip], vec![change], "writer", name);
    let mut created = agent()
        .post(format!("{base}/v1/changesets"))
        .send_json(&request)
        .map_err(|error| format!("create: {error}"))?;
    if created.status().as_u16() != 200 {
        let body = created.body_mut().read_to_string().unwrap_or_default();
        return Err(format!("create answered {}: {body}", created.status()));
    }
    let info: ChangesetInfo = created
        .body_mut()
        .read_json()
        .map_err(|error| format!("create body: {error}"))?;
    sender
        .send(Acknowledged::Changeset(info.id))
        .map_err(|error| error.to_string())?;
    let mut moved = agent()
        .post(format!("{base}/v1/refs/main"))
        .send_json(UpdateRef::new(Some(tip), info.id))
        .map_err(|error| format!("move: {error}"))?;
    if moved.status().as_u16() != 200 {
        return Err(format!("move answered {}", moved.status()));
    }
    let value: RefValue = moved
        .body_mut()
        .read_json()
        .map_err(|error| format!("move body: {error}"))?;
    sender
        .send(Acknowledged::Ref(value))
        .map_err(|error| error.to_string())?;
    Ok(info.id)
}

/// Kills the server with `SIGKILL` while a client is writing to it, over and
/// over, restarting it on the same directory each time. After every restart,
/// everything the client was told had succeeded must be there, the ref must
/// not have gone backwards, and every changeset must be whole: its trees and
/// its files readable. The kill lands at a different point of the stream of
/// requests each round, and the server is never given the chance to shut down.
///
/// The points vary with timing, so this runs only when asked for:
/// `GRAFTWOOD_LIVE_TESTS=1 cargo test -p graftwood-server live_`.
#[cfg(unix)]
#[test]
fn live_a_killed_server_restarts_with_everything_it_acknowledged() {
    if std::env::var_os("GRAFTWOOD_LIVE_TESTS").is_none() {
        eprintln!("skipped: set GRAFTWOOD_LIVE_TESTS=1 to run the kill test");
        return;
    }
    let scratch = Scratch::new("kill");
    let data = scratch.data();
    let mut acknowledged = Vec::new();

    // First, one complete commit and ref, so the ref always exists. Without it
    // a kill that lands after a changeset was stored but before its answer
    // arrived would leave the next round starting from nothing, and its first
    // changeset, having no parent, would be refused.
    let mut main_version = {
        let mut server = start_on(&data);
        let root = commit(&server.base, vec![], "setup", b"the first changeset");
        let main = move_ref(&server.base, None, root.id);
        acknowledged.push(root.id);
        server.kill9();
        main.version
    };

    for (round, kill_after) in [0_usize, 1, 2, 3, 5, 8, 13, 21].into_iter().enumerate() {
        let mut server = start_on(&data);
        let base = server.base.clone();
        let context = format!("round {round}");

        // Everything acknowledged before the last kill survived it.
        for id in &acknowledged {
            let (status, _) = get_json(&format!("{base}/v1/changesets/{id}"));
            assert_eq!(status, 200, "{context}: {id} was acknowledged and is gone");
            let (status, listing) =
                get_json(&format!("{base}/v1/changesets/{id}/tree?recursive=true"));
            assert_eq!(
                status, 200,
                "{context}: the snapshot of {id} is incomplete: {listing}"
            );
            let first = listing["entries"][0]["path"].as_str().unwrap();
            let (status, _) = get_bytes(&format!("{base}/v1/changesets/{id}/files/{first}"));
            assert_eq!(status, 200, "{context}: {first} of {id} is unreadable");
        }
        // Carry on from wherever the ref really is: a kill can land after a
        // move was applied and before its answer arrived.
        let main = main_ref(&base);
        assert!(
            main.version >= main_version,
            "{context}: main went backwards"
        );
        main_version = main.version;
        let tip = main.target;

        let (sender, receiver) = std::sync::mpsc::channel();
        let failure = std::sync::Arc::new(std::sync::Mutex::new(None));
        let writer = {
            let base = base.clone();
            let failure = std::sync::Arc::clone(&failure);
            std::thread::spawn(move || {
                let mut tip = tip;
                for n in 0.. {
                    match step(&base, tip, &format!("r{round}-{n}"), &sender) {
                        Ok(id) => tip = id,
                        Err(reason) => {
                            *failure.lock().unwrap() = Some(reason);
                            return;
                        }
                    }
                }
            })
        };
        let mut messages = Vec::new();
        while messages.len() < kill_after {
            match receiver.recv() {
                Ok(message) => messages.push(message),
                // The writer stopped on its own before the kill: that is a
                // failure of the server or the test, and it says why.
                Err(error) => panic!(
                    "{context}: the writer stopped before the kill ({error}): {:?}",
                    failure.lock().unwrap()
                ),
            }
        }
        server.kill9();
        // Whatever the writer was told before the connection died.
        writer.join().unwrap();
        messages.extend(receiver.try_iter());
        for message in messages {
            match message {
                Acknowledged::Changeset(id) => acknowledged.push(id),
                Acknowledged::Ref(value) => main_version = main_version.max(value.version),
            }
        }
    }
    // One last restart checks the final kill too.
    let server = start_on(&data);
    for id in &acknowledged {
        let (status, _) = get_json(&format!("{}/v1/changesets/{id}", server.base));
        assert_eq!(status, 200, "{id} was acknowledged and is gone");
    }
    assert!(
        acknowledged.len() > 10,
        "the writer made too little progress to prove anything"
    );
}
