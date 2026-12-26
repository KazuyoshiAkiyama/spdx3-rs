// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The data of the folder `tests` for the unit tests.

use std::path::{Path, PathBuf};

pub struct Case {
    pub input: String,
    /// What JavaScript writes for it without an indent and with 2 spaces, or None if `JSON.parse` refuses it or a name is repeated.
    pub written: Option<[String; 2]>,
    /// An object has a name twice.
    pub repeats: bool,
}

fn tests() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests")
}

/// The cases that `tests/stringify.mjs` wrote.
pub fn cases() -> Vec<Case> {
    let text = std::fs::read_to_string(tests().join("stringify.txt")).unwrap();
    let parts = |record: &str| {
        let parts: Vec<_> = record.splitn(3, '\n').map(str::to_string).collect();
        Case {
            input: parts[0].clone(),
            written: parts[1..].to_vec().try_into().ok(),
            repeats: parts.get(1).is_some_and(|part| part == "repeated name"),
        }
    };
    text.strip_suffix('\n')
        .unwrap()
        .split("\n\n")
        .map(parts)
        .collect()
}

/// Each fixture with its path below `tests/fixtures`.
pub fn fixtures() -> Vec<(String, Vec<u8>)> {
    let root = tests().join("fixtures");
    let mut folders = vec![root.clone()];
    let mut files = Vec::new();
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else if !path.ends_with("SOURCES.md") {
                let parts = path.strip_prefix(&root).unwrap().iter();
                let parts: Vec<_> = parts.map(|part| part.to_str().unwrap()).collect();
                files.push((parts.join("/"), std::fs::read(&path).unwrap()));
            }
        }
    }
    files.sort();
    files
}

/// A file without a source could have any license, and `reuse lint` skips `*.spdx.json`.
#[test]
fn each_fixture_is_in_the_list_of_sources() {
    let sources = std::fs::read_to_string(tests().join("fixtures/SOURCES.md")).unwrap();
    let mut listed: Vec<_> = sources
        .lines()
        .filter_map(|line| Some(line.strip_prefix("| `")?.split_once('`')?.0))
        .collect();
    listed.sort();
    let fixtures = fixtures();
    let mut found = vec!["../../schema/spdx-json-schema-3.0.1.json"];
    found.extend(fixtures.iter().map(|(name, _)| name.as_str()));
    assert!(found.len() > 30);
    assert_eq!(found, listed);
}
