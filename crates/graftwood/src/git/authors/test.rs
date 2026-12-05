//! Tests for the author map: its syntax, its precedence, and its errors.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::AuthorMap;
use crate::Error;
use crate::git::commit::Ident;
use crate::test_support::scratch;

fn ident(name: &str, email: &str) -> Ident {
    Ident {
        raw: format!("{name} <{email}> 1 +0000"),
        name: name.to_owned(),
        email: email.to_owned(),
    }
}

#[test]
fn an_identity_no_rule_names_is_kept_as_git_wrote_it() {
    let map = AuthorMap::default();
    assert_eq!(map.author(&ident("Ada", "ada@x")), "Ada <ada@x>");
}

#[test]
fn a_whole_identity_rule_beats_an_email_rule() {
    let map = AuthorMap::parse(
        "ada@x = by-email\n\
         Ada <ada@x> = Ada Lovelace <ada@example.com>\n",
    )
    .unwrap();
    assert_eq!(
        map.author(&ident("Ada", "ada@x")),
        "Ada Lovelace <ada@example.com>"
    );
    assert_eq!(map.author(&ident("A. Lovelace", "ada@x")), "by-email");
}

#[test]
fn email_rules_ignore_case_and_whole_identities_do_not() {
    let map = AuthorMap::parse("Ci@Build.Example = ci-bot\nAda <ada@x> = Ada L\n").unwrap();
    assert_eq!(map.author(&ident("CI", "ci@build.example")), "ci-bot");
    assert_eq!(map.author(&ident("Ada", "ada@x")), "Ada L");
    assert_eq!(map.author(&ident("ada", "ada@x")), "ada <ada@x>");
}

#[test]
fn comments_and_blank_lines_are_ignored_and_whitespace_is_trimmed() {
    let map = AuthorMap::parse("# who is who\n\n   a@x   =   Someone Else  \n").unwrap();
    assert_eq!(map.author(&ident("A", "a@x")), "Someone Else");
}

#[test]
fn an_equals_sign_inside_an_email_is_part_of_it() {
    let map = AuthorMap::parse("Bob <bob=work@x> = Bob <bob@x>\n").unwrap();
    assert_eq!(map.author(&ident("Bob", "bob=work@x")), "Bob <bob@x>");
}

#[test]
fn a_malformed_line_names_its_number() {
    for (text, line) in [
        ("fine@x = ok\nno equals here\n", 2),
        ("= nothing\n", 1),
        ("a@x =\n", 1),
        ("a@x = one\n\nA@X = two\n", 3),
        ("Ada <a@x> = one\nAda <a@x> = two\n", 2),
    ] {
        let error = AuthorMap::parse(text).unwrap_err();
        assert!(
            matches!(&error, Error::BadAuthorMap { line: found, .. } if *found == line),
            "{text:?}: {error}"
        );
    }
}

#[test]
fn a_map_is_read_from_a_file() {
    let dir = scratch("authors");
    let path = dir.join("map");
    std::fs::write(&path, "a@x = Someone\n").unwrap();
    let map = AuthorMap::read(&path).unwrap();
    assert_eq!(map.author(&ident("A", "a@x")), "Someone");
    assert!(matches!(
        AuthorMap::read(&dir.join("missing")).unwrap_err(),
        Error::Io { .. }
    ));
}
