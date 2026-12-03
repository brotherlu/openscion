//! The derived-kind contract and the key its values are stored under.

use graftwood_proto::{Changeset, ObjectId};

/// A kind of derived data: a value for each changeset, computed from that
/// changeset and the same kind's values on its parents
/// (`docs/specs/graftwood-data-model.md#derived-data`).
///
/// `derive` must be a pure function of its inputs, so a value can be
/// recomputed from the log at any time and compared with the stored one.
/// Changing what `derive` computes means bumping [`DerivedKind::VERSION`].
pub(crate) trait DerivedKind {
    /// The kind's stable name, the first part of its key.
    const NAME: &'static str;
    /// The version of `derive`; values of different versions never mix.
    const VERSION: u32;
    /// What the kind computes for one changeset.
    type Value;

    /// Computes the value for `changeset` from its parents' values, given in
    /// the changeset's parent order.
    fn derive(changeset: &Changeset, parents: &[&Self::Value]) -> Self::Value;
}

/// The key a derived value is stored under: `(kind, version, changeset id)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct DerivedKey {
    kind: &'static str,
    version: u32,
    changeset: ObjectId,
}

impl DerivedKey {
    /// Builds a key.
    pub(crate) fn new(kind: &'static str, version: u32, changeset: ObjectId) -> Self {
        Self {
            kind,
            version,
            changeset,
        }
    }
}
