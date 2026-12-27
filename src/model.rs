// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The slow and simple model of a document for the tests: trees of JSON, and walks over all of them.

use std::collections::{BTreeMap, BTreeSet};

use crate::number::write_javascript;
use crate::random::Random;
use crate::read::{Consumer, Event, Parser};
use crate::schema::{is_reference, is_subclass};
use crate::store::string_of;
use crate::write::{array_index, write_string};
use crate::*;

#[derive(Clone, PartialEq, Debug)]
pub enum Tree {
    Object(Vec<(String, Tree)>),
    Array(Vec<Tree>),
    Text(String),
    Number(String),
    Bool(bool),
    Null,
}

pub fn parse(json: &[u8]) -> Result<Tree, ReadError> {
    let mut parser = Parser::new();
    let mut builder = Builder::default();
    parser.push(json, &mut builder)?;
    parser.finish(&mut builder)?;
    Ok(builder.root.expect("a whole JSON text has a value"))
}

impl Tree {
    pub fn json(&self, form: JsonForm, indent: u8) -> String {
        let mut out = Vec::new();
        let line = match indent {
            0 => String::new(),
            _ => "\n".into(),
        };
        self.write(form, &" ".repeat(indent.into()), &line, &mut out);
        String::from_utf8(out).unwrap()
    }

    /// `line` is what stands before a value on this level.
    fn write(&self, form: JsonForm, indent: &str, line: &str, out: &mut Vec<u8>) {
        let inner = format!("{line}{indent}");
        match self {
            Tree::Object(members) if !members.is_empty() => {
                let mut members: Vec<_> = members.iter().collect();
                if form == JsonForm::JavaScript {
                    members.sort_by_key(|(key, _)| array_index(key).unwrap_or(u32::MAX));
                }
                for (place, (key, value)) in members.into_iter().enumerate() {
                    out.push(b"{,"[usize::from(place > 0)]);
                    out.extend_from_slice(inner.as_bytes());
                    write_string(out, key, "");
                    out.extend_from_slice(if indent.is_empty() { b":" } else { b": " });
                    value.write(form, indent, &inner, out);
                }
                out.extend_from_slice(line.as_bytes());
                out.push(b'}');
            }
            Tree::Array(items) if !items.is_empty() => {
                for (place, item) in items.iter().enumerate() {
                    out.push(b"[,"[usize::from(place > 0)]);
                    out.extend_from_slice(inner.as_bytes());
                    item.write(form, indent, &inner, out);
                }
                out.extend_from_slice(line.as_bytes());
                out.push(b']');
            }
            Tree::Object(_) => out.extend_from_slice(b"{}"),
            Tree::Array(_) => out.extend_from_slice(b"[]"),
            Tree::Text(text) => write_string(out, text, ""),
            Tree::Number(text) if form == JsonForm::JavaScript => write_javascript(out, text),
            Tree::Number(text) => out.extend_from_slice(text.as_bytes()),
            Tree::Bool(value) => out.extend_from_slice(value.to_string().as_bytes()),
            Tree::Null => out.extend_from_slice(b"null"),
        }
    }

    pub fn get(&self, key: &str) -> Option<&Tree> {
        let Tree::Object(members) = self else {
            return None;
        };
        members
            .iter()
            .find(|(other, _)| other == key)
            .map(|(_, value)| value)
    }

    pub fn items(&self) -> &[Tree] {
        match self {
            Tree::Array(items) => items,
            one => std::slice::from_ref(one),
        }
    }
}

#[derive(Default)]
struct Builder {
    /// The open objects and arrays, each with the key it belongs to.
    open: Vec<(String, Tree)>,
    key: String,
    root: Option<Tree>,
}

impl Builder {
    fn add(&mut self, key: String, value: Tree) {
        match self.open.last_mut() {
            Some((_, Tree::Object(members))) => members.push((key, value)),
            Some((_, Tree::Array(items))) => items.push(value),
            _ => self.root = Some(value),
        }
    }
}

impl Consumer for Builder {
    fn event(&mut self, event: Event<'_>, _: u64) -> Result<(), ReadError> {
        let key = std::mem::take(&mut self.key);
        match event {
            Event::StartObject => self.open.push((key, Tree::Object(Vec::new()))),
            Event::StartArray => self.open.push((key, Tree::Array(Vec::new()))),
            Event::EndObject | Event::EndArray => {
                let (key, value) = self.open.pop().expect("the parser pairs the brackets");
                self.add(key, value);
            }
            Event::Key(text) => self.key = string_of(text),
            Event::Text(text) => self.add(key, Tree::Text(string_of(text))),
            Event::Number(text) => self.add(key, Tree::Number(text.to_string())),
            Event::Bool(value) => self.add(key, Tree::Bool(value)),
            Event::Null => self.add(key, Tree::Null),
        }
        Ok(())
    }
}

/// Nodes with everything that the answers depend on, and few enough ids that they meet.
pub struct Maker(pub Random);

impl Maker {
    fn pick<'a>(&mut self, from: &[&'a str]) -> &'a str {
        from[self.0.below(from.len())]
    }

    pub fn id(&mut self) -> String {
        const STARTS: &[&str] = &[
            "",
            "urn:",
            "https://e.org/a/",
            "https://E.org/a#",
            "é/",
            "\"\n/",
        ];
        format!("{}{}", self.pick(STARTS), self.0.below(12))
    }

    pub fn value(&mut self, depth: usize) -> String {
        let texts = [
            r#""""#,
            r#""ab\u0000c""#,
            r#""ab/3""#,
            r#""STRASSE straße""#,
            r#""\ud800x""#,
            r#""ΟΔΟΣ""#,
            r#""İK""#,
            r#""true""#,
            r#""00112233445566778899aabbccddeeff""#,
            r#""00112233445566778899aabbccddeeF0""#,
            "null",
            "true",
            "1.0",
            "1.0",
            "-0",
            "12345678901234567890",
            "1e400",
        ];
        match self.0.below(if depth == 0 { 6 } else { 10 }) {
            0..3 => self.pick(&texts).into(),
            3..6 => json_string(&self.id()),
            6..8 => {
                let items: Vec<_> = (0..self.0.below(4))
                    .map(|_| self.value(depth - 1))
                    .collect();
                format!("[{}]", items.join(","))
            }
            _ => self.object(depth - 1),
        }
    }

    pub fn key(&mut self) -> &'static str {
        const KEYS: &[&str] = &[
            "from",
            "to",
            "to",
            "element",
            "createdBy",
            "creationInfo",
            "name",
            "comment",
            "spdxId",
            "@id",
            "type",
            "7",
            "10",
            "x\\ud800",
        ];
        self.pick(KEYS)
    }

    fn class(&mut self) -> &'static str {
        const CLASSES: &[&str] = &[
            r#""Relationship""#,
            r#""LifecycleScopedRelationship""#,
            r#""software_File""#,
            r#""software_Package""#,
            r#""CreationInfo""#,
            r#""x_Unknown""#,
            r#"["software_SoftwareArtifact","software_File"]"#,
            r#"["x_Unknown",3,"Bom","Element"]"#,
        ];
        self.pick(CLASSES)
    }

    pub fn object(&mut self, depth: usize) -> String {
        let mut members = Vec::new();
        if self.0.below(8) > 0 {
            members.push(format!(r#""type":{}"#, self.class()));
        }
        if self.0.below(8) > 0 {
            members.push(format!(r#""spdxId":{}"#, json_string(&self.id())));
        }
        for _ in 0..self.0.below(5) {
            members.push(format!(r#""{}":{}"#, self.key(), self.value(depth)));
        }
        let mut names = BTreeSet::new();
        members.retain(|member| names.insert(member.split_once(':').unwrap().0.to_string()));
        format!("{{{}}}", members.join(","))
    }

    pub fn nodes(&mut self, most: usize) -> Vec<String> {
        (0..self.0.below(most + 1))
            .map(|_| self.object(3))
            .collect()
    }
}

// The model: what the answers have to be, by a walk over trees.

pub fn text(tree: &Tree) -> Option<String> {
    match tree {
        Tree::Text(text) => Some(text.clone()),
        _ => None,
    }
}

pub fn id_of(tree: &Tree) -> Option<String> {
    ["spdxId", "@id"]
        .iter()
        .find_map(|key| text(tree.get(key)?))
}

fn types(tree: &Tree) -> Vec<String> {
    let types = tree.get("type").map(Tree::items).unwrap_or_default();
    types.iter().filter_map(text).collect()
}

/// The references below a value: the name of the key, the id, and how many objects and lists they stand in, where the list that is the value of the property does not count.
fn references(value: &Tree, key: Option<&str>, depth: usize, found: &mut Vec<Reference>) {
    match value {
        Tree::Text(id) => found.extend(key.map(|key| (key.into(), id.clone(), depth > 0))),
        Tree::Array(items) => items.iter().for_each(|item| {
            let is_list = matches!(item, Tree::Array(_));
            references(item, key, depth + usize::from(is_list), found)
        }),
        Tree::Object(members) => {
            found.extend(key.and_then(|key| Some((key.into(), id_of(value)?, true))));
            for (name, value) in members {
                let name = Some(name.as_str());
                references(
                    value,
                    name.filter(|name| is_reference(name)),
                    depth + 1,
                    found,
                );
            }
        }
        _ => {}
    }
}

/// The name of the key, the id, and `Link::is_inside`.
type Reference = (String, String, bool);

/// The links of a node, with `<from>` and `<to>` for the ends of a relationship.
fn links(node: &Tree) -> Vec<Reference> {
    let is_relationship = types(node)
        .iter()
        .any(|name| name.ends_with("Relationship"));
    let Tree::Object(members) = node else {
        panic!()
    };
    let mut found = Vec::new();
    for (name, value) in members {
        let end = format!("<{name}>");
        let name = name.as_str();
        let key = match name {
            "from" | "to" if is_relationship => Some(&*end),
            _ => Some(name).filter(|name| is_reference(name)),
        };
        references(value, key, 0, &mut found);
    }
    found
}

fn values(tree: &Tree, found: &mut Vec<String>) {
    match tree {
        Tree::Object(members) => members.iter().for_each(|(_, value)| values(value, found)),
        Tree::Array(items) => items.iter().for_each(|item| values(item, found)),
        Tree::Text(text) => found.push(text.to_lowercase()),
        Tree::Number(text) => found.push(text.to_lowercase()),
        Tree::Bool(value) => found.push(value.to_string()),
        Tree::Null => {}
    }
}

fn target(target: Target<'_>) -> Result<usize, String> {
    match target {
        Target::Node(node) => Ok(u32::from(node.at()) as usize),
        Target::Unknown(id) => Err(id.to_string()),
    }
}

/// Asks the document everything, and compares with walks over its nodes as trees.
pub fn check(document: &Document, nodes: &[Tree]) {
    assert_eq!(document.len(), nodes.len());
    assert_eq!(document.nodes().len(), nodes.len());
    let numbers: Vec<_> = document.nodes().map(|node| node.at()).collect();
    let mut first = BTreeMap::new();
    let mut owners = BTreeMap::<_, Vec<_>>::new();
    for (tree, &at) in nodes.iter().zip(&numbers) {
        if let Some(id) = id_of(tree) {
            first.entry(id.clone()).or_insert(at);
            owners.entry(id).or_default().push(at);
        }
    }
    let mut referrers = BTreeMap::<_, Vec<_>>::new();
    for (position, (node, tree)) in document.nodes().zip(nodes).enumerate() {
        let at = node.at();
        assert_eq!(document.position(at), Some(position));
        assert_eq!(document.nth(position).unwrap().at(), at);
        assert_eq!(document.node(at).unwrap().at(), at);
        assert_eq!(node.id().map(|id| id.to_string()), id_of(tree));
        assert_eq!(node.object().to_string(), tree.json(JsonForm::Source, 0));
        for (key, value) in node.object().iter() {
            let found = node.object().get(key).unwrap();
            assert_eq!(found.to_string(), value.to_string());
            if let Value::Text(text) = value {
                let found: Vec<_> = text.nodes().map(|node| node.at()).collect();
                let expected = owners.get(&text.to_string()).cloned();
                assert_eq!(found, expected.unwrap_or_default());
            }
        }
        let named = |link: &Link<'_>| match link.key {
            LinkKey::From => "<from>".into(),
            LinkKey::To => "<to>".into(),
            LinkKey::Property(key) => document.key_name(key).unwrap().to_string(),
        };
        let found: Vec<_> = node
            .links()
            .map(|link| (named(&link), target(link.to), link.is_inside))
            .collect();
        let expected: Vec<_> = links(tree)
            .into_iter()
            .map(|(key, id, is_inside)| {
                let to = first.get(&id).map(|&at| u32::from(at) as usize);
                (key, to.ok_or(id), is_inside)
            })
            .collect();
        assert_eq!(found, expected);
        if let Some(relationship) = node.relationship() {
            let ends = |name: &str| -> Vec<_> {
                let ends = expected.iter().filter(|(key, ..)| key == name);
                ends.map(|(_, to, _)| to.clone()).collect()
            };
            assert_eq!(
                relationship.from().map(target).collect::<Vec<_>>(),
                ends("<from>")
            );
            assert_eq!(
                relationship.to().map(target).collect::<Vec<_>>(),
                ends("<to>")
            );
        }
        for (key, to, is_inside) in expected {
            if let Ok(to) = to {
                referrers.entry(to).or_default().push((key, at, is_inside));
            }
        }
        for class in [
            "Element",
            "Relationship",
            "software_SoftwareArtifact",
            "x_Unknown",
        ] {
            let expected = types(tree).iter().any(|name| is_subclass(name, class));
            assert_eq!(node.is(class), expected);
        }
        let named = |link: Link<'_>| (named(&link), link.from.at());
        let found: Vec<_> = node.referrers().map(named).collect();
        // Referrers come sorted by node, and all links to a node come from nodes that are compared here.
        referrers.entry(u32::from(at) as usize).or_default();
        assert!(found.is_sorted_by_key(|(_, from)| *from));
    }
    for (to, expected) in referrers {
        let node = document.node(NodeId::from(to as u32)).unwrap();
        let mut found: Vec<_> = node
            .referrers()
            .map(|link| {
                assert_eq!(target(link.to), Ok(to));
                let key = match link.key {
                    LinkKey::From => "<from>",
                    LinkKey::To => "<to>",
                    LinkKey::Property(key) => document.key_name(key).unwrap(),
                };
                (key.to_string(), link.from.at(), link.is_inside)
            })
            .collect();
        found.sort_by_key(|(_, from, _)| *from);
        assert_eq!(found, expected);
    }
    for step in [1, 3] {
        let asked: Vec<_> = numbers.iter().copied().step_by(step).collect();
        let named = |link: Link<'_>| (link.from.at(), link.key, target(link.to));
        let found: Vec<_> = document
            .links_to(asked.iter().copied())
            .map(named)
            .collect();
        let all = document.nodes().flat_map(|node| node.links()).map(named);
        let is_asked = |to: usize| asked.contains(&NodeId::from(to as u32));
        let expected = all.filter(|(.., to)| to.as_ref().is_ok_and(|&to| is_asked(to)));
        assert_eq!(found, expected.collect::<Vec<_>>());
    }
    for (id, expected) in &owners {
        let found: Vec<_> = document.all(id).map(|node| node.at()).collect();
        assert_eq!(&found, expected);
        assert_eq!(document.get(id).unwrap().at(), expected[0]);
    }
    assert!(document.get("no such id").is_none());
    for class in ["Element", "software_File", "x_Unknown"] {
        let found: Vec<_> = document.of_class(class).map(|node| node.at()).collect();
        let nodes = document.nodes().filter(|node| node.is(class));
        assert_eq!(found, nodes.map(|node| node.at()).collect::<Vec<_>>());
    }
    let values: Vec<_> = nodes
        .iter()
        .map(|tree| {
            let mut found = Vec::new();
            values(tree, &mut found);
            found
        })
        .collect();
    for needle in [
        "",
        "a",
        "E",
        "/3",
        "org/A/1",
        "a#1",
        "É/",
        "b\0C",
        "\0",
        "tRue",
        "1.0",
        "Straße",
        "οδος",
        "σ",
        "i\u{307}",
        "k",
        "https://spdx.org/",
        "zzz",
    ] {
        let lower = needle.to_lowercase();
        let hits = document.find(needle);
        let found: Vec<_> = hits
            .nodes(document)
            .unwrap()
            .map(|node| node.at())
            .collect();
        let is_hit = |values: &Vec<String>| {
            needle.is_empty() || values.iter().any(|text| text.contains(&lower))
        };
        let expected = values
            .iter()
            .zip(&numbers)
            .filter(|(values, _)| is_hit(values));
        let expected: Vec<_> = expected.map(|(_, &at)| at).collect();
        assert_eq!(found, expected, "{needle:?} in {document:?}: {nodes:?}");
        // In the wrong order, twice, and also nodes that are removed or unknown.
        let end = numbers.last().map_or(0, |&at| u32::from(at)) + 3;
        let some = (0..end).rev().filter(|at| at % 2 == 0).map(NodeId::from);
        let hits_in = document.find_in(needle, some.clone().chain(some));
        let found = hits_in.nodes(document).unwrap().map(|node| node.at());
        let expected = expected.into_iter().filter(|&at| u32::from(at) % 2 == 0);
        assert!(found.eq(expected), "{needle:?} in {document:?}: {nodes:?}");
        let texts = document.nodes().flat_map(|node| node.object().iter());
        for text in texts.filter_map(|(_, value)| value.as_text()) {
            let expected = text.to_string().to_lowercase().contains(&lower);
            assert_eq!(hits.contains(document, text.id()).unwrap(), expected);
            assert_eq!(hits_in.contains(document, text.id()).unwrap(), expected);
            assert_eq!(document.text(text.id()).unwrap(), text);
        }
        for hits in [&hits, &hits_in] {
            assert!(!hits.contains(document, 0x1fff_ffff.into()).unwrap());
        }
    }
}

pub fn nodes_of(json: &[u8]) -> Vec<Tree> {
    let whole = parse(json).unwrap();
    match whole.get("@graph") {
        Some(graph) => match graph {
            Tree::Array(nodes) => nodes.clone(),
            _ => panic!(),
        },
        None => vec![whole],
    }
}
