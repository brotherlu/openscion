//! The platform watcher: inotify on Linux, `FSEvents` on macOS, through
//! `notify` (`docs/adr/0002-use-notify-for-file-watching.md`).

use std::path::Path;

use notify::event::{ModifyKind, RenameMode};
use notify::{Event, EventKind, RecursiveMode, Watcher};

use graftwood_core::Rescan;

use super::{Backend, Failure, Handle, Raw, Sink};

/// Watches with the platform's recommended `notify` watcher.
#[derive(Debug, Default)]
pub(crate) struct Notify(());

impl Backend for Notify {
    fn watch(&self, root: &Path, sink: Sink) -> Result<Handle, Failure> {
        let mut watcher = notify::recommended_watcher(move |result: notify::Result<Event>| {
            for raw in translate(result) {
                sink(raw);
            }
        })
        .map_err(|error| failure(&error))?;
        watcher
            .watch(root, RecursiveMode::Recursive)
            .map_err(|error| failure(&error))?;
        Ok(Handle::new(watcher))
    }
}

/// What a `notify` result means to the journal.
fn translate(result: notify::Result<Event>) -> Vec<Raw> {
    let event = match result {
        Ok(event) => event,
        Err(error) => {
            return vec![Raw::Lost(match error.kind {
                notify::ErrorKind::MaxFilesWatch => Rescan::WatchLimit,
                // Whatever the platform failed at, events may be missing.
                _ => Rescan::Overflow,
            })];
        }
    };
    let mut out = Vec::new();
    if event.need_rescan() {
        out.push(Raw::Lost(Rescan::Overflow));
    }
    // Opening, reading, and closing change nothing; the writes that matter
    // arrive as their own events.
    if matches!(event.kind, EventKind::Access(_)) {
        return out;
    }
    let removed = matches!(
        event.kind,
        EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(RenameMode::From))
    );
    for (index, path) in event.paths.into_iter().enumerate() {
        // A rename reported whole lists where it came from first.
        let gone = removed
            || (index == 0
                && matches!(
                    event.kind,
                    EventKind::Modify(ModifyKind::Name(RenameMode::Both))
                ));
        out.push(Raw::Changed {
            path,
            removed: gone,
        });
    }
    out
}

fn failure(error: &notify::Error) -> Failure {
    match error.kind {
        notify::ErrorKind::MaxFilesWatch => Failure::Limit,
        _ => Failure::Failed(error.to_string()),
    }
}

#[cfg(test)]
mod test;
