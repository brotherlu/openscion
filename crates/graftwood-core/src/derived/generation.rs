//! Generation numbers: `1 + max(parent generations)`, with the root at 1.
//!
//! A generation is strictly greater than every parent's, so a changeset can
//! only be an ancestor of changesets with a higher generation. Ancestry
//! searches use that to prune. Deriving one reads every parent's generation,
//! so it costs O(parents) per append.

use graftwood_proto::Changeset;

use super::{DerivedKind, Parents, Values};
use crate::Result;

/// The generation-number kind.
#[derive(Debug)]
pub(crate) struct Generation;

impl DerivedKind for Generation {
    const NAME: &'static str = "generation";
    const VERSION: u32 = 1;
    const PARENTS: Parents = Parents::All;
    type Value = u64;

    fn derive(_changeset: &Changeset, parents: &[&u64], _: &impl Values<u64>) -> Result<u64> {
        Ok(parents.iter().map(|value| **value).max().unwrap_or(0) + 1)
    }
}
