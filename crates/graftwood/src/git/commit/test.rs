//! Tests for parsing commit objects from raw bytes: no repository involved.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::{Ident, ident, parse};
use crate::Error;

const ID: &str = "1111111111111111111111111111111111111111";
const TREE: &str = "2222222222222222222222222222222222222222";
const P1: &str = "3333333333333333333333333333333333333333";
const P2: &str = "4444444444444444444444444444444444444444";

fn commit(headers: &[&str], message: &[u8]) -> Vec<u8> {
    let mut bytes = headers.join("\n").into_bytes();
    bytes.extend_from_slice(b"\n\n");
    bytes.extend_from_slice(message);
    bytes
}

fn plain() -> Vec<u8> {
    commit(
        &[
            &format!("tree {TREE}"),
            &format!("parent {P1}"),
            "author Ada Author <ada@example.com> 1700000000 -0500",
            "committer Cy Committer <cy@example.com> 1700000060 +0100",
        ],
        b"subject\n\nbody\n",
    )
}

#[test]
fn a_commit_gives_its_tree_parent_idents_and_message() {
    let parsed = parse(ID, &plain()).unwrap();
    assert_eq!(parsed.tree, TREE);
    assert_eq!(parsed.parents, vec![P1.to_owned()]);
    assert_eq!(
        parsed.author.raw,
        "Ada Author <ada@example.com> 1700000000 -0500"
    );
    assert_eq!(parsed.author.name, "Ada Author");
    assert_eq!(parsed.author.email, "ada@example.com");
    assert_eq!(parsed.author.display(), "Ada Author <ada@example.com>");
    assert_eq!(parsed.committer.email, "cy@example.com");
    assert_eq!(parsed.encoding, None);
    assert_eq!(parsed.message, "subject\n\nbody\n", "byte for byte");
    assert!(!parsed.lossy);
}

#[test]
fn a_root_commit_has_no_parents_and_a_merge_has_several_in_order() {
    let root = commit(
        &[
            &format!("tree {TREE}"),
            "author A <a@x> 1 +0000",
            "committer A <a@x> 1 +0000",
        ],
        b"root\n",
    );
    assert_eq!(parse(ID, &root).unwrap().parents, Vec::<String>::new());
    let merge = commit(
        &[
            &format!("tree {TREE}"),
            &format!("parent {P1}"),
            &format!("parent {P2}"),
            "author A <a@x> 1 +0000",
            "committer A <a@x> 1 +0000",
        ],
        b"merge\n",
    );
    assert_eq!(
        parse(ID, &merge).unwrap().parents,
        vec![P1.to_owned(), P2.to_owned()]
    );
}

#[test]
fn the_encoding_header_is_kept() {
    let bytes = commit(
        &[
            &format!("tree {TREE}"),
            "author A <a@x> 1 +0000",
            "committer A <a@x> 1 +0000",
            "encoding ISO-8859-1",
        ],
        b"m\n",
    );
    assert_eq!(
        parse(ID, &bytes).unwrap().encoding.as_deref(),
        Some("ISO-8859-1")
    );
}

#[test]
fn a_signature_and_a_merge_tag_are_skipped_even_when_they_look_like_headers() {
    let bytes = commit(
        &[
            &format!("tree {TREE}"),
            &format!("parent {P1}"),
            "author A <a@x> 1 +0000",
            "committer A <a@x> 1 +0000",
            "gpgsig -----BEGIN PGP SIGNATURE-----",
            " ",
            " parent 5555555555555555555555555555555555555555",
            " tree not-an-id",
            " -----END PGP SIGNATURE-----",
            "mergetag object 4444444444444444444444444444444444444444",
            " type commit",
            " tag v1",
        ],
        b"signed\n",
    );
    let parsed = parse(ID, &bytes).unwrap();
    assert_eq!(parsed.parents, vec![P1.to_owned()]);
    assert_eq!(parsed.message, "signed\n");
}

#[test]
fn a_message_without_a_final_newline_or_with_none_is_kept_as_it_is() {
    let headers = [
        &*format!("tree {TREE}"),
        "author A <a@x> 1 +0000",
        "committer A <a@x> 1 +0000",
    ];
    assert_eq!(
        parse(ID, &commit(&headers, b"no newline")).unwrap().message,
        "no newline"
    );
    assert_eq!(parse(ID, &commit(&headers, b"")).unwrap().message, "");
    let no_separator = headers.join("\n").into_bytes();
    assert_eq!(parse(ID, &no_separator).unwrap().message, "");
}

#[test]
fn text_that_is_not_utf8_is_decoded_and_marked_lossy() {
    let message = parse(
        ID,
        &commit(
            &[
                &format!("tree {TREE}"),
                "author A <a@x> 1 +0000",
                "committer A <a@x> 1 +0000",
            ],
            b"caf\xe9\n",
        ),
    )
    .unwrap();
    assert_eq!(message.message, "caf\u{fffd}\n");
    assert!(message.lossy);

    let mut bytes = b"tree ".to_vec();
    bytes.extend_from_slice(TREE.as_bytes());
    bytes.extend_from_slice(b"\nauthor Ren\xe9 <r@x> 1 +0000\ncommitter A <a@x> 1 +0000\n\nm\n");
    let author = parse(ID, &bytes).unwrap();
    assert_eq!(author.author.name, "Ren\u{fffd}");
    assert!(author.lossy);
}

#[test]
fn a_missing_required_header_is_a_bad_object() {
    for (headers, missing) in [
        (
            vec!["author A <a@x> 1 +0000", "committer A <a@x> 1 +0000"],
            "tree",
        ),
        (
            vec![&*format!("tree {TREE}"), "committer A <a@x> 1 +0000"],
            "author",
        ),
        (
            vec![&*format!("tree {TREE}"), "author A <a@x> 1 +0000"],
            "committer",
        ),
    ] {
        let error = parse(ID, &commit(&headers, b"m\n")).unwrap_err();
        assert!(
            matches!(&error, Error::BadGitObject { id, message }
                if id == ID && message.contains(missing)),
            "{error}"
        );
    }
}

#[test]
fn an_id_that_is_not_hex_of_a_valid_width_is_a_bad_object() {
    for bad in [
        "tree xyz",
        "tree 22",
        "tree 2222222222222222222222222222222222222222AA",
    ] {
        let bytes = commit(
            &[bad, "author A <a@x> 1 +0000", "committer A <a@x> 1 +0000"],
            b"m\n",
        );
        assert!(matches!(
            parse(ID, &bytes).unwrap_err(),
            Error::BadGitObject { .. }
        ));
    }
    let bytes = commit(
        &[
            &format!("tree {TREE}"),
            "parent nope",
            "author A <a@x> 1 +0000",
            "committer A <a@x> 1 +0000",
        ],
        b"m\n",
    );
    assert!(matches!(
        parse(ID, &bytes).unwrap_err(),
        Error::BadGitObject { message, .. } if message.starts_with("parent")
    ));
}

#[test]
fn sha256_ids_are_accepted() {
    let wide = "a".repeat(64);
    let bytes = commit(
        &[
            &format!("tree {wide}"),
            "author A <a@x> 1 +0000",
            "committer A <a@x> 1 +0000",
        ],
        b"m\n",
    );
    assert_eq!(parse(&wide, &bytes).unwrap().tree, wide);
}

#[test]
fn idents_with_odd_shapes_are_kept_whole() {
    assert_eq!(
        ident("<only@email> 1 +0000"),
        Ident {
            raw: "<only@email> 1 +0000".to_owned(),
            name: String::new(),
            email: "only@email".to_owned(),
        }
    );
    assert_eq!(ident("<> 1 +0000").display(), " <>");
    let bare = ident("no brackets at all");
    assert_eq!(
        (bare.name.as_str(), bare.email.as_str()),
        ("no brackets at all", "")
    );
    assert_eq!(bare.display(), "no brackets at all");
    assert_eq!(ident("Name > backwards <").display(), "Name > backwards <");
}

#[test]
fn a_header_with_no_value_is_ignored() {
    let bytes = commit(
        &[
            &format!("tree {TREE}"),
            "author A <a@x> 1 +0000",
            "committer A <a@x> 1 +0000",
            "novalue",
        ],
        b"m\n",
    );
    assert!(parse(ID, &bytes).is_ok());
}
