// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `cargo run -p xtask` writes `src/schema_table.rs` from the JSON Schema of SPDX.

#![allow(dead_code, reason = "it uses a part of the modules of the library")]

#[path = "../../src/block.rs"]
mod block;
#[path = "../../src/number.rs"]
mod number;
#[path = "../../src/read.rs"]
mod read;
#[path = "../../src/tree.rs"]
mod tree;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use tree::Tree;

// REUSE-IgnoreStart
const HEADER: &str = "\
// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: (MIT OR Apache-2.0) AND Community-Spec-1.0
// SPDX-FileComment: Extracted from the SPDX 3.0.1 JSON Schema, which names no copyright holder.
";
// REUSE-IgnoreEnd

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let schema = std::fs::read(root.join("schema/spdx-json-schema-3.0.1.json")).unwrap();
    let schema = tree::parse(&schema).unwrap();
    let table = render(member(&schema, "$defs").unwrap());
    std::fs::write(root.join("src/schema_table.rs"), table).unwrap();
}

fn render(definitions: &Tree) -> String {
    let mut keys = BTreeSet::new();
    let mut classes = BTreeMap::new();
    for (name, definition) in members(definitions) {
        let Some(class) = name
            .strip_suffix("_props")
            .filter(|class| !class.is_empty())
        else {
            continue;
        };
        let parts = || items(member(definition, "allOf"));
        let mut parents = parts().filter_map(|part| reference(part)?.strip_suffix("_props"));
        classes.insert(class, parents.next());
        assert!(parents.next().is_none(), "{class} has two parents");
        for (key, value) in parts()
            .filter_map(|part| member(part, "properties"))
            .flat_map(members)
        {
            if range(definitions, value).is_some_and(accepts_id) {
                keys.insert(key);
            }
        }
    }
    let keys: String = keys.iter().map(|key| format!("    {key:?},\n")).collect();
    let classes: String = classes
        .iter()
        .map(|row| format!("    {row:?},\n"))
        .collect();
    format!(
        "{HEADER}
//! `cargo run -p xtask` writes this file.

/// The properties whose strings are ids, in order.
pub const REFERENCE_KEYS: &[&str] = &[
{keys}];

/// Each class with its parent, in order.
pub const CLASSES: &[(&str, Option<&str>)] = &[
{classes}];
"
    )
}

fn members(value: &Tree) -> impl Iterator<Item = (&str, &Tree)> {
    let members = match value {
        Tree::Object(members) => &members[..],
        _ => &[],
    };
    members.iter().map(|(key, value)| (utf8(key), value))
}

fn member<'a>(value: &'a Tree, name: &str) -> Option<&'a Tree> {
    members(value)
        .find(|&(key, _)| key == name)
        .map(|(_, value)| value)
}

fn items(value: Option<&Tree>) -> impl Iterator<Item = &Tree> {
    match value {
        Some(Tree::Array(items)) => &items[..],
        _ => &[],
    }
    .iter()
}

fn utf8(text: &[u8]) -> &str {
    std::str::from_utf8(text).unwrap()
}

/// The name of the definition that `value` refers to.
fn reference(value: &Tree) -> Option<&str> {
    match member(value, "$ref")? {
        Tree::Text(text) => utf8(text).strip_prefix("#/$defs/"),
        _ => None,
    }
}

/// The definition of the class whose objects may stand as the value of a property.
fn range<'a>(definitions: &'a Tree, value: &'a Tree) -> Option<&'a Tree> {
    if let Some(name) = reference(value) {
        let definition = member(definitions, name)?;
        return if name.ends_with("_derived") {
            Some(definition)
        } else {
            range(definitions, definition)
        };
    }
    items(member(value, "anyOf"))
        .chain(member(value, "items"))
        .find_map(|part| range(definitions, part))
}

fn accepts_id(range: &Tree) -> bool {
    items(member(range, "anyOf")).any(|part| reference(part) == Some("BlankNodeOrIRI"))
}
