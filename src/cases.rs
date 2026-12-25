// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The data of the folder `tests` for the unit tests.

use std::path::{Path, PathBuf};

pub struct Case {
    pub input: String,
    /// What JavaScript writes for it without an indent and with 2 spaces, or None if `JSON.parse` refuses it.
    pub written: Option<[String; 2]>,
}

fn tests() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests")
}

/// The cases that `tests/stringify.mjs` wrote.
pub fn cases() -> Vec<Case> {
    let text = std::fs::read_to_string(tests().join("stringify.txt")).unwrap();
    let parts = |record: &str| {
        let mut parts = record.splitn(3, '\n').map(str::to_string);
        Case {
            input: parts.next().unwrap(),
            written: parts
                .next()
                .zip(parts.next())
                .map(|(compact, indented)| [compact, indented]),
        }
    };
    text.strip_suffix('\n')
        .unwrap()
        .split("\n\n")
        .map(parts)
        .collect()
}

/// Each fixture with its name.
pub fn fixtures() -> Vec<(String, Vec<u8>)> {
    let mut folders = vec![tests().join("fixtures")];
    let mut files = Vec::new();
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else if !path.ends_with("SOURCES.md") {
                files.push((path.display().to_string(), std::fs::read(&path).unwrap()));
            }
        }
    }
    assert!(files.len() > 30);
    files
}
