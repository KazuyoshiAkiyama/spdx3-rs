// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A JSON value in memory. The library does not contain it: the tests and `xtask` use it.

use crate::read::{Consumer, Event, Parser, ReadError};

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
