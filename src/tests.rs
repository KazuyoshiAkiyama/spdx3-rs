// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The public API against a slow and simple model: trees of JSON, and walks over all of them.

use std::collections::BTreeMap;

use crate::cases::{cases, fixtures};
use crate::limits::{DEPTH, VALUES};
use crate::random::Random;
use crate::schema::{is_reference, is_subclass};
use crate::tree::{Tree, parse};
use crate::*;

fn write(document: &Document, form: JsonForm, indent: u8) -> String {
    let mut out = Vec::new();
    let options = WriteOptions::default().form(form).indent(indent);
    document.write_json(&options, &mut out).unwrap();
    String::from_utf8(out).unwrap()
}

fn source(document: &Document) -> String {
    write(document, JsonForm::Source, 0)
}

fn read(json: &str) -> Document {
    Document::from_slice(json.as_bytes()).unwrap_or_else(|error| panic!("{error}: {json}"))
}

/// A document with nodes and nothing else.
fn graph(nodes: &[impl AsRef<str>]) -> Document {
    let nodes: Vec<_> = nodes.iter().map(AsRef::as_ref).collect();
    read(&format!(r#"{{"@graph":[{}]}}"#, nodes.join(",")))
}

/// The fixtures that are documents.
fn documents() -> Vec<(String, Vec<u8>, Document)> {
    let documents: Vec<_> = fixtures()
        .into_iter()
        .filter_map(|(name, bytes)| {
            let document = Document::from_slice(&bytes).ok()?;
            Some((name, bytes, document))
        })
        .collect();
    assert!(documents.len() > 25);
    documents
}

/// Nodes with everything that the answers depend on, and few enough ids that they meet.
struct Maker(Random);

impl Maker {
    fn pick<'a>(&mut self, from: &[&'a str]) -> &'a str {
        from[self.0.below(from.len())]
    }

    fn id(&mut self) -> String {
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

    fn value(&mut self, depth: usize) -> String {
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

    fn key(&mut self) -> &'static str {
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

    fn object(&mut self, depth: usize) -> String {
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
        format!("{{{}}}", members.join(","))
    }

    fn nodes(&mut self, most: usize) -> Vec<String> {
        (0..self.0.below(most + 1))
            .map(|_| self.object(3))
            .collect()
    }
}

// The model: what the answers have to be, by a walk over trees.

fn text(tree: &Tree) -> Option<String> {
    match tree {
        // Lone halves stay different from each other this way.
        Tree::Text(text) => Some(match std::str::from_utf8(text) {
            Ok(text) => text.into(),
            Err(_) => format!("not UTF-8: {}", text.escape_ascii()),
        }),
        _ => None,
    }
}

fn id_of(tree: &Tree) -> Option<String> {
    ["spdxId", "@id"]
        .iter()
        .find_map(|key| text(tree.get(key)?))
}

fn types(tree: &Tree) -> Vec<String> {
    let types = tree.get("type").map(Tree::items).unwrap_or_default();
    types.iter().filter_map(text).collect()
}

/// The references below a value: the name of the key and the id.
fn references(value: &Tree, key: Option<&str>, found: &mut Vec<(String, String)>) {
    match value {
        Tree::Text(_) => found.extend(key.map(|key| (key.into(), text(value).unwrap()))),
        Tree::Array(items) => items.iter().for_each(|item| references(item, key, found)),
        Tree::Object(members) => {
            found.extend(key.and_then(|key| Some((key.into(), id_of(value)?))));
            for (name, value) in members {
                let name = std::str::from_utf8(name).ok();
                references(value, name.filter(|name| is_reference(name)), found);
            }
        }
        _ => {}
    }
}

/// The links of a node, with `<from>` and `<to>` for the ends of a relationship.
fn links(node: &Tree) -> Vec<(String, String)> {
    let is_relationship = types(node)
        .iter()
        .any(|name| name.ends_with("Relationship"));
    let Tree::Object(members) = node else {
        panic!()
    };
    let mut found = Vec::new();
    for (name, value) in members {
        let name = std::str::from_utf8(name).unwrap_or_default();
        let end = format!("<{name}>");
        let key = match name {
            "from" | "to" if is_relationship => Some(&*end),
            _ => Some(name).filter(|name| is_reference(name)),
        };
        references(value, key, &mut found);
    }
    found
}

fn values(tree: &Tree, found: &mut Vec<String>) {
    match tree {
        Tree::Object(members) => members.iter().for_each(|(_, value)| values(value, found)),
        Tree::Array(items) => items.iter().for_each(|item| values(item, found)),
        Tree::Text(text) => found.push(String::from_utf8_lossy(text).to_lowercase()),
        Tree::Number(text) => found.push(text.to_lowercase()),
        Tree::Bool(value) => found.push(value.to_string()),
        Tree::Null => {}
    }
}

fn shown(text: Text<'_>) -> String {
    match text.to_str() {
        Some(text) => text.into_owned(),
        None => {
            let json = Value::Text(text).to_string();
            super::tests::text(&parse(json.as_bytes()).unwrap()).unwrap()
        }
    }
}

fn target(target: Target<'_>) -> Result<usize, String> {
    match target {
        Target::Node(node) => Ok(u32::from(node.at()) as usize),
        Target::Unknown(id) => Err(shown(id)),
    }
}

/// Asks the document everything, and compares with walks over its nodes as trees.
fn check(document: &Document, nodes: &[Tree]) {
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
        assert_eq!(node.id().map(shown), id_of(tree));
        assert_eq!(node.object().to_string(), tree.json(JsonForm::Source, 0));
        // A key with a lone half has no `str` to ask with.
        let members = node.object().iter();
        for (key, value) in members.filter(|(key, _)| !key.contains('\u{fffd}')) {
            let found = node.object().get(key).unwrap();
            assert_eq!(found.to_string(), value.to_string());
        }
        let named = |link: &Link<'_>| match link.key {
            LinkKey::From => "<from>".into(),
            LinkKey::To => "<to>".into(),
            LinkKey::Property(key) => document.key_name(key).unwrap().to_string(),
        };
        let found: Vec<_> = node
            .links()
            .map(|link| (named(&link), target(link.to)))
            .collect();
        let expected: Vec<_> = links(tree)
            .into_iter()
            .map(|(key, id)| {
                let to = first.get(&id).map(|&at| u32::from(at) as usize);
                (key, to.ok_or(id))
            })
            .collect();
        assert_eq!(found, expected);
        if let Some(relationship) = node.relationship() {
            let ends = |name: &str| -> Vec<_> {
                let ends = expected.iter().filter(|(key, _)| key == name);
                ends.map(|(_, to)| to.clone()).collect()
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
        for (key, to) in expected {
            if let Ok(to) = to {
                referrers.entry(to).or_default().push((key, at));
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
                (key.to_string(), link.from.at())
            })
            .collect();
        found.sort_by_key(|(_, from)| *from);
        assert_eq!(found, expected);
    }
    for (id, expected) in &owners {
        if !id.starts_with("not UTF-8") {
            let found: Vec<_> = document.all(id).map(|node| node.at()).collect();
            assert_eq!(&found, expected);
            assert_eq!(document.get(id).unwrap().at(), expected[0]);
        }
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
        assert_eq!(found, expected, "{needle:?} in {}", source(document));
        for id in document.nodes().filter_map(|node| node.id()) {
            let expected = id.to_string().to_lowercase().contains(&lower);
            assert_eq!(hits.contains(document, id.id()).unwrap(), expected);
            assert_eq!(document.text(id.id()).unwrap(), id);
        }
    }
}

/// The nodes of a JSON text, with only the last value of a repeated key.
fn nodes_of(json: &[u8]) -> Vec<Tree> {
    let whole = parse(json).unwrap();
    let whole = parse(whole.json(JsonForm::Source, 0).as_bytes()).unwrap();
    match whole.get("@graph") {
        Some(graph) => match graph {
            Tree::Array(nodes) => nodes.clone(),
            _ => panic!(),
        },
        None => vec![whole],
    }
}

#[test]
fn what_is_read_is_written() {
    for (name, bytes, document) in documents() {
        let tree = parse(&bytes).unwrap();
        for (form, indent) in [
            (JsonForm::Source, 0),
            (JsonForm::Source, 3),
            (JsonForm::JavaScript, 0),
            (JsonForm::JavaScript, 2),
        ] {
            assert_eq!(
                write(&document, form, indent),
                tree.json(form, indent),
                "{name}"
            );
        }
        let mut pieces = document.clone().into_json_pieces(&WriteOptions::default());
        let mut out = Vec::new();
        while pieces.next(&mut out, 500) {}
        assert!(!pieces.next(&mut out, 500));
        assert_eq!(String::from_utf8(out).unwrap(), source(&document), "{name}");
    }
}

/// Each case stands in a node, in the root, and as the root.
#[test]
fn the_javascript_form_is_that_of_json_stringify_everywhere() {
    for case in cases().iter().filter(|case| case.written.is_some()) {
        let value = &case.input;
        for json in [
            format!(r#"{{"9":{value},"@graph":[{{"a":{value},"3":[{value}]}},{{"a":1}}],"0":1}}"#),
            format!(r#"{{"type":{value},"3":{{"b":{value}}}}}"#),
        ] {
            let expected = parse(json.as_bytes()).unwrap();
            for form in [JsonForm::Source, JsonForm::JavaScript] {
                assert_eq!(
                    write(&read(&json), form, 2),
                    expected.json(form, 2),
                    "{json}"
                );
            }
        }
    }
}

#[test]
fn a_document_in_pieces_is_the_same_document() {
    for (name, bytes, document) in documents() {
        let mut reader = Reader::new();
        for piece in bytes.chunks(7) {
            reader.push(piece).unwrap();
        }
        let in_pieces = reader.finish().unwrap();
        assert_eq!(source(&in_pieces), source(&document), "{name}");
        assert_eq!(in_pieces.report(), document.report(), "{name}");
        assert_eq!(in_pieces.to_image(), document.to_image(), "{name}");
    }
}

#[test]
fn answers_are_those_of_a_walk() {
    for (_, bytes, document) in documents() {
        check(&document, &nodes_of(&bytes));
    }
    let mut maker = Maker(Random(20));
    for _ in 0..600 {
        let document = graph(&maker.nodes(12));
        check(&document, &nodes_of(source(&document).as_bytes()));
    }
}

#[test]
fn a_root_without_a_graph_is_the_node() {
    let json = r#"{"@context":"https://example.org","type":"Person","spdxId":"urn:a"}"#;
    let mut document = read(json);
    assert_eq!((document.len(), document.root_json()), (1, None));
    assert!(document.get("urn:a").unwrap().is("Agent"));
    assert_eq!(source(&document), json);
    assert!(!document.report().standard_context);
    assert_eq!(
        document.context_json().as_deref(),
        Some(r#""https://example.org""#)
    );

    let ann = document.get("urn:a").unwrap().at();
    // What is refused would have no nodes, or could not be read again.
    for change in [
        Change::new().append("{}").clone(),
        Change::new().remove(ann).clone(),
        Change::new().unset(ann, "type").clone(),
        Change::new().replace(ann, r#"{"name":"x"}"#).clone(),
        Change::new().set(ann, "@graph", "[]").clone(),
    ] {
        let error = document.apply(change).unwrap_err();
        assert!(matches!(error, EditError::NoGraph { operation: 0 }));
    }
    let mut change = Change::new();
    change
        .root(r#"{"x":[1],"@graph":[]}"#)
        .unset(ann, "@context")
        .append("{}");
    let mut undo = document.apply(change).unwrap();
    assert_eq!(document.root_json(), Some(r#"{"x":[1],"@graph":[]}"#));
    assert_eq!(
        source(&document),
        r#"{"x":[1],"@graph":[{"type":"Person","spdxId":"urn:a"},{}]}"#
    );
    document.revert(&mut undo).unwrap();
    assert_eq!(source(&document), json);
}

#[test]
fn what_is_no_document_is_an_error() {
    let error = |json: &str| Document::from_slice(json.as_bytes()).unwrap_err();
    for (json, expected) in [
        ("[]", ReadError::RootNotObject),
        ("3", ReadError::RootNotObject),
        ("{}", ReadError::NoGraphOrType),
        (r#"{"name":"x"}"#, ReadError::NoGraphOrType),
        (r#"{"@graph":{}}"#, ReadError::GraphNotArray),
        (r#"{"@graph":null}"#, ReadError::GraphNotArray),
        (
            r#"{"@graph":[{},{},"x"]}"#,
            ReadError::NodeNotObject { position: 2 },
        ),
        (
            r#"{"@graph":[{},[{}]]}"#,
            ReadError::NodeNotObject { position: 1 },
        ),
        (r#"{"@graph":[],"@graph":[]}"#, ReadError::RepeatedRootKey),
        (
            r#"{"a":{"a":1},"@graph":[],"a":1}"#,
            ReadError::RepeatedRootKey,
        ),
        (r#"{"@graph":[]"#, ReadError::Syntax { offset: 12 }),
        (r#"{"@graph":[]}}"#, ReadError::Syntax { offset: 13 }),
    ] {
        assert_eq!(error(json), expected, "{json}");
    }
    let mut reader = Reader::new().max_bytes(5);
    reader.push(b"{\"a\":").unwrap();
    assert_eq!(
        reader.push(b"1").unwrap_err(),
        ReadError::TooLarge(Limit::InputBytes)
    );
    assert_eq!(reader.push(b"1"), Err(ReadError::Failed));
    assert_eq!(reader.finish().unwrap_err(), ReadError::Failed);
    struct Broken;
    impl std::io::Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::ConnectionReset.into())
        }
    }
    assert!(matches!(Document::read(Broken), Err(ReadError::Io(_))));
}

#[test]
fn the_report_tells_what_was_lost() {
    let json = b"{\"@context\":\"https://spdx.org/rdf/3.0.1/spdx-context.jsonld\",\"@graph\":[\
        {\"a\":1,\"b\":{\"c\":1,\"c\":[2,{\"d\":0,\"d\":0,\"d\":3}]},\"a\":\"\xff\"},{\"x\":1e400}]}";
    let document = Document::from_slice(json).unwrap();
    let report = document.report();
    assert_eq!((report.repeated_keys, report.inexact_numbers), (4, 1));
    assert!(report.replaced_utf8 && report.standard_context);
    let first = document.nth(0).unwrap().object();
    assert_eq!(
        first.to_string(),
        "{\"a\":\"\u{fffd}\",\"b\":{\"c\":[2,{\"d\":3}]}}"
    );
    let context = r#"["https://spdx.org/rdf/3.0.1/spdx-context.jsonld",{"p":"urn:x"}]"#;
    let document = read(&format!(r#"{{"@graph":[],"@context":{context}}}"#));
    assert!(!document.report().standard_context);
    assert_eq!(document.context_json().as_deref(), Some(context));
    assert!(Document::new().report().standard_context);
    assert!(Document::new().is_empty());
}

#[test]
fn the_class_is_the_most_telling_type() {
    for (types, expected) in [
        (r#""Person""#, Some("Person")),
        (
            r#"["Element","Artifact","software_File"]"#,
            Some("software_File"),
        ),
        (r#"["x_New","Element"]"#, Some("Element")),
        (r#"["x_New","x_Other"]"#, Some("x_New")),
        ("[]", None),
        ("3", None),
    ] {
        let document = graph(&[format!(r#"{{"type":{types}}}"#)]);
        let class = document.nth(0).unwrap().class();
        assert_eq!(class.map(|class| class.to_string()).as_deref(), expected);
    }
}

#[test]
fn texts_compare_by_content() {
    let document =
        graph(&[r#"{"spdxId":"a/b","name":"a/b","comment":"a/c","x":"a","y":"\ud800"}"#]);
    let object = document.nth(0).unwrap().object();
    let [id, name, comment, x, y] =
        ["spdxId", "name", "comment", "x", "y"].map(|key| object.text(key).unwrap());
    assert!(id == name && name < comment && x < id && id == "a/b" && id != "a/" && x < y);
    let set = std::collections::HashSet::from([id, name, comment]);
    assert_eq!(set.len(), 2);
    assert_eq!(
        (y.to_str(), y.as_parts(), &*y.to_string_lossy()),
        (None, None, "\u{fffd}\u{fffd}\u{fffd}")
    );
}

// Edits.

/// The nodes that the document should have, by number.
type Model = Vec<Option<Tree>>;

fn members(model: &mut Model, at: usize) -> &mut Vec<(Vec<u8>, Tree)> {
    match &mut model[at] {
        Some(Tree::Object(members)) => members,
        _ => panic!(),
    }
}

/// Gives the ids under id keys their new names.
fn rename(tree: &mut Tree, is_id: bool, old: &str, new: &str) {
    match tree {
        Tree::Text(_) if is_id && text(tree).as_deref() == Some(old) => {
            *tree = Tree::Text(new.into())
        }
        Tree::Array(items) => items
            .iter_mut()
            .for_each(|item| rename(item, is_id, old, new)),
        Tree::Object(members) => {
            for (key, value) in members {
                let key = String::from_utf8_lossy(key);
                rename(
                    value,
                    is_reference(&key) || ["spdxId", "@id"].contains(&&*key),
                    old,
                    new,
                );
            }
        }
        _ => {}
    }
}

/// Adds one random operation to the change, and makes it in the model.
fn operate(maker: &mut Maker, model: &mut Model, change: &mut Change) {
    let there: Vec<_> = (0..model.len()).filter(|&at| model[at].is_some()).collect();
    let tree = |json: &str| {
        let tree = parse(json.as_bytes()).unwrap();
        parse(tree.json(JsonForm::Source, 0).as_bytes()).unwrap()
    };
    if there.is_empty() || maker.0.below(6) == 0 {
        let json = maker.object(3);
        change.append(&json);
        return model.push(Some(tree(&json)));
    }
    let at = there[maker.0.below(there.len())];
    let node = NodeId::from(at as u32);
    // As JSON writes it, and as it is.
    let key = maker.key().replace("\\ud800", "");
    let place = members(model, at)
        .iter()
        .position(|(other, _)| other == key.as_bytes());
    match maker.0.below(8) {
        0..2 => {
            let json = maker.value(3);
            change.set(node, &key, &json);
            match place {
                Some(place) => members(model, at)[place].1 = tree(&json),
                None => members(model, at).push((key.into(), tree(&json))),
            }
        }
        2 => {
            change.unset(node, &key);
            members(model, at).retain(|(other, _)| other != key.as_bytes());
        }
        3..5 => {
            let json = maker.value(2);
            change.insert(node, &key, &json);
            match place {
                None => members(model, at).push((key.into(), Tree::Array(vec![tree(&json)]))),
                Some(place) => {
                    let value = &mut members(model, at)[place].1;
                    let mut items = value.items().to_vec();
                    items.push(tree(&json));
                    *value = Tree::Array(items);
                }
            }
        }
        5 => {
            let json = maker.object(3);
            change.replace(node, &json);
            model[at] = Some(tree(&json));
        }
        6 => {
            change.remove(node);
            model[at] = None;
        }
        _ => {
            let new = maker.id();
            change.rename(node, &new);
            match id_of(model[at].as_ref().unwrap()) {
                Some(old) => {
                    let nodes = model.iter_mut().flatten();
                    nodes.for_each(|node| rename(node, false, &old, &new));
                }
                None => {
                    let members = members(model, at);
                    let new = Tree::Text(new.into());
                    match members.iter_mut().find(|(key, _)| key == b"spdxId") {
                        Some((_, value)) => *value = new,
                        None => members.push((b"spdxId".into(), new)),
                    }
                }
            }
        }
    }
}

/// The document is what the model says, and answers as a fresh one that reads its output.
fn check_edited(document: &Document, model: &Model) {
    let nodes: Vec<_> = model.iter().flatten().cloned().collect();
    check(document, &nodes);
    let json = source(document);
    let fresh = read(&json);
    check(&fresh, &nodes);
    assert_eq!(source(&fresh), json);
    assert_eq!(
        source(&Document::from_image(&document.to_image()).unwrap()),
        json
    );
}

#[test]
fn an_edited_document_equals_a_fresh_read_of_its_output() {
    let mut maker = Maker(Random(21));
    for round in 0..150 {
        let mut document = graph(&maker.nodes(8));
        let nodes = nodes_of(source(&document).as_bytes());
        let mut states: Vec<Model> = vec![nodes.into_iter().map(Some).collect()];
        let mut history = Vec::new();
        for _ in 0..8 {
            let mut model = states.last().unwrap().clone();
            let mut change = Change::new();
            for _ in 0..1 + maker.0.below(4) {
                operate(&mut maker, &mut model, &mut change);
            }
            history.push(document.apply(change).unwrap());
            check_edited(&document, &model);
            states.push(model);
        }
        let revision = document.revision();
        // Some way back, all the way forward, and all the way back.
        let back = maker.0.below(9);
        for at in (back..8).rev() {
            document.revert(&mut history[at]).unwrap();
            check_edited(&document, &states[at]);
        }
        for at in back..8 {
            document.revert(&mut history[at]).unwrap();
            check_edited(&document, &states[at + 1]);
        }
        assert_eq!(document.revision(), revision);
        if round % 2 == 0 {
            for at in (0..8).rev() {
                document.revert(&mut history[at]).unwrap();
                check_edited(&document, &states[at]);
            }
            // Another way forward from here.
            let mut model = states[0].clone();
            model.resize(document.next_number(), None);
            let mut change = Change::new();
            operate(&mut maker, &mut model, &mut change);
            document.apply(change).unwrap();
            check_edited(&document, &model);
        }
    }
}

impl Document {
    /// The number that the next node gets.
    fn next_number(&self) -> usize {
        let mut clone = self.clone();
        let undo = clone.apply(Change::new().append("{}").clone()).unwrap();
        u32::from(undo.changed()[0]) as usize
    }
}

#[test]
fn a_change_is_made_whole_or_not_at_all() {
    let json = r#"{"@graph":[{"spdxId":"a","to":["a"]},{"spdxId":"b"}]}"#;
    let mut document = read(json);
    let [a, b] = [0, 1].map(|position| document.nth(position).unwrap().at());
    let start = || {
        let mut change = Change::new();
        change
            .set(a, "x", "1")
            .append("{}")
            .remove(b)
            .rename(a, "c");
        change.root(r#"{"@graph":[],"y":1}"#);
        change
    };
    type Add = fn(&mut Change, NodeId, NodeId);
    let cases: [(Add, &str); 10] = [
        (
            |change, a, _| _ = change.set(a, "x", "{"),
            "operation 5: not JSON at byte 1",
        ),
        (
            |change, a, _| _ = change.set(a, "x", ""),
            "operation 5: not JSON at byte 0",
        ),
        (
            |change, a, _| _ = change.insert(a, "x", "1 2"),
            "operation 5: not JSON at byte 2",
        ),
        (
            |change, _, b| _ = change.set(b, "x", "1"),
            "operation 5: there is no node 1",
        ),
        (
            |change, _, _| _ = change.remove(NodeId::from(9)),
            "operation 5: there is no node 9",
        ),
        (
            |change, _, _| _ = change.append("[]"),
            "operation 5: the JSON value is not an object",
        ),
        (
            |change, a, _| _ = change.replace(a, "1"),
            "operation 5: the JSON value is not an object",
        ),
        (
            |change, _, _| _ = change.root("[]"),
            "operation 5: the JSON value is not an object",
        ),
        (
            |change, _, _| _ = change.root(r#"{"type":1}"#),
            "operation 5: the root has no empty @graph",
        ),
        (
            |change, _, _| _ = change.root(r#"{"@graph":[{}]}"#),
            "operation 5: the root has no empty @graph",
        ),
    ];
    let (revision, sizes) = (document.revision(), document.sizes());
    for (add, expected) in cases {
        let mut change = start();
        add(&mut change, a, b);
        assert_eq!(document.apply(change).unwrap_err().to_string(), expected);
        assert_eq!(
            (source(&document).as_str(), document.revision()),
            (json, revision)
        );
        assert_eq!((document.len(), document.nth(1).unwrap().at()), (2, b));
        assert_eq!(document.sizes(), sizes, "it frees what it brought");
        assert!(document.get("c").is_none() && document.get("a").is_some());
    }
    let undo = document.apply(start()).unwrap();
    let appended = document.nth(1).unwrap().at();
    assert_eq!(undo.changed(), [a, appended, b, a]);
    assert_eq!(
        source(&document),
        r#"{"@graph":[{"spdxId":"c","to":["c"],"x":1},{}],"y":1}"#
    );
}

/// A value that is nested as deep as a document allows can be written into one and read again.
#[test]
fn an_edit_cannot_nest_deeper_than_the_reader_allows() {
    let mut document = graph(&["{}"]);
    let node = document.nth(0).unwrap().at();
    let nested = |depth| ["[".repeat(depth), "]".repeat(depth)].concat();
    for (most, edit) in [
        (
            DEPTH - 3,
            (|change, at, json| _ = change.set(at, "x", json)) as fn(&mut Change, NodeId, &str),
        ),
        (DEPTH - 4, |change, at, json| {
            _ = change.insert(at, "y", json)
        }),
    ] {
        let mut change = Change::new();
        edit(&mut change, node, &nested(most + 1));
        assert!(matches!(
            document.apply(change),
            Err(EditError::Json {
                error: ReadError::TooDeep { .. },
                ..
            })
        ));
        let mut change = Change::new();
        edit(&mut change, node, &nested(most));
        document.apply(change).unwrap();
        read(&source(&document));
    }
}

/// An insert makes an array of an object, and a new root goes around it. Both put it deeper.
#[test]
fn a_value_that_moves_deeper_stays_within_the_limit() {
    let object = |levels| [r#"{"a":"#.repeat(levels), "1".into(), "}".repeat(levels)].concat();
    // The levels around the object after the change.
    type Edit = fn(&mut Change, NodeId);
    let insert: Edit = |change, at| _ = change.insert(at, "x", "1");
    let new_root: Edit = |change, _| _ = change.root(r#"{"@graph":[]}"#);
    for (edit, has_graph, around) in [(insert, true, 4), (insert, false, 2), (new_root, false, 3)] {
        for (levels, is_right) in [(DEPTH - around, true), (DEPTH - around + 1, false)] {
            let node = format!(r#"{{"type":"Person","x":{}}}"#, object(levels));
            let mut document = if has_graph {
                graph(&[node])
            } else {
                read(&node)
            };
            let json = source(&document);
            let mut change = Change::new();
            edit(&mut change, document.nth(0).unwrap().at());
            match document.apply(change) {
                Ok(_) => assert!(is_right),
                Err(EditError::Json { error, .. }) => {
                    assert!(!is_right && matches!(error, ReadError::TooDeep { .. }));
                    assert_eq!(source(&document), json);
                }
                Err(error) => panic!("{error}"),
            }
            read(&source(&document));
            document.to_image();
        }
    }
}

#[test]
fn what_an_image_cannot_hold_is_an_error_of_the_edit() {
    let mut document = graph(&["{}"]);
    let append = || Change::new().append(r#"{"a":[1,null]}"#).clone();
    // An object and an array count as two values each.
    document.cells = VALUES - 6;
    document.apply(append()).unwrap();
    for (cells, refused) in [(VALUES - 5, true), (VALUES - 6, false)] {
        document.cells = cells;
        let is_refused = match document.apply(append()) {
            Err(EditError::Json { error, .. }) => error == ReadError::TooLarge(Limit::Values),
            _ => false,
        };
        assert_eq!(is_refused, refused);
        document.to_image();
    }
}

#[test]
fn an_undo_or_hits_for_another_state_are_refused() {
    let mut document = graph(&[r#"{"name":"a"}"#]);
    let append = || Change::new().append(r#"{"name":"b"}"#).clone();
    let hits = document.find("a");
    let mut first = document.apply(append()).unwrap();
    assert!(hits.nodes(&document).is_err());
    let mut second = document.apply(append()).unwrap();
    assert!(matches!(
        document.revert(&mut first),
        Err(EditError::WrongRevision)
    ));
    let mut clone = document.clone();
    assert_eq!(clone.revision(), document.revision());
    assert!(clone.revert(&mut second).is_err());
    clone.apply(append()).unwrap();
    assert_eq!((clone.len(), document.len()), (4, 3));
    document.revert(&mut second).unwrap();
    document.revert(&mut first).unwrap();
    assert_eq!(hits.nodes(&document).unwrap().count(), 1);
    assert!(hits.nodes(&graph(&[r#"{"name":"a"}"#])).is_err());
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn a_document_can_be_shared_between_threads() {
    let nodes: Vec<_> = (0..500)
        .map(|n| format!(r#"{{"spdxId":"urn:{n}","to":["urn:{}"]}}"#, n / 2))
        .collect();
    let document = graph(&nodes);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                assert_eq!(
                    document.find("urn:49").nodes(&document).unwrap().count(),
                    13
                );
                assert_eq!(document.get("urn:7").unwrap().referrers().count(), 2);
            });
        }
    });
    fn is_send<T: Send + Sync>() {}
    is_send::<(Reader, Change, Undo, Hits, JsonPieces, ReadError, EditError)>();
}

// Images.

#[test]
fn an_image_gives_the_same_document() {
    for (name, bytes, document) in documents() {
        let image = document.to_image();
        let copy = Document::from_image(&image).unwrap();
        assert_eq!(source(&copy), source(&document), "{name}");
        assert_eq!(copy.report(), document.report(), "{name}");
        assert_eq!(copy.root_json(), document.root_json(), "{name}");
        assert_eq!(copy.to_image(), image, "{name}");
        check(&copy, &nodes_of(&bytes));
    }
}

/// Uses all tables of a document that a damaged image gave.
fn use_all(mut document: Document) {
    let json = source(&document);
    write(&document, JsonForm::JavaScript, 1);
    for node in document.nodes() {
        node.id();
        node.class();
        node.links().for_each(drop);
        node.referrers().for_each(drop);
        node.object().iter().for_each(drop);
    }
    document.of_class("Element").for_each(drop);
    document
        .find("a/B")
        .nodes(&document)
        .unwrap()
        .for_each(drop);
    if let Some(node) = document.nth(0).map(|node| node.at()) {
        let mut change = Change::new();
        change.rename(node, "x").insert(node, "to", "\"x\"");
        document.apply(change).unwrap();
        source(&document);
    }
    Document::from_image(&document.to_image()).unwrap();
    read(&json);
}

#[test]
fn a_damaged_image_is_an_error_or_a_document_that_works() {
    let mut random = Random(22);
    let mut maker = Maker(Random(23));
    let mut works = 0;
    let mut errors = 0;
    for round in 0..6_000 {
        let nodes = maker.nodes(10);
        let document = match round % 5 {
            0 => read(&format!(r#"{{"type":"Bom","x":[{}]}}"#, nodes.join(","))),
            _ => graph(&nodes),
        };
        let image = document.to_image();
        let mut damaged = image.clone();
        match round % 4 {
            0 => damaged.truncate(random.below(image.len())),
            1 => damaged[random.below(image.len())] ^= 1 << random.below(8),
            2 => {
                for _ in 0..3 {
                    damaged[17 + random.below(image.len() - 17)] = random.next() as u8;
                }
            }
            _ => {
                let at = random.below(image.len());
                damaged.splice(at..at, [255; 9]);
            }
        }
        match Document::from_image(&damaged) {
            Err(_) => errors += 1,
            Ok(document) => {
                assert!(round % 4 > 0, "a part of an image is no image");
                works += 1;
                use_all(document);
            }
        }
    }
    assert!(works > 500 && errors > 2_000, "{works} {errors}");
    assert_eq!(Document::from_image(b"").unwrap_err(), ImageError::Damaged);
    // Two strings of 2 bytes become one of 1 byte and one of 3, which cuts a character.
    let mut image = graph(&[r#"{"x":["é","ab"]}"#]).to_image();
    let texts = b"\x02\x04\x04\xc3\xa9ab";
    let at = image.windows(texts.len()).position(|part| part == texts);
    image[at.unwrap() + 1..][..2].copy_from_slice(&[2, 6]);
    assert_eq!(
        Document::from_image(&image).unwrap_err(),
        ImageError::Damaged
    );
    let mut other = Document::new().to_image();
    other[8] += 1;
    assert_eq!(
        Document::from_image(&other).unwrap_err(),
        ImageError::Version
    );
}

// Time in proportion to the size: with a square of it, each of these would take minutes.

#[test]
fn chains_and_trees_of_many_nodes_take_linear_time() {
    const COUNT: usize = 100_000;
    let relationship = |from: usize, to: String| {
        format!(
            r#"{{"type":"Relationship","spdxId":"urn:r{from}","from":"urn:{from}","to":[{to}]}}"#
        )
    };
    let one = |to: usize| format!("\"urn:{to}\"");
    let chain: Vec<_> = (0..COUNT).map(|n| relationship(n, one(n + 1))).collect();
    let tree: Vec<_> = (0..COUNT).map(|n| relationship(n / 2, one(n))).collect();
    let all: Vec<_> = (0..COUNT).map(one).collect();
    let mut star: Vec<_> = (0..COUNT)
        .map(|n| format!(r#"{{"spdxId":"urn:{n}","createdBy":["urn:0"]}}"#))
        .collect();
    star.push(relationship(0, all.join(",")));
    let distinct: Vec<_> = (0..COUNT)
        .map(|n| format!(r#"{{"spdxId":"p{n}/{n}","k{n}":1,"to":["urn:0"]}}"#))
        .collect();
    let repeated = vec![r#"{"spdxId":"urn:0","to":["urn:0"]}"#; COUNT];
    let repeated: Vec<_> = repeated.into_iter().map(String::from).collect();
    for nodes in [chain, tree, star, distinct, repeated] {
        let mut document = graph(&nodes);
        let links: usize = document.nodes().map(|node| node.links().count()).sum();
        let known = document
            .nodes()
            .map(|node| node.referrers().count())
            .sum::<usize>();
        assert!(links >= COUNT && known <= links);
        // One relationship can have all nodes as its `to`, and be asked for its `from` by each of them.
        let relationships = document
            .nodes()
            .flat_map(|node| node.referrers())
            .filter_map(|link| link.from.relationship());
        let ends = relationships.map(|relationship| relationship.from().count());
        assert!(ends.sum::<usize>() <= links);
        assert!(document.find("URN:0").nodes(&document).unwrap().count() > 0);
        let json = source(&document);

        let mut change = Change::new();
        let last = document.nth(COUNT - 1).unwrap().at();
        for (n, node) in document.nodes().enumerate() {
            match n % 4 {
                0 => change.remove(node.at()),
                1 => change.rename(node.at(), &format!("https://e.org/{n}")),
                2 => change.set(node.at(), "comment", "\"x\""),
                _ => change.insert(last, "to", "\"urn:5\""),
            };
        }
        let mut undo = document.apply(change).unwrap();
        assert_eq!(document.len(), nodes.len() - nodes.len().div_ceil(4));
        read(&source(&document));
        document.find("x");
        document
            .nodes()
            .for_each(|node| node.referrers().for_each(drop));
        document.revert(&mut undo).unwrap();
        assert_eq!(source(&document), json);
        assert_eq!(
            source(&Document::from_image(&document.to_image()).unwrap()),
            json
        );
    }
}

/// Of a long array, an insert copies nothing.
#[test]
fn many_changes_one_by_one_take_linear_time() {
    let ids: Vec<_> = (0..100_000).map(|n| format!("\"urn:{n}\"")).collect();
    let mut document = graph(&[format!(
        r#"{{"type":"Relationship","to":[{}]}}"#,
        ids.join(",")
    )]);
    let node = document.nth(0).unwrap().at();
    let mut history = Vec::new();
    for n in 0..20_000 {
        let mut change = Change::new();
        change.insert(node, "to", &format!("\"urn:x{n}\""));
        history.push(document.apply(change).unwrap());
    }
    assert_eq!(document.node(node).unwrap().links().count(), 120_000);
    for undo in history.iter_mut().rev() {
        document.revert(undo).unwrap();
    }
    assert_eq!(document.node(node).unwrap().links().count(), 100_000);
}

#[test]
fn deep_values_take_no_stack_and_linear_time() {
    // 1,990 levels, each with a repeated key, around many numbers.
    let start = r#"{"a":0,"to":{"spdxId":"x"},"a":[1,"#.repeat(990);
    let json = [
        &start,
        "0,".repeat(400_000).as_str(),
        "0",
        &"]}".repeat(990),
    ]
    .concat();
    let document = graph(&[json]);
    assert_eq!(document.report().repeated_keys, 990);
    let node = document.nth(0).unwrap();
    assert_eq!(node.links().count(), 990);
    let mut value = node.object().get("a");
    let mut depth = 0;
    while let Some(Value::Array(items)) = value {
        value = items.iter().last();
        depth += 1;
        if let Some(Value::Object(object)) = value {
            value = object.get("a");
        }
    }
    assert_eq!(depth, 990);
    assert_eq!(source(&read(&source(&document))), source(&document));
    assert!(document.find("X").nodes(&document).unwrap().count() == 1);
    // A needle that is longer than all strings, and one that lies over their ends.
    let texts: Vec<_> = (0..200_000)
        .map(|n| format!("\"{}\"", ["a", "É", "aaa"][n % 3]))
        .collect();
    let document = graph(&[format!(
        r#"{{"x":[{}],"y":"{}"}}"#,
        texts.join(","),
        "a".repeat(4_000)
    )]);
    for (needle, count) in [
        ("a".repeat(100_000), 0),
        ("a".repeat(4_000), 1),
        ("a".repeat(4_001), 0),
    ] {
        assert_eq!(
            document.find(&needle).nodes(&document).unwrap().count(),
            count
        );
    }
}

/// The lower case is that of the whole value and of the whole text, as in JavaScript.
#[test]
fn a_sigma_at_the_end_of_a_word_is_another_letter() {
    let document = graph(&[r#"{"a":"ΟΔΟΣ"}"#, r#"{"a":"ΟΣΑ"}"#, r#"{"a":"οσ"}"#]);
    for (text, expected) in [
        ("Σ", vec![1, 2]),
        ("ΟΣ", vec![0]),
        ("ς", vec![0]),
        ("ΟΣΑ", vec![1]),
        ("ος", vec![0]),
    ] {
        let hits = document.find(text);
        let found: Vec<u32> = hits
            .nodes(&document)
            .unwrap()
            .map(|node| node.at().into())
            .collect();
        assert_eq!(found, expected, "{text}");
    }
}
