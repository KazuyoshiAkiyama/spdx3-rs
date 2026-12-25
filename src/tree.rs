// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A JSON value in memory. Only the tests use it.

use crate::number::write_javascript;
use crate::read::{Consumer, Event, Parser, ReadError};
use crate::write::{JsonForm, key_order, write_string};

#[derive(Clone, PartialEq, Debug)]
pub enum Tree {
    /// The members in the order of the input, repeated keys included.
    Object(Vec<(Vec<u8>, Tree)>),
    Array(Vec<Tree>),
    Text(Vec<u8>),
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
    /// The JSON of the value, with only the last value of a repeated key.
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
                let keys: Vec<_> = members.iter().map(|(key, _)| key).collect();
                for (place, at) in key_order(&keys, form).into_iter().enumerate() {
                    out.push(b"{,"[usize::from(place > 0)]);
                    out.extend_from_slice(inner.as_bytes());
                    write_string(out, &members[at].0, b"");
                    out.extend_from_slice(if indent.is_empty() { b":" } else { b": " });
                    members[at].1.write(form, indent, &inner, out);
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
            Tree::Text(text) => write_string(out, text, b""),
            Tree::Number(text) if form == JsonForm::JavaScript => write_javascript(out, text),
            Tree::Number(text) => out.extend_from_slice(text.as_bytes()),
            Tree::Bool(value) => out.extend_from_slice(value.to_string().as_bytes()),
            Tree::Null => out.extend_from_slice(b"null"),
        }
    }

    /// The last value under a key.
    pub fn get(&self, key: &str) -> Option<&Tree> {
        let Tree::Object(members) = self else {
            return None;
        };
        let mut members = members.iter().rev();
        members
            .find(|(other, _)| other == key.as_bytes())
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
    open: Vec<(Vec<u8>, Tree)>,
    key: Vec<u8>,
    root: Option<Tree>,
}

impl Builder {
    fn add(&mut self, key: Vec<u8>, value: Tree) {
        match self.open.last_mut() {
            Some((_, Tree::Object(members))) => members.push((key, value)),
            Some((_, Tree::Array(items))) => items.push(value),
            _ => self.root = Some(value),
        }
    }
}

impl Consumer for Builder {
    fn event(&mut self, event: Event<'_>) -> Result<(), ReadError> {
        let key = std::mem::take(&mut self.key);
        match event {
            Event::StartObject => self.open.push((key, Tree::Object(Vec::new()))),
            Event::StartArray => self.open.push((key, Tree::Array(Vec::new()))),
            Event::EndObject | Event::EndArray => {
                let (key, value) = self.open.pop().expect("the parser pairs the brackets");
                self.add(key, value);
            }
            Event::Key(text) => self.key = text.to_vec(),
            Event::Text(text) => self.add(key, Tree::Text(text.to_vec())),
            Event::Number(text) => self.add(key, Tree::Number(text.to_string())),
            Event::Bool(value) => self.add(key, Tree::Bool(value)),
            Event::Null => self.add(key, Tree::Null),
        }
        Ok(())
    }
}
