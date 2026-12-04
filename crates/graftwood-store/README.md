# graftwood-store

Durable implementations of the engine's storage ports, from
[`docs/specs/graftwood-persistence.md`](../../docs/specs/graftwood-persistence.md).
`graftwood-core` defines `ObjectStore` and `MetadataStore` and keeps both in
memory; this crate keeps them on disk, so that `graftwood-core` stays free of
native code and a client that only talks to the engine never builds any of it.

## `FsObjectStore`

One file per object under `<root>/objects/`:

```text
<root>/objects/ab/cdef…    the object, named by its id: two hex characters of
                           directory, sixty-two of file
<root>/objects/tmp/        in-flight writes; emptied when the store opens
```

An object file is a two-byte header and the payload:

```text
u8  format   0 = raw payload; every other value is reserved
u8  kind     'b' blob · 't' tree
…   payload  exactly the bytes the id was computed over
```

The kind is in the file because an id is `BLAKE3(kind ‖ 0x20 ‖ len ‖ 0x00 ‖
payload)`: a read needs it to check the file against its name. The format byte
is not part of any id, so compression can be added later without changing one;
a reader that meets a format it does not know fails with `Malformed`.

### How a batch reaches the disk

`put_all` is durable when it returns, and it is a batch because the cost of
durability is per `fsync`. For the objects not already present it:

1. writes each to a file in `objects/tmp/`;
2. `fsync`s each file, then `rename`s it into place;
3. `fsync`s each directory it added an entry to, once.

A file at its final name has therefore always been written and synced in full:
`rename` is atomic, and it happens only after the `fsync`. A crash leaves, at
worst, files in `tmp/`, which opening the store removes, and objects that
were renamed before it. Both are harmless: content is addressed by hash, so
a complete object is correct whoever wrote it, and an unreferenced one is just
unused.

Every `get` re-hashes what it read and returns `CorruptObject` if the bytes do
not match the id, so damage on the disk is reported and never served. BLAKE3
costs far less than the read it follows.

### What this does and does not promise

It promises what `fsync` promises. On Linux that is that the data and the
directory entry reached the device, if the device honors a flush. On macOS the
standard library's `fsync` asks the drive to write but does not force it to
empty its cache; `F_FULLFSYNC` does, and this store does not use it. On
platforms where a directory cannot be opened for syncing (Windows), the
directory step is skipped, so the guarantee there is that the file's contents
are durable, and that its name may not be until the next flush.

## Tests

The shared conformance suite from `graftwood-core`'s `testing` feature runs
against the store. The rest pins the file format byte for byte, checks that a
failure injected after each step of a write (the write, the `fsync`, the
rename, the directory sync) leaves no incomplete file at a final name, that
damaged and truncated files are reported, and that two threads writing
overlapping batches at once lose nothing.
