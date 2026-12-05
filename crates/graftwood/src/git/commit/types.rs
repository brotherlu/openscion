//! The values a parsed commit is made of.

/// A person and a moment, as git records them on a commit:
/// `Name <email> <seconds> <±hhmm>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ident {
    /// The line exactly as git wrote it, decoded as UTF-8.
    pub(crate) raw: String,
    /// The name part, possibly empty.
    pub(crate) name: String,
    /// The email between `<` and `>`, possibly empty.
    pub(crate) email: String,
}

impl Ident {
    /// `Name <email>`, the form a changeset's `author` takes. An ident that
    /// could not be split (it has no angle brackets in order) is shown as
    /// written.
    pub(crate) fn display(&self) -> String {
        if self.name == self.raw {
            self.name.clone()
        } else {
            format!("{} <{}>", self.name, self.email)
        }
    }
}

/// A commit object, parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GitCommit {
    /// The root tree's id, in hex.
    pub(crate) tree: String,
    /// The parents' ids, in hex, first parent first.
    pub(crate) parents: Vec<String>,
    /// Who wrote it.
    pub(crate) author: Ident,
    /// Who committed it.
    pub(crate) committer: Ident,
    /// The `encoding` header, when the commit has one.
    pub(crate) encoding: Option<String>,
    /// The message exactly as stored, including its final newline.
    pub(crate) message: String,
    /// Whether the message, an ident, or the encoding was not valid UTF-8 and
    /// was decoded with replacement characters, so what was stored cannot be
    /// reproduced from what was kept.
    pub(crate) lossy: bool,
}
