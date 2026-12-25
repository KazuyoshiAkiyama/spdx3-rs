// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A JSON value in memory. Only the tests use it.

use crate::read::{Consumer, Event, Parser, ReadError};
use crate::write::{JsonForm, Writer, key_order};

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
        let mut writer = Writer::new(form, indent);
        self.write(&mut writer, form);
        String::from_utf8(writer.out).unwrap()
    }

    fn write(&self, writer: &mut Writer, form: JsonForm) {
        match self {
            Tree::Object(members) => {
                writer.event(Event::StartObject);
                let keys: Vec<_> = members.iter().map(|(key, _)| key).collect();
                for at in key_order(&keys, form) {
                    writer.event(Event::Key(&members[at].0));
                    members[at].1.write(writer, form);
                }
                writer.event(Event::EndObject);
            }
            Tree::Array(items) => {
                writer.event(Event::StartArray);
                items.iter().for_each(|item| item.write(writer, form));
                writer.event(Event::EndArray);
            }
            Tree::Text(text) => writer.event(Event::Text(text, b"")),
            Tree::Number(text) => writer.event(Event::Number(text)),
            Tree::Bool(value) => writer.event(Event::Bool(*value)),
            Tree::Null => writer.event(Event::Null),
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
            Event::Text(text, _) => self.add(key, Tree::Text(text.to_vec())),
            Event::Number(text) => self.add(key, Tree::Number(text.to_string())),
            Event::Bool(value) => self.add(key, Tree::Bool(value)),
            Event::Null => self.add(key, Tree::Null),
        }
        Ok(())
    }
}
