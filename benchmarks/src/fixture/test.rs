//! Unit tests for fixture generation.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::{Fixture, FixtureShape};

const SHAPE: FixtureShape = FixtureShape {
    directories: 3,
    files_per_directory: 4,
    file_bytes: 100,
};

#[test]
fn the_same_seed_generates_the_same_fixture() {
    assert_eq!(Fixture::generate(SHAPE, 1), Fixture::generate(SHAPE, 1));
}

#[test]
fn different_seeds_generate_different_contents() {
    assert_ne!(Fixture::generate(SHAPE, 1), Fixture::generate(SHAPE, 2));
}

#[test]
fn the_shape_sets_the_file_count_paths_and_sizes() {
    let fixture = Fixture::generate(SHAPE, 1);
    assert_eq!(fixture.files().len(), 12);
    assert_eq!(fixture.files()[0].path, "dir0000/file0000.txt");
    assert_eq!(fixture.files()[11].path, "dir0002/file0003.txt");
    assert!(
        fixture
            .files()
            .iter()
            .all(|file| file.contents.len() == 100)
    );
    assert!(
        fixture
            .files()
            .iter()
            .flat_map(|file| &file.contents)
            .all(|byte| (b' '..=b'~').contains(byte))
    );
}

#[test]
fn directories_lists_each_top_level_directory_once_in_order() {
    let fixture = Fixture::generate(
        FixtureShape {
            directories: 3,
            files_per_directory: 2,
            file_bytes: 8,
        },
        1,
    );
    assert_eq!(fixture.directories(), ["dir0000", "dir0001", "dir0002"]);
    let none = Fixture::generate(
        FixtureShape {
            directories: 0,
            files_per_directory: 2,
            file_bytes: 8,
        },
        1,
    );
    assert_eq!(none.directories().len(), 0);
}
