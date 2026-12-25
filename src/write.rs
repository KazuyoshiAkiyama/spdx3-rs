// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Writes events as JSON.

use crate::block;
use crate::number;
use crate::read::Event;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum JsonForm {
    /// Numbers with the digits of the input, keys in the order of the input.
    #[default]
    Source,
    /// The bytes of `JSON.stringify(JSON.parse(input))` of JavaScript.
    JavaScript,
}

/// Writes one JSON value. The caller puts the keys of an object into the order of `key_order`.
pub struct Writer {
    /// The caller may take the bytes at any time.
    pub out: Vec<u8>,
    form: JsonForm,
    /// Spaces for each level. With 0 the text has no white space. With more, deep nesting can make it 2,000 times as long as the input.
    indent: u8,
    depth: usize,
    /// What stands before the next value or key.
    before: Before,
}

#[derive(Clone, Copy, PartialEq)]
enum Before {
    /// The start of the text, or a key.
    Nothing,
    OpenBracket,
    Value,
}

impl Writer {
    pub fn new(form: JsonForm, indent: u8) -> Writer {
        Writer {
            out: Vec::new(),
            form,
            indent,
            depth: 0,
            before: Before::Nothing,
        }
    }

    pub fn event(&mut self, event: Event<'_>) {
        if let Event::EndObject | Event::EndArray = event {
            self.depth -= 1;
            if self.before == Before::Value {
                self.new_line();
            }
        } else {
            if self.before == Before::Value {
                self.out.push(b',');
            }
            if self.before != Before::Nothing {
                self.new_line();
            }
        }
        self.before = Before::Value;
        match event {
            Event::StartObject => self.open(b'{'),
            Event::StartArray => self.open(b'['),
            Event::EndObject => self.out.push(b'}'),
            Event::EndArray => self.out.push(b']'),
            Event::Key(key) => {
                write_string(&mut self.out, key);
                self.out.push(b':');
                if self.indent > 0 {
                    self.out.push(b' ');
                }
                self.before = Before::Nothing;
            }
            Event::Text(text) => write_string(&mut self.out, text),
            Event::Number(text) => match self.form {
                JsonForm::Source => self.out.extend_from_slice(text.as_bytes()),
                JsonForm::JavaScript => number::write_javascript(&mut self.out, text),
            },
            Event::Bool(true) => self.out.extend_from_slice(b"true"),
            Event::Bool(false) => self.out.extend_from_slice(b"false"),
            Event::Null => self.out.extend_from_slice(b"null"),
        }
    }

    fn open(&mut self, bracket: u8) {
        self.out.push(bracket);
        self.depth += 1;
        self.before = Before::OpenBracket;
    }

    fn new_line(&mut self) {
        if self.indent > 0 {
            self.out.push(b'\n');
            let spaces = self.depth * usize::from(self.indent);
            self.out.resize(self.out.len() + spaces, b' ');
        }
    }
}

/// `text` as a JSON string with its quotes.
///
/// ```
/// assert_eq!(spdx3_rs::json_string("a \"b\"\n"), r#""a \"b\"\n""#);
/// ```
pub fn json_string(text: &str) -> String {
    let mut out = Vec::with_capacity(text.len() + 2);
    write_string(&mut out, text.as_bytes());
    String::from_utf8(out).expect("the escapes are ASCII")
}

fn write_string(out: &mut Vec<u8>, text: &[u8]) {
    out.push(b'"');
    escape(out, text);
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
fn array_index(key: &[u8]) -> Option<u32> {
    let index: u32 = std::str::from_utf8(key).ok()?.parse().ok()?;
    (index != u32::MAX && index.to_string().as_bytes() == key).then_some(index)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cases::{cases, fixtures};
    use crate::read::{Consumer, Parser, ReadError};
    use crate::tree::{Tree, parse};

    /// Copies a text without a change of the order.
    impl Consumer for Writer {
        fn event(&mut self, event: Event<'_>) -> Result<(), ReadError> {
            Writer::event(self, event);
            Ok(())
        }
    }

    fn write_tree(writer: &mut Writer, tree: &Tree) {
        match tree {
            Tree::Object(members) => {
                writer.event(Event::StartObject);
                let keys: Vec<_> = members.iter().map(|(key, _)| key).collect();
                for at in key_order(&keys, writer.form) {
                    writer.event(Event::Key(&members[at].0));
                    write_tree(writer, &members[at].1);
                }
                writer.event(Event::EndObject);
            }
            Tree::Array(items) => {
                writer.event(Event::StartArray);
                items.iter().for_each(|item| write_tree(writer, item));
                writer.event(Event::EndArray);
            }
            Tree::Text(text) => writer.event(Event::Text(text)),
            Tree::Number(text) => writer.event(Event::Number(text)),
            Tree::Bool(value) => writer.event(Event::Bool(*value)),
            Tree::Null => writer.event(Event::Null),
        }
    }

    fn rewrite(input: &[u8], form: JsonForm, indent: u8) -> Result<String, ReadError> {
        let tree = parse(input)?;
        let mut writer = Writer::new(form, indent);
        write_tree(&mut writer, &tree);
        Ok(String::from_utf8(writer.out).unwrap())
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
            let copy = |input: &[u8], indent| {
                let (mut parser, mut writer) =
                    (Parser::new(), Writer::new(JsonForm::Source, indent));
                parser.push(input, &mut writer).ok()?;
                parser.finish(&mut writer).ok()?;
                Some(writer.out)
            };
            let Some(compact) = copy(&bytes, 0) else {
                continue;
            };
            let indented = copy(&bytes, 3).unwrap();
            assert!(indented.len() > compact.len(), "{name}");
            assert_eq!(copy(&indented, 0), Some(compact), "{name}");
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
