//! Unit tests for the canonical encodings and the frame stream.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;

use graftwood_proto::{
    Change, Changeset, CreateChangeset, EntryKind, ObjectId, RepoPath, TreeEntry,
};

use super::{
    FrameWriter, decode_changeset, decode_frames, decode_tree, encode_changeset, encode_tree,
};
use crate::Error;

fn id(byte: u8) -> ObjectId {
    ObjectId::from_bytes([byte; 32])
}

fn reason(result: crate::Result<impl std::fmt::Debug>) -> &'static str {
    match result.unwrap_err() {
        Error::Malformed { reason, .. } => reason,
        other => panic!("unexpected error {other:?}"),
    }
}

#[test]
fn tree_encoding_matches_the_spec_layout() {
    let entries = vec![
        TreeEntry::new("a", EntryKind::File, id(1)),
        TreeEntry::new("b", EntryKind::Executable, id(2)),
        TreeEntry::new("c", EntryKind::Symlink, id(3)),
        TreeEntry::new("d", EntryKind::Tree, id(4)),
    ];
    let bytes = encode_tree(&entries);
    let mut expected = Vec::new();
    for (kind, name, byte) in [
        (b'f', b'a', 1),
        (b'x', b'b', 2),
        (b'l', b'c', 3),
        (b'd', b'd', 4),
    ] {
        expected.extend_from_slice(&[kind, name, 0]);
        expected.extend_from_slice(&[byte; 32]);
    }
    assert_eq!(bytes, expected);
    assert_eq!(decode_tree(&bytes).unwrap(), entries);
}

#[test]
fn the_empty_tree_encodes_to_nothing() {
    assert_eq!(encode_tree(&[]).len(), 0);
    assert_eq!(decode_tree(&[]).unwrap().len(), 0);
}

#[test]
fn tree_decoding_rejects_malformed_input() {
    let good = encode_tree(&[TreeEntry::new("a", EntryKind::File, id(1))]);
    assert_eq!(reason(decode_tree(b"za\0")), "unknown entry kind");
    assert_eq!(reason(decode_tree(b"fabc")), "unterminated name");
    assert_eq!(reason(decode_tree(b"f\xff\0")), "name is not UTF-8");
    assert_eq!(reason(decode_tree(b"f..\0")), "invalid entry name");
    assert_eq!(reason(decode_tree(&good[..10])), "truncated id");
    let twice = [good.clone(), good].concat();
    assert_eq!(reason(decode_tree(&twice)), "entries out of order");
}

#[test]
fn changeset_encoding_matches_the_spec_layout() {
    let mut request = CreateChangeset::new(
        vec![id(9)],
        vec![
            Change::Delete {
                path: RepoPath::new("z").unwrap(),
            },
            Change::Upsert {
                path: RepoPath::new("a").unwrap(),
                kind: EntryKind::File,
                blob: id(1),
            },
        ],
        "me",
        "hi",
    );
    request.metadata = BTreeMap::from([("k".to_owned(), "v".to_owned())]);
    let bytes = encode_changeset(&Changeset::from_request(request, 0x0102));

    let mut expected = vec![1, 0, 0, 0, 1];
    expected.extend_from_slice(&[9; 32]);
    expected.extend_from_slice(&[0, 0, 0, 2]);
    expected.extend_from_slice(&[b'u', 0, 0, 0, 1, b'a', b'f']);
    expected.extend_from_slice(&[1; 32]);
    expected.extend_from_slice(&[b'd', 0, 0, 0, 1, b'z']);
    expected.extend_from_slice(&[0, 0, 0, 2, b'm', b'e', 0, 0, 0, 2, b'h', b'i']);
    expected.extend_from_slice(&[0, 0, 0, 0, 0, 0, 1, 2]);
    expected.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 1, b'k', 0, 0, 0, 1, b'v']);
    assert_eq!(bytes, expected);
}

#[test]
fn frames_round_trip() {
    let mut writer = FrameWriter::new();
    assert!(writer.is_empty());
    writer.push(id(1), b"one");
    writer.push(id(2), b"");
    assert_eq!(writer.len(), 2 * 40 + 3);
    let bytes = writer.finish();
    assert_eq!(
        decode_frames(&bytes).unwrap(),
        vec![(id(1), &b"one"[..]), (id(2), &b""[..])]
    );
}

#[test]
fn frame_decoding_rejects_truncation() {
    let mut writer = FrameWriter::new();
    writer.push(id(1), b"body");
    let bytes = writer.finish();
    assert_eq!(reason(decode_frames(&bytes[..10])), "truncated id");
    assert_eq!(reason(decode_frames(&bytes[..36])), "truncated length");
    assert_eq!(reason(decode_frames(&bytes[..42])), "truncated body");
    let mut huge = bytes[..32].to_vec();
    huge.extend_from_slice(&u64::MAX.to_be_bytes());
    let expected = if usize::BITS < 64 {
        "length out of range"
    } else {
        "truncated body"
    };
    assert_eq!(reason(decode_frames(&huge)), expected);
}

/// The fixture the spec-layout test pins, as a changeset.
fn fixture() -> Changeset {
    let mut request = CreateChangeset::new(
        vec![id(9)],
        vec![
            Change::Delete {
                path: RepoPath::new("z").unwrap(),
            },
            Change::Upsert {
                path: RepoPath::new("a").unwrap(),
                kind: EntryKind::Executable,
                blob: id(1),
            },
        ],
        "me",
        "hi",
    );
    request.metadata = BTreeMap::from([
        ("k".to_owned(), "v".to_owned()),
        ("z".to_owned(), String::new()),
    ]);
    Changeset::from_request(request, 0x0102)
}

#[test]
fn a_changeset_decodes_to_what_was_encoded() {
    let changeset = fixture();
    assert_eq!(
        decode_changeset(&encode_changeset(&changeset)).unwrap(),
        changeset
    );
}

#[test]
fn the_pinned_bytes_decode_to_the_fixture() {
    // The same bytes the spec-layout test pins for encoding, with the
    // executable kind byte and the second metadata entry added.
    let mut bytes = vec![1, 0, 0, 0, 1];
    bytes.extend_from_slice(&[9; 32]);
    bytes.extend_from_slice(&[0, 0, 0, 2]);
    bytes.extend_from_slice(&[b'u', 0, 0, 0, 1, b'a', b'x']);
    bytes.extend_from_slice(&[1; 32]);
    bytes.extend_from_slice(&[b'd', 0, 0, 0, 1, b'z']);
    bytes.extend_from_slice(&[0, 0, 0, 2, b'm', b'e', 0, 0, 0, 2, b'h', b'i']);
    bytes.extend_from_slice(&[0, 0, 0, 0, 0, 0, 1, 2]);
    bytes.extend_from_slice(&[0, 0, 0, 2]);
    bytes.extend_from_slice(&[0, 0, 0, 1, b'k', 0, 0, 0, 1, b'v']);
    bytes.extend_from_slice(&[0, 0, 0, 1, b'z', 0, 0, 0, 0]);
    assert_eq!(decode_changeset(&bytes).unwrap(), fixture());
    assert_eq!(encode_changeset(&fixture()), bytes);
}

#[test]
fn every_truncation_of_a_changeset_is_malformed() {
    let bytes = encode_changeset(&fixture());
    for len in 0..bytes.len() {
        assert!(
            matches!(
                decode_changeset(&bytes[..len]),
                Err(Error::Malformed { .. })
            ),
            "a prefix of {len} bytes decoded"
        );
    }
}

#[test]
fn changeset_decoding_rejects_non_canonical_and_invalid_input() {
    let good = encode_changeset(&fixture());
    let mut with_trailing = good.clone();
    with_trailing.push(0);
    assert_eq!(reason(decode_changeset(&with_trailing)), "trailing bytes");

    let mut bad_version = good.clone();
    bad_version[0] = 2;
    assert_eq!(
        reason(decode_changeset(&bad_version)),
        "unknown format version"
    );

    // Offsets in the fixture: version 1, parents 4 + 32, change count 4.
    let first_change = 1 + 4 + 32 + 4;
    let mut bad_tag = good.clone();
    bad_tag[first_change] = b'q';
    assert_eq!(reason(decode_changeset(&bad_tag)), "unknown change tag");

    let mut tree_upsert = good.clone();
    tree_upsert[first_change + 1 + 4 + 1] = b'd';
    assert_eq!(reason(decode_changeset(&tree_upsert)), "upsert of a tree");

    let mut bad_kind = good.clone();
    bad_kind[first_change + 1 + 4 + 1] = b'?';
    assert_eq!(reason(decode_changeset(&bad_kind)), "unknown entry kind");

    let mut bad_path = good.clone();
    bad_path[first_change + 1 + 4] = b'/';
    assert_eq!(reason(decode_changeset(&bad_path)), "invalid path");

    // Two changes in the wrong order, and the same path twice.
    for (first, second) in [("b", "a"), ("a", "a")] {
        let mut out = vec![1, 0, 0, 0, 0, 0, 0, 0, 2];
        for path in [first, second] {
            out.extend_from_slice(&[b'd', 0, 0, 0, 1]);
            out.extend_from_slice(path.as_bytes());
        }
        assert_eq!(reason(decode_changeset(&out)), "changes out of order");
    }

    let mut bad_text = vec![1, 0, 0, 0, 0, 0, 0, 0, 0];
    bad_text.extend_from_slice(&[0, 0, 0, 1, 0xff]);
    assert_eq!(reason(decode_changeset(&bad_text)), "text is not UTF-8");

    let mut metadata = vec![1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    metadata.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0]);
    metadata.extend_from_slice(&[0, 0, 0, 2]);
    for key in ["b", "a"] {
        metadata.extend_from_slice(&[0, 0, 0, 1]);
        metadata.extend_from_slice(key.as_bytes());
        metadata.extend_from_slice(&[0, 0, 0, 0]);
    }
    assert_eq!(reason(decode_changeset(&metadata)), "metadata out of order");
}

#[test]
fn a_forged_count_cannot_demand_more_than_the_input_holds() {
    // A parent count of four billion in a nine-byte input.
    let mut forged = vec![1];
    forged.extend_from_slice(&u32::MAX.to_be_bytes());
    forged.extend_from_slice(&[0; 4]);
    assert_eq!(reason(decode_changeset(&forged)), "truncated");
}

/// A small deterministic generator, so the round trip needs no dependency.
fn next(state: &mut u64) -> u64 {
    *state = state
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1);
    *state >> 33
}

/// A value below `bound`.
fn below(state: &mut u64, bound: u8) -> u8 {
    u8::try_from(next(state) % u64::from(bound)).unwrap()
}

#[test]
fn random_changesets_round_trip() {
    let mut state = 0x6772_6166_7477_6f6f_u64;
    for round in 0..300 {
        let parent_count = below(&mut state, 3);
        let parents = (1..=parent_count).map(id).collect();
        let path_count = below(&mut state, 6);
        let mut paths: Vec<String> = (0..path_count)
            .map(|n| format!("d{}/f{}-{n}", below(&mut state, 4), below(&mut state, 9)))
            .collect();
        paths.sort();
        paths.dedup();
        let changes = paths
            .iter()
            .map(|path| {
                let path = RepoPath::new(path).unwrap();
                let roll = below(&mut state, 3);
                if roll == 0 {
                    Change::Delete { path }
                } else {
                    let kinds = [EntryKind::File, EntryKind::Executable, EntryKind::Symlink];
                    Change::Upsert {
                        path,
                        kind: kinds[usize::from(below(&mut state, 3))],
                        blob: id(below(&mut state, 250)),
                    }
                }
            })
            .collect();
        let mut request =
            CreateChangeset::new(parents, changes, "agent é", format!("round {round}\n"));
        for n in 0..below(&mut state, 3) {
            request
                .metadata
                .insert(format!("key{n}"), format!("value {}", next(&mut state)));
        }
        let changeset = Changeset::from_request(request, next(&mut state));
        let bytes = encode_changeset(&changeset);
        assert_eq!(
            decode_changeset(&bytes).unwrap(),
            changeset,
            "round {round}"
        );
        assert_eq!(encode_changeset(&decode_changeset(&bytes).unwrap()), bytes);
    }
}
