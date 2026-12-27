// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The public API against the model of `model.rs`.

use crate::cases::{cases, fixtures};
use crate::limits::*;
use crate::model::{Maker, Tree, check, id_of, nodes_of, parse, text};
use crate::random::Random;
use crate::schema::is_reference;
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

/// The strings of nodes of one structure are packed in blocks of 128.
#[test]
fn strings_that_are_equal_in_each_block_only_are_written_as_they_are() {
    let nodes: Vec<_> = (0..300)
        .map(|n| format!(r#"{{"x":{}}}"#, n / 128))
        .collect();
    let json = format!(r#"{{"@graph":[{}]}}"#, nodes.join(","));
    assert_eq!(source(&read(&json)), json);
}

/// Each case stands in a node, in the root, and as the root.
#[test]
fn the_javascript_form_is_that_of_json_stringify_everywhere() {
    let cases = cases();
    let (repeated, others): (Vec<_>, Vec<_>) = cases.iter().partition(|case| case.repeats);
    assert!(repeated.len() > 20);
    for case in repeated {
        for json in [
            format!(r#"{{"type":{}}}"#, case.input),
            format!(r#"{{"@graph":[{{"a":{}}}]}}"#, case.input),
        ] {
            let error = Document::from_slice(json.as_bytes()).unwrap_err();
            assert!(matches!(error, ReadError::RepeatedName { .. }), "{json}");
        }
    }
    for case in others.iter().filter(|case| case.written.is_some()) {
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
fn numbers_are_found_as_they_are_kept() {
    for (spelled, in_javascript) in [
        ("7.50", "7.5"),
        ("1E3", "1000"),
        ("0.00001", "0.00001"),
        ("0.0000001", "1e-7"),
        ("1.0", "1"),
        ("-0", "0"),
        ("-0.0", "0"),
        ("12345678901234567890", "12345678901234567000"),
        ("100000000000000000000000", "1e+23"),
        ("1e-400", "0"),
        ("1e400", "null"),
        ("-1e400", "null"),
    ] {
        let json = format!(
            r#"{{"y":{spelled},"@graph":[{{"x":{spelled}}},{{"z":[{{"x":{spelled}}}]}}]}}"#
        );
        for (reader, kept) in [
            (Reader::new(), spelled),
            (Reader::new().javascript_numbers(), in_javascript),
        ] {
            let mut reader = reader;
            reader.push(json.as_bytes()).unwrap();
            let document = reader.finish().unwrap();
            assert_eq!(source(&document), json.replace(spelled, kept));
            let lossy = read(&json).report().inexact_numbers;
            assert_eq!(document.report().inexact_numbers, lossy, "{spelled}");
            for text in [spelled, in_javascript] {
                let is_found = kept != "null" && kept.to_lowercase().contains(&text.to_lowercase());
                let found = document.find(text).nodes(&document).unwrap().count();
                assert_eq!(found, if is_found { 2 } else { 0 }, "{spelled} {text}");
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

/// The document, and the number of steps.
fn finish_in_steps(json: &[u8], step: usize) -> (Document, usize) {
    let [mut dropped, mut steps] = [(); 2].map(|()| {
        let mut reader = Reader::new();
        reader.push(json).unwrap();
        reader.finish_steps(step)
    });
    let mut count = 1;
    loop {
        if let Some(document) = steps.step() {
            return (document.unwrap(), count);
        }
        count += 1;
        if count % 2 == 0 {
            assert!(dropped.step().is_none());
        }
    }
}

#[test]
fn a_document_finished_in_steps_is_the_same_document() {
    for (name, bytes, document) in documents() {
        for step in [1, 50] {
            let (in_steps, _) = finish_in_steps(&bytes, step);
            assert_eq!(in_steps.report(), document.report(), "{name}");
            assert_eq!(in_steps.root_json(), document.root_json(), "{name}");
            assert_eq!(in_steps.to_image(), document.to_image(), "{name}");
        }
    }
}

#[test]
fn the_first_step_of_the_end_tells_that_the_input_is_no_document() {
    for (json, expected) in [
        (r#"{"@graph":[{"a":1}"#, ReadError::Syntax { offset: 18 }),
        (r#"{"a":1}"#, ReadError::Failed),
    ] {
        let mut reader = Reader::new();
        let _ = reader.push(json.as_bytes());
        let error = reader.into_finish_steps().step().unwrap().unwrap_err();
        assert_eq!(error, expected);
    }
}

#[test]
fn a_step_of_the_end_is_short_inside_a_column_too() {
    let nodes: Vec<_> = (0..1_000).map(|n| format!(r#"{{"a":"{n}"}}"#)).collect();
    let json = source(&graph(&nodes));
    let (_, steps) = finish_in_steps(json.as_bytes(), 10);
    // The nodes are counted, moved with their strings and grouped, and 3 columns are packed. Only the blocks of `Places` are longer than a step.
    assert!((700..750).contains(&steps), "{steps}");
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
        (r#"{"@graph":[]"#, ReadError::Syntax { offset: 12 }),
        (r#"{"@graph":[]}}"#, ReadError::Syntax { offset: 13 }),
    ] {
        assert_eq!(error(json), expected, "{json}");
    }
    let mut reader = Reader::new().max_bytes(5);
    reader.push(b"{\"a\":").unwrap();
    assert_eq!(
        reader.push(b"1").unwrap_err(),
        ReadError::TooLarge {
            limit: Limit::InputBytes,
            offset: 5
        }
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

/// The places where an object can have a name twice, each with the text up to the second one and the text after its value.
const OBJECTS: [(&str, &str); 7] = [
    (r#"{"@graph":[{"a":1,"#, "}]}"),
    (
        r#"{"@graph":[{},{"b":[1,{"c":{"a":1,"b":{"a":1},"#,
        "}}]}]}",
    ),
    (r#"{"a":1,"@graph":[],"#, "}"),
    (r#"{"@graph":[],"x":[{"a":1,"#, "}]}"),
    (r#"{"@context":{"a":1,"#, r#"},"@graph":[]}"#),
    (r#"{"type":"Bom","a":1,"#, "}"),
    (r#"{"type":"Bom","@context":[{"a":1,"#, "}]}"),
];

fn read_in_pieces(json: &str, length: usize) -> Result<Document, ReadError> {
    let mut reader = Reader::new();
    let mut pieces = json.as_bytes().chunks(length);
    pieces.try_for_each(|piece| reader.push(piece))?;
    reader.finish()
}

#[test]
fn a_repeated_name_is_an_error_with_its_place() {
    let mut cases = vec![(
        r#"{"@graph":[],"#.to_string(),
        r#""@graph":[]}"#.to_string(),
    )];
    for (before, after) in OBJECTS {
        let before = before.replace("\"a\"", r#""a":0,"\udfff""#);
        for name in ["a", "\\u0061", "\\ud800", "\u{fffd}"] {
            cases.push((before.clone(), format!(r#""{name}":2{after}"#)));
        }
        read(&format!(r#"{before}"other":2{after}"#));
    }
    for (before, after) in cases {
        let json = [&*before, &*after].concat();
        let offset = before.len() as u64;
        for length in [json.len(), 7, 1] {
            let error = read_in_pieces(&json, length).unwrap_err();
            assert_eq!(error, ReadError::RepeatedName { offset }, "{json}");
        }
    }
}

#[test]
fn a_lone_surrogate_is_replaced_and_counted_everywhere() {
    let json = r#"{"\ud800r":["\udc00"],"@graph":[{"spdxId":"urn/\ud83d","to":["urn/\ude00","urn/\ud83d\ude00"],"\udfff":{"\ud800":"\ud800\ud800"}},{"type":"\ud83dRelationship"}]}"#;
    let expected = json.replace(r"\ud83d\ude00", "\u{1f600}");
    let expected = ["ud800", "udc00", "ud83d", "ude00", "udfff"]
        .iter()
        .fold(expected, |json, lone| {
            json.replace(&format!("\\{lone}"), "\u{fffd}")
        });
    for length in [json.len(), 7, 1] {
        let document = read_in_pieces(json, length).unwrap();
        assert_eq!(document.report().replaced_surrogates, 9);
        assert!(!document.report().replaced_utf8);
        assert_eq!(source(&document), expected);
        assert_eq!(write(&document, JsonForm::JavaScript, 0), expected);
        let node = document.get("urn/\u{fffd}").unwrap();
        assert_eq!(node.referrers().count(), 1);
        assert!(node.object().get("\u{fffd}").is_some());
        assert!(document.nth(1).unwrap().relationship().is_some());
        let copy = Document::from_image(&document.to_image()).unwrap();
        assert_eq!(copy.report(), document.report());
        assert_eq!(source(&copy), expected);
    }

    let mut document = graph(&["{}"]);
    let node = NodeId::from(0);
    let mut change = Change::new();
    change
        .root(r#"{"\ud800":"\ud800","@graph":[]}"#)
        .set(node, "a", r#"{"\ud800":"\ud800"}"#)
        .insert(node, "to", r#""\ud800""#)
        .append(r#"{"\ud800":"\ud800"}"#);
    document.apply(change).unwrap();
    assert_eq!(
        source(&document),
        r#"{"_":"_","@graph":[{"a":{"_":"_"},"to":["_"]},{"_":"_"}]}"#.replace('_', "\u{fffd}")
    );
    assert_eq!(document.report().replaced_surrogates, 0);
    let mut replaced = Change::new();
    replaced.replace(node, r#"{"\ud800":1,"\udfff":2}"#);
    let error = document.apply(replaced).unwrap_err().to_string();
    assert_eq!(
        error,
        "operation 0: an object has a property twice, at byte 12"
    );
}

/// `ED A0 80` stands for U+D800, which UTF-8 does not allow.
#[test]
fn an_image_with_a_lone_surrogate_is_damaged() {
    let image = graph(&[r#"{"a":"\uffff"}"#]).to_image();
    let at = image
        .windows(3)
        .position(|part| part == "\u{ffff}".as_bytes());
    for (bytes, is_right) in [(b"\xef\xbf\xbd", true), (b"\xed\xa0\x80", false)] {
        let mut image = image.clone();
        image[at.unwrap()..][..3].copy_from_slice(bytes);
        assert_eq!(Document::from_image(&image).is_ok(), is_right);
    }
}

#[test]
fn a_change_refuses_a_repeated_name() {
    type Edit = fn(&mut Change, NodeId, &str);
    let edits: [(Edit, &str, &str); 6] = [
        (|change, at, json| _ = change.set(at, "x", json), "", ""),
        (|change, at, json| _ = change.insert(at, "x", json), "", ""),
        (|change, at, json| _ = change.replace(at, json), "", ""),
        (|change, _, json| _ = change.append(json), "", ""),
        (
            |change, _, json| _ = change.root(json),
            "",
            r#","@graph":[]"#,
        ),
        (
            |change, at, json| _ = change.replace(at, json),
            r#""x":{"#,
            "}",
        ),
    ];
    for (edit, before, after) in edits {
        for (repeated, second) in [(true, "a"), (false, "b")] {
            let mut document = graph(&["{}"]);
            let start = format!(r#"{{{before}"a":1,"#);
            let json = format!(r#"{start}"{second}":2{after}}}"#);
            let mut change = Change::new();
            change.append("{}");
            edit(&mut change, NodeId::from(0), &json);
            match document.apply(change) {
                Ok(_) => assert!(!repeated, "{json}"),
                Err(EditError::Json { operation, error }) => {
                    let offset = start.len() as u64;
                    assert!(repeated && operation == 1, "{json}");
                    assert_eq!(error, ReadError::RepeatedName { offset });
                    assert_eq!(source(&document), r#"{"@graph":[{}]}"#);
                }
                Err(error) => panic!("{error}"),
            }
        }
    }
}

#[test]
fn an_image_with_a_repeated_name_is_damaged() {
    let mut image = graph(&[r#"{"a":1,"b":2}"#]).to_image();
    // The list of the names 1 and 2.
    let at = image.windows(3).position(|part| part == [2, 1, 2]).unwrap();
    image[at + 2] = 1;
    let error = Document::from_image(&image).unwrap_err();
    assert_eq!(error, ImageError::Damaged);
}

#[test]
fn the_report_tells_what_was_lost() {
    let json = b"{\"@context\":\"https://spdx.org/rdf/3.0.1/spdx-context.jsonld\",\"@graph\":[\
        {\"a\":\"\xff\"},{\"x\":1e400}]}";
    let document = Document::from_slice(json).unwrap();
    let report = document.report();
    assert_eq!(report.inexact_numbers, 1);
    assert!(report.replaced_utf8 && report.standard_context);
    let first = document.nth(0).unwrap().object();
    assert_eq!(first.to_string(), "{\"a\":\"\u{fffd}\"}");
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
        (
            r#"["software_Package","software_File"]"#,
            Some("software_File"),
        ),
        (r#"["Person","software_Package"]"#, Some("software_Package")),
        (r#"["software_File","ai_AIPackage"]"#, Some("ai_AIPackage")),
        (r#"["Tool","Relationship"]"#, Some("Relationship")),
        (
            r#"["software_Sbom","Bom","build_Build","Element"]"#,
            Some("build_Build"),
        ),
        (r#"["ai_New","Person"]"#, Some("Person")),
        (r#"["Agent","Person"]"#, Some("Person")),
        (r#"["x1","x_A"]"#, Some("x_A")),
        (
            r#"["dataset_DatasetPackage","ai_AIPackage"]"#,
            Some("ai_AIPackage"),
        ),
        (
            r#"["build_Build","dataset_DatasetPackage"]"#,
            Some("dataset_DatasetPackage"),
        ),
        (
            r#"["security_Vulnerability","build_Build"]"#,
            Some("build_Build"),
        ),
        (
            r#"["expandedlicensing_CustomLicense","security_Vulnerability"]"#,
            Some("security_Vulnerability"),
        ),
        (
            r#"["simplelicensing_SimpleLicensingText","expandedlicensing_CustomLicense"]"#,
            Some("expandedlicensing_CustomLicense"),
        ),
        (
            r#"["software_Snippet","simplelicensing_SimpleLicensingText"]"#,
            Some("simplelicensing_SimpleLicensingText"),
        ),
        (
            r#"["extension_Extension","software_Snippet"]"#,
            Some("software_Snippet"),
        ),
        (
            r#"["Bom","extension_Extension"]"#,
            Some("extension_Extension"),
        ),
        (r#"["x_New","core_New","ai_New"]"#, Some("ai_New")),
        (r#"["x_New","core_New"]"#, Some("core_New")),
        (r#"["x_b","x_New","x_B"]"#, Some("x_b")),
        (r#"["","x_New"]"#, Some("x_New")),
        (r#"[3,"x_New","x_New"]"#, Some("x_New")),
        ("[]", None),
        ("3", None),
    ] {
        let types = parse(types.as_bytes()).unwrap();
        let backwards: Vec<_> = types.items().iter().rev().collect();
        let backwards = backwards.iter().map(|item| item.json(JsonForm::Source, 0));
        let backwards = format!("[{}]", backwards.collect::<Vec<_>>().join(","));
        for types in [types.json(JsonForm::Source, 0), backwards] {
            let document = graph(&[format!(r#"{{"type":{types}}}"#)]);
            let class = document.nth(0).unwrap().class();
            let class = class.map(|class| class.to_string());
            assert_eq!(class.as_deref(), expected, "{types}");
        }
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
    assert_eq!((id.to_str(), id.as_parts()), ("a/b".into(), ("a/", "b")));
    #[expect(clippy::mutable_key_type, reason = "the hash is of the string alone")]
    let set = std::collections::HashSet::from([id, name, comment]);
    assert_eq!(set.len(), 2);
    assert_eq!(
        (y.to_str(), y.as_parts()),
        ("\u{fffd}".into(), ("\u{fffd}", ""))
    );
}

// Edits.

/// The nodes that the document should have, by number.
type Model = Vec<Option<Tree>>;

fn members(model: &mut Model, at: usize) -> &mut Vec<(String, Tree)> {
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
                let is_id = is_reference(key) || ["spdxId", "@id"].contains(&key.as_str());
                rename(value, is_id, old, new);
            }
        }
        _ => {}
    }
}

/// Adds one random operation to the change, and makes it in the model.
fn operate(maker: &mut Maker, model: &mut Model, change: &mut Change) {
    let there: Vec<_> = (0..model.len()).filter(|&at| model[at].is_some()).collect();
    let tree = |json: &str| parse(json.as_bytes()).unwrap();
    if there.is_empty() || maker.0.below(6) == 0 {
        let json = maker.object(3);
        change.append(&json);
        return model.push(Some(tree(&json)));
    }
    let at = there[maker.0.below(there.len())];
    let node = NodeId::from(at as u32);
    // A change takes a name as text, not as JSON.
    let key = maker.key().replace("\\ud800", "\u{fffd}");
    let place = members(model, at)
        .iter()
        .position(|(other, _)| *other == key);
    match maker.0.below(8) {
        0..2 => {
            let json = maker.value(3);
            change.set(node, &key, &json);
            match place {
                Some(place) => members(model, at)[place].1 = tree(&json),
                None => members(model, at).push((key, tree(&json))),
            }
        }
        2 => {
            change.unset(node, &key);
            members(model, at).retain(|(other, _)| *other != key);
        }
        3..5 => {
            let json = maker.value(2);
            change.insert(node, &key, &json);
            match place {
                None => members(model, at).push((key, Tree::Array(vec![tree(&json)]))),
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
                    let new = Tree::Text(new);
                    match members.iter_mut().find(|(key, _)| key == "spdxId") {
                        Some((_, value)) => *value = new,
                        None => members.push(("spdxId".into(), new)),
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
    check_image_pieces(document);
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
            .rename(a, "c")
            .set(a, "new \u{e9}", r#"{"\ud800":1}"#);
        change.root(r#"{"@graph":[],"y":1}"#);
        change
    };
    type Add = fn(&mut Change, NodeId, NodeId);
    let cases: [(Add, &str); 10] = [
        (
            |change, a, _| _ = change.set(a, "x", "{"),
            "operation 6: not JSON at byte 1",
        ),
        (
            |change, a, _| _ = change.set(a, "x", ""),
            "operation 6: not JSON at byte 0",
        ),
        (
            |change, a, _| _ = change.insert(a, "x", "1 2"),
            "operation 6: not JSON at byte 2",
        ),
        (
            |change, _, b| _ = change.set(b, "x", "1"),
            "operation 6: there is no node 1",
        ),
        (
            |change, _, _| _ = change.remove(NodeId::from(9)),
            "operation 6: there is no node 9",
        ),
        (
            |change, _, _| _ = change.append("[]"),
            "operation 6: the JSON value is not an object",
        ),
        (
            |change, a, _| _ = change.replace(a, "1"),
            "operation 6: the JSON value is not an object",
        ),
        (
            |change, _, _| _ = change.root("[]"),
            "operation 6: the JSON value is not an object",
        ),
        (
            |change, _, _| _ = change.root(r#"{"type":1}"#),
            "operation 6: the root has no empty @graph",
        ),
        (
            |change, _, _| _ = change.root(r#"{"@graph":[{}]}"#),
            "operation 6: the root has no empty @graph",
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
        assert!(document.key("new \u{e9}").is_none() && document.key("to").is_some());
    }
    let undo = document.apply(start()).unwrap();
    let appended = document.nth(1).unwrap().at();
    assert_eq!(undo.changed(), [a, appended, b, a, a]);
    assert_eq!(appended, NodeId::from(2), "no number is lost");
    assert_eq!(
        source(&document),
        r#"{"@graph":[{"spdxId":"c","to":["c"],"x":1,"new é":{"�":1}},{}],"y":1}"#
    );
}

/// The names and the lists of keys of a refused change make room for those of the next one.
#[test]
fn a_change_after_a_refused_one_has_its_own_keys() {
    let mut document = graph(&[r#"{"spdxId":"urn:a"}"#]);
    let node = document.nth(0).unwrap().at();
    let mut refused = Change::new();
    refused.set(node, "x", r#"{"y":1}"#).set(node, "z", "{");
    document.apply(refused).unwrap_err();
    let mut change = Change::new();
    change.set(node, "to", r#"["urn:a",{"b":1,"2":1}]"#);
    document.apply(change).unwrap();
    assert_eq!(document.node(node).unwrap().links().count(), 1);
    assert_eq!(
        write(&document, JsonForm::JavaScript, 0),
        r#"{"@graph":[{"spdxId":"urn:a","to":["urn:a",{"2":1,"b":1}]}]}"#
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
            Err(EditError::TooLarge {
                limit: Limit::Depth,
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
                Err(EditError::TooLarge { limit, .. }) => {
                    assert!(!is_right && limit == Limit::Depth);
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
            Err(EditError::TooLarge { limit, .. }) => limit == Limit::Values,
            _ => false,
        };
        assert_eq!(is_refused, refused);
        document.to_image();
    }
}

#[test]
fn the_strings_of_all_changes_count_against_the_limit_of_bytes() {
    let mut document = graph(&["{}"]);
    let node = document.nth(0).unwrap().at();
    document.more_bytes = TEXT_BYTES - 5;
    for (key, json, fits) in [
        ("a", r#""123""#, true),
        ("a", r#""456""#, false),
        ("spdxId", r#""456""#, false),
        ("spdxId", r#""45""#, true),
        ("a", "1", false),
    ] {
        match document.apply(Change::new().set(node, key, json).clone()) {
            Ok(_) => assert!(fits, "{json}"),
            Err(EditError::TooLarge { limit, .. }) => {
                assert!(!fits, "{json}");
                assert_eq!(limit, Limit::TextBytes);
            }
            Err(error) => panic!("{error}"),
        }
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

#[test]
fn a_link_says_whether_the_reference_is_deeper_than_the_property() {
    let document = graph(&[
        r#"{"spdxId":"a"}"#,
        r#"{"type":"Bom","rootElement":["a"],"element":[["a"],{"spdxId":"a"}],"x":{"createdBy":"a"},"createdBy":"a"}"#,
        r#"{"type":"Relationship","from":{"@id":"a"},"to":"a"}"#,
    ]);
    let node = document.get("a").unwrap();
    let inside: Vec<_> = node.referrers().map(|link| link.is_inside).collect();
    assert_eq!(inside, [false, true, true, true, false, true, false]);
    let links = document.nodes().flat_map(|node| node.links());
    assert!(links.map(|link| link.is_inside).eq(inside));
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
        check_image_pieces(&document);
        check(&copy, &nodes_of(&bytes));
    }
}

/// With short steps, because `to_image` needs only a few for a small document.
fn check_image_pieces(document: &Document) {
    let expected = document.to_image();
    for step in [1, 50] {
        let mut dropped = document.clone().image_pieces(step);
        let mut pieces = document.clone().image_pieces(step);
        let mut image = b"before".to_vec();
        let mut steps = 0;
        while pieces.next(&mut image) {
            steps += 1;
            if steps % 2 == 0 {
                dropped.next(&mut Vec::new());
            }
        }
        assert!(image.strip_prefix(b"before") == Some(&expected[..]));
        assert!(!pieces.next(&mut image));
    }
}

#[test]
fn a_step_of_an_image_is_short_inside_a_group_too() {
    let nodes: Vec<_> = (0..1_000).map(|n| format!(r#"{{"a":"{n}"}}"#)).collect();
    let steps = |document: Document| {
        let mut pieces = document.image_pieces(10);
        let mut image = Vec::new();
        let mut steps = 0;
        while pieces.next(&mut image) {
            assert!(image.len() < 100, "{}", image.len());
            image.clear();
            steps += 1;
        }
        steps
    };
    let mut document = graph(&nodes);
    let as_read = steps(document.clone());
    // The string of a node has two passes for its order, a length and its bytes, and a node has the number of its group.
    assert!((500..600).contains(&as_read), "{as_read}");

    let nodes: Vec<_> = (0..1_000).map(|n| format!(r#"{{"a{n}":1}}"#)).collect();
    steps(graph(&nodes));

    let json = source(&document).len();
    document.apply(Change::new().append("{}").clone()).unwrap();
    let changed = steps(document);
    // The JSON is read in steps too, and so is what comes after its end.
    assert!(changed >= as_read + json / 10 + 1_000, "{changed}");
}

#[test]
fn an_image_of_an_edited_document_keeps_the_report() {
    let json = b"{\"@graph\":[{\"a\":\"\xff\",\"b\":1e400}]}";
    let mut document = Document::from_slice(json).unwrap();
    let report = document.report().clone();
    assert!(report.replaced_utf8 && report.inexact_numbers == 1);
    document.apply(Change::new().append("{}").clone()).unwrap();
    let copy = Document::from_image(&document.to_image()).unwrap();
    assert_eq!(copy.report(), &report);
}

#[test]
fn an_image_holds_nothing_that_was_undone_or_refused() {
    let mut document = graph(&[r#"{"spdxId":"urn:a","name":"x"}"#]);
    let image = document.to_image();
    let node = document.nth(0).unwrap().at();
    let mut change = Change::new();
    change
        .set(node, "secret key", r#"{"secret name":["secret"]}"#)
        .rename(node, "urn:secret/1");
    let mut refused = change.clone();
    document
        .apply(refused.set(node, "x", "{").clone())
        .unwrap_err();
    assert_eq!(document.to_image(), image);
    let mut undo = document.apply(change).unwrap();
    assert_ne!(document.to_image(), image);
    document.revert(&mut undo).unwrap();
    assert_eq!(document.to_image(), image);
    assert_eq!(document.clone().to_image(), image);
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
fn an_image_without_its_end_is_an_error() {
    // Column `b` holds one number again and again, and its first distance needs two bytes.
    let nodes = (0..200).map(|node| match node {
        ..100 => format!(r#"{{"a":"{node}"}}"#),
        _ => r#"{"b":"x","c":"0"}"#.to_owned(),
    });
    let nodes: Vec<_> = nodes.collect();
    let image = graph(&nodes).to_image();
    for length in 0..image.len() {
        let error = Document::from_image(&image[..length]).unwrap_err();
        assert_eq!(error, ImageError::Damaged, "{length}");
    }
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

// Limits.

/// `{"PREFIX0":1,"PREFIX1":1,...}`
fn object_of(prefix: &str, count: usize) -> String {
    let members: Vec<_> = (0..count).map(|n| format!(r#""{prefix}{n}":1"#)).collect();
    format!("{{{}}}", members.join(","))
}

/// `{"a":[...]}` with `count` different names.
fn names(count: usize) -> String {
    let full = (count - 1) / PROPERTIES;
    let mut objects: Vec<_> = (0..full)
        .map(|n| object_of(&format!("{n}_"), PROPERTIES))
        .collect();
    objects.push(object_of("last", count - 1 - full * PROPERTIES));
    format!(r#"{{"a":[{}]}}"#, objects.join(","))
}

/// `[START,null,null,...]`
fn array(start: &str, nulls: usize) -> String {
    format!("[{start}{}]", ",null".repeat(nulls))
}

/// For each limit of one node: the text before what the limit is about, and a node that has `more` than the limit allows.
fn limited(more: usize) -> Vec<(Limit, String, String)> {
    let text = |limit, start: &str, most: usize, end: &str| {
        (
            limit,
            start.into(),
            format!("{start}\"{}\"{end}", "x".repeat(most + more)),
        )
    };
    let levels = DEPTH - 3 + more;
    let nested = ["[".repeat(levels), "]".repeat(levels)].concat();
    let before_type = format!(r#"{{"type":[1{},"#, ",null".repeat(TYPES - 1));
    let types = format!(r#"{{"type":{}}}"#, array("1", TYPES - 1 + more));
    // Up to the last name.
    let until = |node: String| (node[..=node.rfind(",\"").unwrap()].to_string(), node);
    let (before_property, properties) = until(object_of("k", PROPERTIES + more));
    // `@graph` is a name too.
    let (before_name, names) = until(names(NAMES - 1 + more));
    vec![
        text(Limit::StringBytes, r#"{"a":"#, STRING_BYTES, "}"),
        text(Limit::IdBytes, r#"{"spdxId":"#, ID_BYTES, "}"),
        text(Limit::IdBytes, r#"{"@id":"#, ID_BYTES, "}"),
        text(Limit::StringBytes, r#"{"to":["#, STRING_BYTES, "]}"),
        text(Limit::StringBytes, r#"{"spdxId":["#, STRING_BYTES, "]}"),
        text(Limit::NameBytes, "{", NAME_BYTES, ":1}"),
        (
            Limit::NumberChars,
            r#"{"a":"#.into(),
            format!(r#"{{"a":{}}}"#, "1".repeat(NUMBER_CHARS + more)),
        ),
        (
            Limit::Depth,
            format!(r#"{{"a":{}"#, "[".repeat(DEPTH - 3)),
            format!(r#"{{"a":{nested}}}"#),
        ),
        (Limit::Properties, before_property, properties),
        (Limit::Names, before_name, names),
        (Limit::Types, before_type, types),
    ]
}

fn past(limit: Limit, offset: usize) -> ReadError {
    let offset = offset as u64;
    ReadError::TooLarge { limit, offset }
}

#[test]
fn the_reader_refuses_what_is_past_a_limit() {
    let check = |start: &str, most: &str, end: &str, error: Option<ReadError>| {
        let json = [start, most, end].concat();
        for length in [json.len(), 1000, 7] {
            let read = read_in_pieces(&json, length);
            assert_eq!(read.err(), error);
        }
    };
    for ((limit, _, most), (_, before, more)) in limited(0).into_iter().zip(limited(1)) {
        check(r#"{"@graph":["#, &most, "]}", None);
        let error = past(limit, 11 + before.len());
        check(r#"{"@graph":["#, &more, "]}", Some(error));
    }
    // `@graph` is a property of the root.
    let members = |count| object_of("k", count).replace('}', "");
    let end = r#","@graph":[]}"#;
    check("", &members(PROPERTIES - 1), end, None);
    let root = members(PROPERTIES);
    let error = past(Limit::Properties, root.len() + 1);
    check("", &root, end, Some(error));
    // The official context has 257 terms.
    let start = r#"{"@context":"#;
    let context = object_of("term", 257);
    let error = past(
        Limit::Properties,
        start.len() + context.find("\"term256").unwrap(),
    );
    check(start, &context, r#","@graph":[]}"#, Some(error));
}

#[test]
fn a_change_refuses_what_is_past_a_limit() {
    type Edit = fn(&mut Change, NodeId, &str);
    let whole: [Edit; 2] = [
        |change, _, node| _ = change.append(node),
        |change, at, node| _ = change.replace(at, node),
    ];
    // The value of `a`, which is an array after the insert.
    let value: [Edit; 2] = [
        |change, at, json| _ = change.set(at, "a", json),
        |change, at, json| _ = change.insert(at, "a", json),
    ];
    for ((expected, _, most), (.., more)) in limited(0).into_iter().zip(limited(1)) {
        let mut edits: Vec<_> = whole.map(|edit| (edit, &most[..], &more[..])).into();
        if let (Some(most), Some(more)) =
            (most.strip_prefix(r#"{"a":"#), more.strip_prefix(r#"{"a":"#))
        {
            let edit = |edit| (edit, &most[..most.len() - 1], &more[..more.len() - 1]);
            edits.push(edit(value[0]));
            if expected != Limit::Depth {
                edits.push(edit(value[1]));
            }
        }
        for (edit, most, more) in edits {
            let mut document = graph(&["{}"]);
            let node = document.nth(0).unwrap().at();
            let mut change = Change::new();
            edit(&mut change, node, more);
            let Err(EditError::TooLarge { limit, .. }) = document.apply(change) else {
                panic!("{expected:?}");
            };
            assert_eq!(limit, expected);
            assert_eq!(source(&document), r#"{"@graph":[{}]}"#);
            let mut change = Change::new();
            edit(&mut change, node, most);
            document.apply(change).unwrap();
            read(&source(&document));
            document.to_image();
        }
    }
}

/// What a change gives beside JSON, and what only the whole document is past.
#[test]
fn a_change_refuses_a_document_past_a_limit() {
    type Edit = fn(&mut Change, NodeId, usize);
    let rename: Edit = |change, at, more| _ = change.rename(at, &"x".repeat(ID_BYTES + more));
    let types = format!(r#"{{"type":{}}}"#, array("\"x\"", TYPES - 2));
    let cases: [(Limit, String, Edit); 8] = [
        (Limit::IdBytes, r#"{"spdxId":"a"}"#.into(), rename),
        (Limit::IdBytes, "{}".into(), rename),
        (Limit::NameBytes, "{}".into(), |change, at, more| {
            _ = change.set(at, &"x".repeat(NAME_BYTES + more), "1");
        }),
        (
            Limit::Properties,
            object_of("k", PROPERTIES - 1),
            |change, at, more| {
                (0..=more).for_each(|n| _ = change.set(at, &format!("new{n}"), "1"));
            },
        ),
        (Limit::Names, names(NAMES - 2), |change, at, more| {
            (0..=more).for_each(|n| _ = change.insert(at, &format!("new{n}"), "1"));
        }),
        (Limit::Types, types, |change, at, more| {
            (0..=more).for_each(|_| _ = change.insert(at, "type", "1"));
        }),
        (Limit::Types, "{}".into(), |change, at, more| {
            _ = change.set(at, "type", &array("1", TYPES - 1 + more));
        }),
        (Limit::Nodes, "{}".into(), |change, _, more| {
            (0..=more).for_each(|_| _ = change.append("{}"));
        }),
    ];
    for (expected, node, edit) in cases {
        let mut document = graph(&[node]);
        if expected == Limit::Nodes {
            document.node_count = NODES as u32 - 1;
        }
        let node = NodeId::from(0);
        let mut change = Change::new();
        edit(&mut change, node, 1);
        match document.apply(change) {
            Err(EditError::TooLarge { limit, .. }) => assert_eq!(limit, expected),
            other => panic!("{expected:?}: {other:?}"),
        }
        let mut change = Change::new();
        edit(&mut change, node, 0);
        document.apply(change).unwrap();
        if expected != Limit::Nodes {
            read(&source(&document));
            document.to_image();
        }
    }
    let mut document = graph(&["{}"]);
    let root = |count| object_of("k", count).replace('}', r#","@graph":[]}"#);
    document
        .apply(Change::new().root(&root(PROPERTIES - 1)).clone())
        .unwrap();
    let error = document.apply(Change::new().root(&root(PROPERTIES)).clone());
    assert!(error.unwrap_err().to_string().contains("256 properties"));
}

#[test]
fn what_stands_deeper_than_a_type_or_an_id_has_no_limit_of_its_own() {
    let types = array("1", TYPES);
    let members = object_of("k", TYPES + 1);
    let long = format!(r#""{}""#, "x".repeat(ID_BYTES + 1));
    let node = format!(r#"{{"type":[{types},{members}],"spdxId":[{long}]}}"#);
    let mut document = graph(&["{}"]);
    let at = NodeId::from(0);
    let mut change = Change::new();
    change
        .insert(at, "type", &types)
        .insert(at, "type", &members)
        .insert(at, "spdxId", &long);
    document.apply(change).unwrap();
    let read = graph(&[node]);
    assert!(source(&document) == source(&read));
    assert!(document.to_image() == read.to_image());
    assert!(source(&Document::from_image(&read.to_image()).unwrap()) == source(&read));
}

/// Those of the root stand before and behind the nodes. One that both have counts once.
#[test]
fn the_names_of_the_root_and_the_nodes_count_together() {
    let root = r#"{"x":1,"@graph":[],"a":1,"y":1}"#;
    let json = |count| root.replace("[]", &format!("[{}]", names(count)));
    let most = json(NAMES - 3);
    let more = json(NAMES - 2);
    let error = past(Limit::Names, more.rfind("\"y\"").unwrap());
    assert_eq!(Document::from_slice(more.as_bytes()).unwrap_err(), error);

    let mut document = read(&most);
    let image = document.to_image();
    assert_eq!(source(&Document::from_image(&image).unwrap()), most);
    let at = image.windows(3).position(|part| part == b"\"x\"").unwrap();
    let mut damaged = image.clone();
    damaged[at + 1] = b'z';
    let error = Document::from_image(&damaged).unwrap_err();
    assert_eq!(error, ImageError::Damaged);

    let new_root = |json: &str| Change::new().root(json).clone();
    let known = r#"{"@graph":[],"last0":1}"#;
    let mut undo = document.apply(new_root(known)).unwrap();
    // `x` and `y` still count, until the document is read again.
    let refused = document.apply(new_root(r#"{"@graph":[],"z":1}"#));
    let is_right = |limit| limit == Limit::Names;
    assert!(matches!(refused, Err(EditError::TooLarge { limit, .. }) if is_right(limit)));
    let mut copy = read(&source(&document));
    copy.apply(new_root(r#"{"@graph":[],"z":1}"#)).unwrap();
    document.revert(&mut undo).unwrap();
    assert_eq!(source(&document), most);
    assert_eq!(document.to_image(), image);
}

#[test]
fn to_unset_what_is_not_there_is_never_past_a_limit() {
    let mut document = graph(&[names(NAMES - 1), "{}".into()]);
    let json = source(&document);
    for key in ["a", "new", &"x".repeat(NAME_BYTES + 1)] {
        let node = NodeId::from(1);
        document
            .apply(Change::new().unset(node, key).clone())
            .unwrap();
        assert_eq!(source(&document), json);
    }
}

/// Each image is changed so that it has one more of something. Below the limit that gives a document, and at the limit an error.
#[test]
fn an_image_cannot_get_past_a_limit() {
    let number = |mut number: usize| {
        let mut out = Vec::new();
        while number > 127 {
            out.push(number as u8 | 128);
            number >>= 7;
        }
        out.push(number as u8);
        out
    };
    let replace = |image: &[u8], from: &[u8], to: &[u8]| {
        let mut places = image.windows(from.len());
        let at = places.position(|part| part == from).unwrap();
        [&image[..at], to, &image[at + from.len()..]].concat()
    };
    let check = |more_than_limit: bool, image: Vec<u8>| {
        let error = Document::from_image(&image).err();
        assert_eq!(error, more_than_limit.then_some(ImageError::Damaged));
    };
    for below in [1, 0] {
        let is_past = below == 0;
        for (start, limit, end) in [
            (r#"{"a":""#, STRING_BYTES, r#""}"#),
            (r#"{"spdxId":""#, ID_BYTES, r#""}"#),
            (r#"{"spdxId":"urn/"#, ID_BYTES - 4, r#""}"#),
            (r#"{"to":""#, STRING_BYTES, r#""}"#),
            (r#"{"to":"urn/"#, STRING_BYTES - 4, r#""}"#),
            (r#"{""#, NAME_BYTES, r#"":null}"#),
            (r#"{"a":"#, NUMBER_CHARS, "}"),
        ] {
            // With a point, because digits alone would be written as a hash.
            let text = ["1.", &"1".repeat(limit - below - 2)].concat();
            // The lengths of all names stand before the names.
            let between = if limit == NAME_BYTES { "@graph" } else { "" };
            let string = |text: &str| {
                let length = number(text.len() * 2);
                [&length, between.as_bytes(), text.as_bytes()].concat()
            };
            let image = graph(&[[start, &text, end].concat()]).to_image();
            let longer = string(&format!("{text}1"));
            check(is_past, replace(&image, &string(&text), &longer));
        }

        // The key `a` becomes `spdxId`, whose string is an id and not a text.
        let node = format!(r#"{{"a":"{}"}}"#, "x".repeat(ID_BYTES + 1));
        let image = graph(&[node]).to_image();
        assert!(Document::from_image(&image).is_ok());
        check(
            true,
            replace(&image, b"\x0c\x02@grapha", b"\x0c\x0c@graphspdxId"),
        );

        let count = DEPTH - 3 - below;
        let node = format!(r#"{{"a":{}{}}}"#, "[".repeat(count), "]".repeat(count));
        let image = graph(&[node]).to_image();
        // An array with one item.
        let open = 1 << 3 | 4;
        check(
            is_past,
            replace(&image, &vec![open; count - 1], &vec![open; count]),
        );

        let count = TYPES - below;
        let node = format!(r#"{{"type":{}}}"#, array("null", count - 1));
        let image = graph(&[node]).to_image();
        // An array and its items, which are null.
        let cells = |count: usize| [number(count << 3 | 4), vec![5; count]].concat();
        check(is_past, replace(&image, &cells(count), &cells(count + 1)));

        let count = PROPERTIES - below;
        let nulls = object_of("k", count).replace(":1", ":null");
        let image = graph(&[nulls.as_str(), r#"{"new":null}"#]).to_image();
        let shape = |count: usize| -> Vec<u8> {
            // `@graph` has the number 0.
            let keys = (1..=count).flat_map(number);
            number(count).into_iter().chain(keys).collect()
        };
        let image = replace(&image, &shape(count), &shape(count + 1));
        check(
            is_past,
            replace(&image, &vec![5; count], &vec![5; count + 1]),
        );

        let count = NAMES - below;
        let image = graph(&[names(count - 1)]).to_image();
        // The lengths of `@graph` and `a`, times 2.
        let start = |count| [number(count), vec![12, 2]].concat();
        let image = replace(&image, &start(count), &[start(count + 1), vec![2]].concat());
        check(is_past, replace(&image, b"a0_0", b"az0_0"));

        let count = NODES - below;
        let nodes = |count| [number(count), vec![0; count]].concat();
        let mut image = graph(&["{}"]).to_image();
        image.truncate(image.len() - nodes(1).len());
        check(is_past, [image, nodes(count + 1)].concat());
    }
}

#[test]
fn a_document_at_all_limits_works() {
    let mut nodes: Vec<_> = limited(0)
        .into_iter()
        .filter(|(limit, ..)| ![Limit::Properties, Limit::NameBytes, Limit::Names].contains(limit))
        .map(|(.., node)| node)
        .collect();
    // With `spdxId`, `@id`, `type`, `to`, the long one and those of the root, as many names as there can be.
    let long = "n".repeat(NAME_BYTES);
    nodes.push(format!(r#"{{"spdxId":"urn:a","to":["urn:a"],"{long}":1}}"#));
    nodes.push(names(NAMES - 5 - PROPERTIES));
    let root = object_of("k", PROPERTIES - 1).replace('}', "");
    let known = nodes.len();
    let mut json = format!(r#"{root},"@graph":[{}"#, nodes.join(","));
    json.push_str(&",{}".repeat(NODES - 1 - known));
    let mut document = read(&(json.clone() + "]}"));
    assert!(source(&document) == json.clone() + "]}");

    let node = document.nth(known - 2).unwrap().at();
    let mut change = Change::new();
    change
        .rename(node, &"y".repeat(ID_BYTES))
        .set(node, "a", &json_string(&"é".repeat(STRING_BYTES / 2)))
        .append(&limited(0)[7].2);
    document.apply(change).unwrap();
    assert_eq!(document.len(), NODES);
    assert_eq!(document.node(node).unwrap().referrers().count(), 1);
    assert_eq!(document.find("ÉÉ").nodes(&document).unwrap().count(), 1);
    let more = document.apply(Change::new().append("{}").clone());
    let limit = Limit::Nodes;
    assert!(matches!(more, Err(EditError::TooLarge { limit: found, .. }) if found == limit));

    let edited = source(&document);
    let copy = Document::from_image(&document.to_image()).unwrap();
    assert!(source(&copy) == edited);
    let offset = json.len() + 1;
    let error = Document::from_slice((json + ",{},{}]}").as_bytes());
    assert_eq!(error.unwrap_err(), past(limit, offset + 3));
}

#[test]
fn the_index_of_referrers_is_the_same_in_steps() {
    const COUNT: usize = (1 << 19) + 2;
    let nodes: Vec<_> = (0..COUNT)
        .map(|n| format!(r#"{{"spdxId":"{n}","createdBy":"{}"}}"#, n / 2))
        .collect();
    let document = graph(&nodes);
    let mut steps = 1;
    while !document.prepare_referrers() {
        steps += 1;
    }
    assert_eq!(steps, 4);
    // Here `referrers` does the steps that are left.
    let partly = graph(&nodes);
    assert!(!partly.prepare_referrers());
    assert_eq!(partly.get("1").unwrap().referrers().count(), 2);
    for (n, node) in document.nodes().enumerate() {
        let from: Vec<usize> = node
            .referrers()
            .map(|link| u32::from(link.from.at()) as usize)
            .collect();
        let named: Vec<usize> = (n * 2..COUNT.min(n * 2 + 2)).collect();
        assert_eq!(from, named);
    }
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
        .map(|n| {
            format!(
                r#"{{"spdxId":"p{n}/{n}","k{}":1,"j{}":1,"to":["urn:0"]}}"#,
                n / 1000,
                n % 1000
            )
        })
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
fn deep_values_take_linear_time() {
    // As deep as a node can be, around many numbers.
    let start = r#"{"to":{"spdxId":"x"},"a":[1,"#.repeat(31);
    let json = [&start, "0,".repeat(400_000).as_str(), "0", &"]}".repeat(31)].concat();
    let document = graph(&[json]);
    let node = document.nth(0).unwrap();
    assert_eq!(node.links().count(), 31);
    let mut value = node.object().get("a");
    let mut depth = 0;
    while let Some(Value::Array(items)) = value {
        value = items.iter().last();
        depth += 1;
        if let Some(Value::Object(object)) = value {
            value = object.get("a");
        }
    }
    assert_eq!(depth, 31);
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
