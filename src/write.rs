// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Writes values as JSON.

use std::collections::BTreeMap;
use std::io;

use crate::block;
use crate::number;
use crate::store::*;

/// How numbers and the order of keys are written.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum JsonForm {
    /// Numbers with the digits of the input, keys in the order of the input.
    #[default]
    Source,
    /// The bytes of `JSON.stringify(JSON.parse(input))` of JavaScript: `1.0` becomes `1`, `1e400` becomes `null`, and keys that are whole numbers come first.
    ///
    /// Unstable: it can change before version 1.0.
    JavaScript,
}

/// How a document is written. The default is [`JsonForm::Source`] without white space.
///
/// ```
/// use spdx3_rs::{Document, JsonForm, WriteOptions};
///
/// let document = Document::from_slice(br#"{"@graph": [{"type": "Person", "x": 1.0}]}"#)?;
/// let mut out = Vec::new();
/// document.write_json(&WriteOptions::default(), &mut out)?;
/// assert_eq!(out, br#"{"@graph":[{"type":"Person","x":1.0}]}"#);
///
/// out.clear();
/// document.write_json(&WriteOptions::default().form(JsonForm::JavaScript).indent(1), &mut out)?;
/// assert_eq!(out, b"{\n \"@graph\": [\n  {\n   \"type\": \"Person\",\n   \"x\": 1\n  }\n ]\n}");
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone, Default)]
pub struct WriteOptions {
    form: JsonForm,
    indent: u8,
}

impl WriteOptions {
    /// Sets the number of spaces for each level. With 0 there is no white space.
    ///
    /// Deep nesting can make the text thousands of times as long, so do not indent what a stranger sent.
    pub fn indent(mut self, spaces: u8) -> WriteOptions {
        self.indent = spaces;
        self
    }

    /// Sets the form of numbers and the order of keys.
    pub fn form(mut self, form: JsonForm) -> WriteOptions {
        self.form = form;
        self
    }
}

/// About the most bytes of templates that are kept at a time. Together they can be as long as the output.
const TEMPLATE_BYTES: usize = 4 << 20;

/// Where the writing of a document stands.
struct Progress {
    options: WriteOptions,
    /// The place in `@graph` of the next node, and past the last one when all is written.
    position: usize,
    /// The root from the end of its `@graph` on.
    behind: Vec<u8>,
    /// The place of a pattern -> its template.
    templates: BTreeMap<u32, Template>,
    /// The bytes that `templates` holds.
    template_bytes: usize,
}

impl Progress {
    fn new(options: &WriteOptions) -> Progress {
        Progress {
            options: options.clone(),
            position: 0,
            behind: Vec::new(),
            templates: BTreeMap::new(),
            template_bytes: 0,
        }
    }

    /// Appends at least one node to `out`, and more until there are `about` new bytes. False if nothing was left.
    fn next(&mut self, document: &Document, out: &mut Vec<u8>, about: usize) -> bool {
        if self.position > document.len() {
            return false;
        }
        let options = &self.options;
        let end = out.len().saturating_add(about);
        if self.position == 0 {
            self.behind = document.write_root(options, out);
        }
        let depth = document.node_depth();
        while let Some(node) = document.nth(self.position) {
            if depth > 0 {
                if self.position > 0 {
                    out.push(b',');
                }
                new_line(out, options.indent, depth);
            }
            let top = node.top();
            if top.rows > 1 {
                if self.template_bytes > TEMPLATE_BYTES {
                    self.templates.clear();
                    self.template_bytes = 0;
                }
                let template = self.templates.entry(top.slot);
                template
                    .or_insert_with(|| {
                        let group = document.base.places.group(node.at().0 as usize);
                        let template = Template::new(document, group, options, depth);
                        self.template_bytes += template.size();
                        template
                    })
                    .fill(document, top, options.form, out);
            } else {
                document.write_value(top, options, depth, out);
            }
            self.position += 1;
            if out.len() >= end {
                break;
            }
        }
        if self.position == document.len() {
            if depth > 0 && self.position > 0 {
                new_line(out, options.indent, 1);
            }
            out.append(&mut self.behind);
            self.position += 1;
        }
        true
    }
}

/// The JSON of the nodes of a group without the strings and numbers in which they differ.
struct Template {
    bytes: Vec<u8>,
    /// For each such string or number, where it belongs in `bytes`, and its place in the pattern.
    leaves: Vec<(usize, u32)>,
}

impl Template {
    fn new(document: &Document, group: usize, options: &WriteOptions, depth: usize) -> Template {
        let top = document.base.groups[group];
        let (mut bytes, mut leaves) = (Vec::new(), Vec::new());
        document.walk(top, options, depth, &mut bytes, |bytes, leaf| {
            if document.is_equal_in_group(leaf) {
                document.write_leaf(leaf, options.form, bytes);
            } else {
                leaves.push((bytes.len(), leaf.slot));
            }
        });
        Template { bytes, leaves }
    }

    fn size(&self) -> usize {
        self.bytes.len() + size_of_val(&*self.leaves)
    }

    /// Appends the JSON of a node of the group.
    fn fill(&self, document: &Document, top: Spot, form: JsonForm, out: &mut Vec<u8>) {
        let mut copied = 0;
        for &(end, slot) in &self.leaves {
            out.extend_from_slice(&self.bytes[copied..end]);
            copied = end;
            document.write_leaf(Spot { slot, ..top }, form, out);
        }
        out.extend_from_slice(&self.bytes[copied..]);
    }
}

/// The JSON of a document in pieces, for a program that does other work between them.
///
/// Unstable: it can change before version 1.0.
///
/// ```
/// use spdx3_rs::{Document, WriteOptions};
///
/// let json = br#"{"@graph":[{"type":"Person"},{"type":"Person"}]}"#;
/// let document = Document::from_slice(json)?;
/// // The user can go on with `document` while its clone is written.
/// let mut pieces = document.clone().into_json_pieces(&WriteOptions::default());
/// let mut out = Vec::new();
/// while pieces.next(&mut out, 10) {}
/// assert_eq!(out, json);
/// # Ok::<(), spdx3_rs::ReadError>(())
/// ```
pub struct JsonPieces {
    document: Document,
    progress: Progress,
}

impl JsonPieces {
    /// Appends about `about` bytes to `out`, but always whole nodes. False if nothing was left.
    pub fn next(&mut self, out: &mut Vec<u8>, about: usize) -> bool {
        self.progress.next(&self.document, out, about)
    }
}

impl Document {
    /// Gives the JSON in pieces.
    ///
    /// Unstable: it can change before version 1.0.
    pub fn into_json_pieces(self, options: &WriteOptions) -> JsonPieces {
        JsonPieces {
            document: self,
            progress: Progress::new(options),
        }
    }

    /// Writes the document as JSON. See [`WriteOptions`].
    pub fn write_json(&self, options: &WriteOptions, mut to: impl io::Write) -> io::Result<()> {
        let mut progress = Progress::new(options);
        let mut out = Vec::new();
        while progress.next(self, &mut out, 1 << 16) {
            to.write_all(&out)?;
            out.clear();
        }
        Ok(())
    }

    /// Appends the root up to the inside of its `@graph`, and gives the rest.
    fn write_root(&self, options: &WriteOptions, out: &mut Vec<u8>) -> Vec<u8> {
        let Some(root) = &self.root else {
            return Vec::new();
        };
        let (root, top) = (&root.document, root.document.base.groups[0]);
        let key = root.keys.find("@graph");
        let graph = key.and_then(|key| root.member(top, key));
        let mut inside = out.len();
        root.walk(top, options, 0, out, |out, leaf| {
            root.write_leaf(leaf, options.form, out);
            if graph.is_some_and(|graph| graph.slot == leaf.slot) {
                inside = out.len() - 1;
            }
        });
        out.split_off(inside)
    }

    /// Appends the JSON of a value that stands inside `depth` objects and arrays.
    pub(crate) fn write_value(
        &self,
        value: Spot,
        options: &WriteOptions,
        depth: usize,
        out: &mut Vec<u8>,
    ) {
        self.walk(value, options, depth, out, |out, leaf| {
            self.write_leaf(leaf, options.form, out);
        });
    }

    /// Whether all nodes of a group have the same value as the first one.
    fn is_equal_in_group(&self, first: Spot) -> bool {
        let word = self.pattern[first.slot as usize];
        let rows = first.rows as usize;
        let start = first.first as usize + payload(word) * rows;
        !is_leaf(word) || self.base.values.is_constant(start..start + rows)
    }

    /// Appends a string, a number, true, false or an empty array.
    #[inline(always)]
    fn write_leaf(&self, leaf: Spot, form: JsonForm, out: &mut Vec<u8>) {
        let word = self.current_word(self.word(leaf));
        match kind(word) {
            TEXT | ID => {
                let (start, end) = self.parts(word);
                if kind(word) == ID
                    && payload(word) < self.base.tails.count
                    && self.base.has_plain_ids()
                {
                    out.push(b'"');
                    out.extend_from_slice(start);
                    out.extend_from_slice(end);
                    out.push(b'"');
                } else {
                    write_string(out, start, end);
                }
            }
            LITERAL => match (self.literal(word), form) {
                (text @ ("true" | "false"), _) | (text, JsonForm::Source) => {
                    out.extend_from_slice(text.as_bytes());
                }
                (number, JsonForm::JavaScript) => number::write_javascript(out, number),
            },
            _ => out.extend_from_slice(b"[]"),
        }
    }

    /// Appends the JSON of a value, and calls `leaf` for each part that `write_leaf` writes.
    fn walk(
        &self,
        mut value: Spot,
        options: &WriteOptions,
        depth: usize,
        out: &mut Vec<u8>,
        mut leaf: impl FnMut(&mut Vec<u8>, Spot),
    ) {
        // The values to come in each open object or array, and its closing bracket.
        let mut open: Vec<(Children<'_>, u8)> = Vec::new();
        loop {
            let word = self.pattern[value.slot as usize];
            let children = self.children(value);
            let is_empty = children.len() == 0;
            match kind(word) {
                NULL => out.extend_from_slice(b"null"),
                OBJECT if is_empty => out.extend_from_slice(b"{}"),
                OBJECT => {
                    out.push(b'{');
                    let sorts =
                        options.form == JsonForm::JavaScript && self.keys.has_index(payload(word));
                    let children = if sorts { children.sorted() } else { children };
                    open.push((children, b'}'));
                }
                ARRAY | GROWN if !is_empty => {
                    out.push(b'[');
                    open.push((children, b']'));
                }
                _ => leaf(out, value),
            }
            let mut is_first = matches!(kind(word), OBJECT | ARRAY | GROWN) && !is_empty;
            let key;
            (key, value) = loop {
                let Some((children, close)) = open.last_mut() else {
                    return;
                };
                if let Some(child) = children.next() {
                    break child;
                }
                let close = *close;
                open.pop();
                new_line(out, options.indent, depth + open.len());
                out.push(close);
                is_first = false;
            };
            if !is_first {
                out.push(b',');
            }
            new_line(out, options.indent, depth + open.len());
            if key != NONE {
                write_string(out, self.keys.bytes(key), b"");
                out.push(b':');
                if options.indent > 0 {
                    out.push(b' ');
                }
            }
        }
    }
}

/// Starts a line `depth` levels deep, if there is an indent.
fn new_line(out: &mut Vec<u8>, indent: u8, depth: usize) {
    if indent > 0 {
        out.push(b'\n');
        out.resize(out.len() + depth * usize::from(indent), b' ');
    }
}

/// `text` as a JSON string with its quotes.
///
/// ```
/// assert_eq!(spdx3_rs::json_string("a \"b\"\n"), r#""a \"b\"\n""#);
/// ```
pub fn json_string(text: &str) -> String {
    let mut out = Vec::with_capacity(text.len() + 2);
    write_string(&mut out, text.as_bytes(), b"");
    String::from_utf8(out).expect("the escapes are ASCII")
}

pub fn write_string(out: &mut Vec<u8>, start: &[u8], end: &[u8]) {
    out.push(b'"');
    escape(out, start);
    escape(out, end);
    out.push(b'"');
}

/// Appends the inside of a JSON string with the escapes of `JSON.stringify`. `text` is as in `Event`.
pub fn escape(out: &mut Vec<u8>, text: &[u8]) {
    let (mut at, mut copied) = (0, 0);
    loop {
        at = block::escape_stop(text, at);
        let Some(&byte) = text.get(at) else { break };
        let surrogate = byte == 0xed && text[at + 1] >= 0xa0;
        if byte == 0xed && !surrogate {
            at += 3;
            continue;
        }
        out.extend_from_slice(&text[copied..at]);
        let short = match byte {
            b'"' | b'\\' => Some(byte),
            8 => Some(b'b'),
            b'\t' => Some(b't'),
            b'\n' => Some(b'n'),
            12 => Some(b'f'),
            b'\r' => Some(b'r'),
            _ => None,
        };
        if let Some(short) = short {
            out.extend([b'\\', short]);
        } else {
            let unit = if surrogate {
                0xd000 | u16::from(text[at + 1] & 63) << 6 | u16::from(text[at + 2] & 63)
            } else {
                u16::from(byte)
            };
            out.extend_from_slice(format!("\\u{unit:04x}").as_bytes());
        }
        at += if surrogate { 3 } else { 1 };
        copied = at;
    }
    out.extend_from_slice(&text[copied..]);
}

/// The places in `keys` of the members to write, in their order. Of a repeated key only the last member counts, at the place of the first.
pub fn key_order(keys: &[impl AsRef<[u8]>], form: JsonForm) -> Vec<usize> {
    let key = |at: usize| keys[at].as_ref();
    let mut places: Vec<usize> = (0..keys.len()).collect();
    places.sort_by_key(|&at| key(at));
    let mut order: Vec<_> = places
        .chunk_by(|&a, &b| key(a) == key(b))
        .map(|same| {
            let index = match form {
                JsonForm::Source => None,
                JsonForm::JavaScript => array_index(key(same[0])),
            };
            ((index.is_none(), index, same[0]), same[same.len() - 1])
        })
        .collect();
    order.sort_unstable();
    order.into_iter().map(|(_, last)| last).collect()
}

/// The number of a key that JavaScript lists before the other keys.
pub fn array_index(key: &[u8]) -> Option<u32> {
    let index: u32 = std::str::from_utf8(key).ok()?.parse().ok()?;
    (index != u32::MAX && index.to_string().as_bytes() == key).then_some(index)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cases::{cases, fixtures};
    use crate::model::parse;
    use crate::read::ReadError;

    /// Each of 20 structures comes twice, and takes 1 MB as text.
    #[test]
    fn the_templates_do_not_grow_with_the_output() {
        let deep = |n| format!(r#"{{"k{n}":{}{n}{}}}"#, "[".repeat(100), "]".repeat(100));
        let nodes: Vec<_> = (0..40).map(|n| deep(n % 20)).collect();
        let json = format!(r#"{{"@graph":[{}]}}"#, nodes.join(","));
        let document = Document::from_slice(json.as_bytes()).unwrap();
        let options = WriteOptions::default().indent(100);
        let mut progress = Progress::new(&options);
        let mut out = Vec::new();
        while progress.next(&document, &mut out, 1) {
            let held: usize = progress.templates.values().map(Template::size).sum();
            assert!(held < TEMPLATE_BYTES + (2 << 20), "{held}");
        }
        assert!(out.len() > 5 * TEMPLATE_BYTES);
        let expected = rewrite(json.as_bytes(), JsonForm::Source, 100).unwrap();
        assert!(out == expected.as_bytes());
    }

    fn rewrite(input: &[u8], form: JsonForm, indent: u8) -> Result<String, ReadError> {
        Ok(parse(input)?.json(form, indent))
    }

    #[test]
    fn the_javascript_form_has_the_bytes_of_json_stringify() {
        for case in cases() {
            let Some(expected) = case.written else {
                continue;
            };
            let input = case.input.as_bytes();
            let written = [0, 2].map(|indent| rewrite(input, JsonForm::JavaScript, indent));
            assert_eq!(written, expected.map(Ok), "{}", case.input);
        }
    }

    #[test]
    fn the_source_form_keeps_numbers_order_and_all_that_a_reader_sees() {
        let input =
            br#"{"b": 1.0, "10": [1e400, -0, 12345678901234567890], "2": "\/\u0041", "b": 0.10}"#;
        assert_eq!(
            rewrite(input, JsonForm::Source, 0).unwrap(),
            r#"{"b":0.10,"10":[1e400,-0,12345678901234567890],"2":"/A"}"#
        );
        for (name, bytes) in fixtures() {
            let Ok(compact) = rewrite(&bytes, JsonForm::Source, 0) else {
                continue;
            };
            let indented = rewrite(&bytes, JsonForm::Source, 3).unwrap();
            assert!(indented.len() > compact.len(), "{name}");
            let again = rewrite(indented.as_bytes(), JsonForm::Source, 0).unwrap();
            assert_eq!(again, compact, "{name}");
        }
    }

    #[test]
    fn a_json_string_is_read_back_as_the_same_text() {
        let text = "a \"quote\" \\ \n \u{1} \u{7f} \u{d55c}\u{ae00} \u{1f600} \u{2028}";
        assert_eq!(
            json_string(text),
            "\"a \\\"quote\\\" \\\\ \\n \\u0001 \u{7f} \u{d55c}\u{ae00} \u{1f600} \u{2028}\""
        );
    }
}
