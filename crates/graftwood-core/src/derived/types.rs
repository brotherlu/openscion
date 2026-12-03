//! The derived-kind contract and the key its values are stored under.

use graftwood_proto::{Changeset, ObjectId};

use crate::Result;

/// Which parents' values a kind needs before it can derive a changeset's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Parents {
    /// Only the first parent's: the kind follows the first-parent line.
    First,
    /// Every parent's.
    All,
}

/// Read access to one kind's stored values, by changeset id.
///
/// A kind reads its parents' values, and may read its own values on older
/// ancestors through them; this is how it reaches them.
pub(crate) trait Values<V> {
    /// The value stored for `changeset`, if there is one.
    fn value(&self, changeset: ObjectId) -> Option<&V>;
}

/// A kind of derived data: a value for each changeset, computed from that
/// changeset and the same kind's values on its parents and their ancestors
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
    /// Which parents' values `derive` receives.
    const PARENTS: Parents;
    /// What the kind computes for one changeset.
    type Value;

    /// Computes the value for `changeset` from the values of the parents
    /// [`DerivedKind::PARENTS`] names, given in the changeset's parent order,
    /// reading any older ancestor's value through `values`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::NotFound`] when an ancestor's value it needs is
    /// missing.
    fn derive(
        changeset: &Changeset,
        parents: &[&Self::Value],
        values: &impl Values<Self::Value>,
    ) -> Result<Self::Value>;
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
