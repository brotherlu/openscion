//! The equivalence test: `gw status` through the daemon equals a full scan,
//! after every step of a random history.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use clap::Parser;
use graftwood::{Cli, run};
use graftwood_server::{Server, ServerConfig};

use crate::watch::{Backend, Chaos, Mischief, Notify};
use crate::{Daemon, DaemonConfig};

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "gwq-{}-{name}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    fs::canonicalize(dir).unwrap()
}

fn server() -> String {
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

fn daemon(upstream: &str, backend: Arc<dyn Backend>) -> PathBuf {
    let socket = scratch("daemon").join("d.sock");
    let config = DaemonConfig::new(&socket, upstream);
    let (ready, bound) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let daemon = Daemon::bind_with(&config, backend).unwrap();
            ready.send(()).unwrap();
            daemon.serve(std::future::pending()).await.unwrap();
        });
    });
    bound.recv().unwrap();
    socket
}

/// Runs `gw` and returns what it printed.
fn gw(args: &[&str]) -> String {
    let cli = Cli::try_parse_from(std::iter::once("gw").chain(args.iter().copied())).unwrap();
    let mut out = Vec::new();
    run(&cli, &mut out).unwrap();
    String::from_utf8(out).unwrap()
}

/// A small, seedable random source.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, below: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % below as u64).unwrap()
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> Option<&'a T> {
        (!items.is_empty()).then(|| &items[self.roll(items.len())])
    }
}

/// Every file and directory under `root`, outside `.gw`, as relative paths.
fn walk(root: &Path) -> (Vec<String>, Vec<String>) {
    let (mut files, mut dirs) = (Vec::new(), Vec::new());
    let mut stack = vec![String::new()];
    while let Some(prefix) = stack.pop() {
        for entry in fs::read_dir(root.join(&prefix)).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            if prefix.is_empty() && name == ".gw" {
                continue;
            }
            let path = format!("{prefix}{name}");
            if entry.file_type().unwrap().is_dir() {
                stack.push(format!("{path}/"));
                dirs.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files.sort();
    dirs.sort();
    (files, dirs)
}

/// One random change to the working copy.
fn step(root: &Path, dice: &mut Dice, counter: &mut usize) -> String {
    let (files, dirs) = walk(root);
    *counter += 1;
    let fresh = format!("n{counter}");
    let in_dir = |dice: &mut Dice| {
        dice.pick(&dirs)
            .map_or_else(String::new, |dir| format!("{dir}/"))
    };
    match dice.roll(12) {
        0 | 1 => match dice.pick(&files) {
            Some(file) => {
                let body = format!("edit {counter} {}", "x".repeat(dice.roll(5)));
                fs::write(root.join(file), body).unwrap();
                format!("edit {file}")
            }
            None => String::from("nothing"),
        },
        2 | 3 => {
            let path = format!("{}{fresh}.txt", in_dir(dice));
            fs::write(root.join(&path), format!("new {counter}")).unwrap();
            format!("create {path}")
        }
        4 => match dice.pick(&files) {
            Some(file) => {
                fs::remove_file(root.join(file)).unwrap();
                format!("delete {file}")
            }
            None => String::from("nothing"),
        },
        5 => match dice.pick(&files) {
            Some(file) => {
                let to = format!("{}{fresh}.moved", in_dir(dice));
                fs::rename(root.join(file), root.join(&to)).unwrap();
                format!("rename {file} -> {to}")
            }
            None => String::from("nothing"),
        },
        6 => match dice.pick(&dirs) {
            Some(dir) => {
                let to = format!("{fresh}-dir");
                fs::rename(root.join(dir), root.join(&to)).unwrap();
                format!("move directory {dir} -> {to}")
            }
            None => String::from("nothing"),
        },
        7 => match dice.pick(&dirs) {
            Some(dir) => {
                fs::remove_dir_all(root.join(dir)).unwrap();
                format!("remove directory {dir}")
            }
            None => String::from("nothing"),
        },
        8 => {
            let base = in_dir(dice);
            let dir = format!("{base}{fresh}-d/inner");
            fs::create_dir_all(root.join(&dir)).unwrap();
            for n in 0..3 {
                fs::write(
                    root.join(&dir).join(format!("f{n}")),
                    format!("{counter}{n}"),
                )
                .unwrap();
            }
            format!("create directory {dir}")
        }
        9 => match dice.pick(&files) {
            Some(file) => {
                let mode = if dice.roll(2) == 0 { 0o755 } else { 0o644 };
                fs::set_permissions(root.join(file), fs::Permissions::from_mode(mode)).unwrap();
                format!("chmod {file} {mode:o}")
            }
            None => String::from("nothing"),
        },
        10 => match dice.pick(&files) {
            Some(file) => {
                // Rewritten with the bytes it has: touched, not changed.
                let bytes = fs::read(root.join(file)).unwrap();
                fs::write(root.join(file), bytes).unwrap();
                format!("touch {file}")
            }
            None => String::from("nothing"),
        },
        _ => match dice.pick(&files) {
            Some(file) => {
                // A file replaced by a directory holding a file.
                fs::remove_file(root.join(file)).unwrap();
                fs::create_dir_all(root.join(file)).unwrap();
                fs::write(root.join(file).join("inside"), b"inside").unwrap();
                format!("replace file {file} with a directory")
            }
            None => String::from("nothing"),
        },
    }
}

/// The `A`, `M`, and `D` lines of a status.
fn lines(output: &str) -> Vec<String> {
    output
        .lines()
        .filter(|line| !line.starts_with("# "))
        .map(str::to_owned)
        .collect()
}

/// Runs one random history under `mischief`, and returns how many looks used
/// the journal and how many scanned.
fn history(seed: u64, mischief: Mischief, steps: usize) -> (usize, usize) {
    let server = server();
    let backend: Arc<dyn Backend> =
        Arc::new(Chaos::new(Arc::new(Notify::default()), mischief, seed));
    let socket = daemon(&server, backend);
    let sock = socket.to_str().unwrap();

    let root = scratch("tree");
    for dir in 0..4 {
        for file in 0..5 {
            let path = root.join(format!("dir{dir}/sub/file{file}.txt"));
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, format!("{dir} {file}")).unwrap();
        }
    }
    fs::write(root.join("top.txt"), b"top").unwrap();
    let dir = root.to_str().unwrap();
    gw(&["--server", &server, "--daemon", sock, "import", dir]);

    let (mut dice, mut counter) = (Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1), 0);
    let (mut journal, mut scans) = (0, 0);
    for round in 0..steps {
        let what = step(&root, &mut dice, &mut counter);
        let through = gw(&[
            "--server",
            &server,
            "--daemon",
            sock,
            "--journal-min-files",
            "0",
            "status",
            "--verbose",
            "--dir",
            dir,
        ]);
        let scanned = gw(&["--server", &server, "--no-daemon", "status", "--dir", dir]);
        assert_eq!(
            lines(&through),
            lines(&scanned),
            "seed {seed} step {round} ({what}): through the daemon: {through:?}"
        );
        if through.contains("# used the daemon's journal") {
            journal += 1;
        } else {
            scans += 1;
        }
        // Now and then commit, which must leave nothing behind for a scan.
        if round % 9 == 8 && !lines(&scanned).is_empty() {
            gw(&[
                "--server",
                &server,
                "--daemon",
                sock,
                "--journal-min-files",
                "0",
                "commit",
                "-m",
                "step",
                "--dir",
                dir,
            ]);
            let after = gw(&["--server", &server, "--no-daemon", "status", "--dir", dir]);
            assert_eq!(
                lines(&after),
                Vec::<String>::new(),
                "seed {seed} step {round}"
            );
        }
    }
    (journal, scans)
}

#[test]
fn status_through_the_daemon_equals_a_scan_over_a_random_history() {
    let calm = Mischief {
        max_delay_ms: 0,
        overflow_one_in: 0,
        coalesce_one_in: 0,
    };
    let (journal, _) = history(1, calm, 60);
    assert!(journal > 10, "the journal was used only {journal} times");
}

#[test]
fn it_also_holds_when_the_watcher_is_late_coalesces_bursts_and_overflows() {
    let rough = Mischief {
        max_delay_ms: 25,
        overflow_one_in: 40,
        coalesce_one_in: 6,
    };
    let (mut journal, mut scans) = (0, 0);
    for seed in [2, 3, 5] {
        let (j, s) = history(seed, rough, 50);
        journal += j;
        scans += s;
    }
    assert!(journal > 0, "the journal was never used");
    assert!(scans > 0, "no overflow ever made a scan necessary");
}
