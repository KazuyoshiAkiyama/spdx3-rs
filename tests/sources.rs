// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn files(folder: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files(&path, found);
        } else {
            found.push(path);
        }
    }
}

/// A file without a source could have any license, and `reuse lint` skips `*.spdx.json`.
#[test]
fn each_fixture_is_in_the_list_of_sources() {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut found = Vec::new();
    files(&folder, &mut found);
    let name = |path: &PathBuf| {
        let parts = path.strip_prefix(&folder).unwrap().iter();
        parts
            .map(|part| part.to_str().unwrap())
            .collect::<Vec<_>>()
            .join("/")
    };
    let found: BTreeSet<String> = found
        .iter()
        .map(name)
        .filter(|name| name != "SOURCES.md")
        .collect();
    let sources = std::fs::read_to_string(folder.join("SOURCES.md")).unwrap();
    let listed: BTreeSet<String> = sources
        .lines()
        .filter_map(|line| Some(line.strip_prefix("| `")?.split_once('`')?.0.to_string()))
        .filter(|name| !name.starts_with("../"))
        .collect();
    assert!(!found.is_empty());
    assert_eq!(found, listed);
}
