//! The marker file that names a data directory's layout.

/// The directory's file naming its layout. The text is exact: a different
/// one means another version of the layout, which this build does not read.
pub(super) const FORMAT_FILE: &str = "FORMAT";

/// What `FORMAT` holds for a directory of one file per object, the layout
/// before segments. This build still reads it and never writes it.
pub(super) const FORMAT_FILES: &str = "graftwood-store 1\n";

/// What `FORMAT` holds for a directory whose objects are in segments, the
/// layout this build writes.
pub(super) const FORMAT_SEGMENTS: &str = "graftwood-store 2\n";

/// Where the format marker is written before it is renamed into place.
pub(super) const FORMAT_TEMP: &str = "FORMAT.tmp";

/// The SQLite database holding the log and the refs.
pub(super) const METADATA_FILE: &str = "metadata.sqlite3";
