//! The marker file that names a data directory's layout.

/// The directory's file naming its layout. The text is exact: a different
/// one means another version of the layout, which this build does not read.
pub(super) const FORMAT_FILE: &str = "FORMAT";

/// What `FORMAT` holds for the layout this build reads and writes.
pub(super) const FORMAT_TEXT: &str = "graftwood-store 1\n";

/// Where the format marker is written before it is renamed into place.
pub(super) const FORMAT_TEMP: &str = "FORMAT.tmp";

/// The SQLite database holding the log and the refs.
pub(super) const METADATA_FILE: &str = "metadata.sqlite3";
