//! `gw git import`: bringing a git branch's first-parent history in as
//! changesets.
//!
//! The command resolves the branch and the ref it feeds, reads the author map,
//! and hands the work to the importer in [`crate::git`]. With `--strict` it
//! first reads everything without writing, and fails if anything would be
//! left out, so a strict import never writes half of a history.

use std::fmt::Write as _;
use std::path::Path;

use graftwood_core::RepoPath;

use crate::git::{self, AuthorMap, Options, Settings, Summary};
use crate::{Error, Result, ServerClient};

/// What `gw git import` was asked to do.
#[derive(Debug, Clone, Copy)]
pub(crate) struct GitImport<'a> {
    /// The git repository: a git directory or a working tree.
    pub(crate) repo: &'a Path,
    /// The branch to import; `HEAD`'s branch when absent.
    pub(crate) branch: Option<&'a str>,
    /// The ref to write; `git/<branch>` when absent.
    pub(crate) ref_name: Option<&'a str>,
    /// Read and report, write nothing.
    pub(crate) dry_run: bool,
    /// Fail, writing nothing, if anything cannot be imported.
    pub(crate) strict: bool,
    /// Import only changes at or under this directory.
    pub(crate) paths: Option<&'a str>,
    /// A file mapping git identities to authors.
    pub(crate) author_map: Option<&'a Path>,
}

/// Runs the import and returns the ref it fed and what it did.
///
/// # Errors
///
/// Returns [`Error::SkipsRefused`] under `--strict` when something would be
/// left out, the errors of the importer ([`crate::git`]), [`Error::Io`] or
/// [`Error::BadAuthorMap`] for the author map, and a path error for a bad
/// `--paths`.
pub(crate) fn git_import(client: &ServerClient, args: &GitImport<'_>) -> Result<(String, Summary)> {
    let authors = args.author_map.map(AuthorMap::read).transpose()?;
    let prefix = args
        .paths
        .map(|paths| {
            let trimmed = paths.trim_matches('/');
            RepoPath::new(trimmed).map(|path| path.as_str().to_owned())
        })
        .transpose()?;
    let branch = match args.branch {
        Some(branch) => branch.to_owned(),
        None => git::Reader::open(args.repo)?.current_branch()?,
    };
    let ref_name = args
        .ref_name
        .map_or_else(|| format!("git/{branch}"), str::to_owned);
    let settings = Settings {
        plan: Options {
            authors: authors.unwrap_or_default(),
            prefix,
        },
        dry_run: args.dry_run,
        ..Settings::default()
    };
    if args.strict && !args.dry_run {
        let rehearsal = Settings {
            dry_run: true,
            ..settings.clone()
        };
        let looked = git::import(client, args.repo, Some(&branch), &ref_name, &rehearsal)?;
        refuse_skips(&looked)?;
    }
    let summary = git::import(client, args.repo, Some(&branch), &ref_name, &settings)?;
    if args.strict {
        refuse_skips(&summary)?;
    }
    Ok((ref_name, summary))
}

/// Fails if the summary left anything out.
fn refuse_skips(summary: &Summary) -> Result<()> {
    match summary.skipped_total() {
        0 => Ok(()),
        count => Err(Error::SkipsRefused { count }),
    }
}

/// The text `gw git import` prints: one line for what was done, then what was
/// not worth a changeset, then what was left out.
pub(crate) fn report(summary: &Summary, ref_name: &str, dry_run: bool) -> String {
    let mut out = String::new();
    let (created, commits) = (
        plural(summary.created, "changeset"),
        plural(summary.commits, "commit"),
    );
    if dry_run {
        let _ = writeln!(out, "would import {created} from {commits} into {ref_name}");
    } else if summary.commits == 0 {
        let at = summary
            .tip
            .map_or_else(String::new, |tip| format!(" at {tip}"));
        let _ = writeln!(out, "{ref_name} is up to date{at}");
    } else {
        let now = summary
            .tip
            .map_or_else(String::new, |tip| format!(", now at {tip}"));
        let _ = writeln!(
            out,
            "imported {created} from {commits} into {ref_name}{now}"
        );
    }
    if summary.without_changeset > 0 {
        let _ = writeln!(
            out,
            "{} changed nothing this import carries",
            plural(summary.without_changeset, "commit")
        );
    }
    if summary.skipped_total() > 0 {
        let _ = writeln!(out, "skipped {}:", plural(summary.skipped_total(), "entry"));
        for (reason, skipped) in &summary.skipped {
            let more = if skipped.count > skipped.examples.len() {
                ", and more"
            } else {
                ""
            };
            let _ = writeln!(
                out,
                "  {}: {} ({}{more})",
                reason.name(),
                skipped.count,
                skipped.examples.join(", ")
            );
        }
    }
    if summary.orphaned > 0 {
        let _ = writeln!(
            out,
            "{} created and not recorded after losing a race for the ref",
            plural(summary.orphaned, "changeset")
        );
    }
    out
}

/// `1 commit`, `2 commits`.
fn plural(count: usize, word: &str) -> String {
    if count == 1 {
        format!("1 {word}")
    } else if word == "entry" {
        format!("{count} entries")
    } else {
        format!("{count} {word}s")
    }
}

#[cfg(test)]
mod test;
