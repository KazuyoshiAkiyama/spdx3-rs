// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Turns the events of the parser into the tables of a document.

use std::collections::BTreeMap;
use std::io::Read;
use std::sync::{Arc, OnceLock};

use crate::column::Column;
use crate::intern::Interner;
use crate::limits::{ID_BYTES, NAME_BYTES, NAMES, NODES, PROPERTIES, VALUES};
use crate::read::{Consumer, Event, Limit, Parser, ReadError};
use crate::schema;
use crate::store::*;
use crate::write::{JsonForm, WriteOptions, array_index, key_order};

/// What a key says about the value under it.
#[derive(Clone, Copy, Default, PartialEq)]
pub enum Role {
    Type,
    /// `spdxId` or `@id`: the id of the object.
    Id,
    Reference,
    #[default]
    Other,
}

impl Role {
    fn holds_ids(self) -> bool {
        matches!(self, Role::Id | Role::Reference)
    }
}

/// The names of the properties, and the lists of keys that objects have.
#[derive(Clone)]
pub struct Keys {
    names: Interner,
    roles: Vec<Role>,
    /// The names with a lone surrogate, which `str` cannot hold.
    lossy: BTreeMap<u32, String>,
    shapes: Interner,
    facts: Vec<ShapeFacts>,
}

#[derive(Clone, Copy)]
struct ShapeFacts {
    repeats: bool,
    has_index: bool,
}

impl Keys {
    pub fn new() -> Keys {
        Keys {
            names: Interner::new(),
            roles: Vec::new(),
            lossy: BTreeMap::new(),
            shapes: Interner::new(),
            facts: Vec::new(),
        }
    }

    pub fn code(&mut self, name: &[u8]) -> Result<u32, Limit> {
        if name.len() > NAME_BYTES {
            return Err(Limit::NameBytes);
        }
        if self.len() == NAMES && self.names.find(name, 0).is_none() {
            return Err(Limit::Names);
        }
        let code = self.names.code(name, 0)?;
        if code as usize == self.roles.len() {
            let text = String::from_utf8_lossy(name);
            self.roles.push(match &*text {
                "type" => Role::Type,
                "spdxId" | "@id" => Role::Id,
                key if schema::is_reference(key) => Role::Reference,
                _ => Role::Other,
            });
            if let std::borrow::Cow::Owned(text) = text {
                self.lossy.insert(code, text);
            }
        }
        Ok(code)
    }

    pub fn len(&self) -> usize {
        self.names.len()
    }

    /// Takes in the names of other keys, but not their shapes.
    pub fn add_names(&mut self, other: &Keys) -> Result<(), Limit> {
        (0..other.len() as u32).try_for_each(|key| self.code(other.bytes(key)).map(drop))
    }

    pub fn find(&self, name: &str) -> Option<u32> {
        self.names.find(name.as_bytes(), 0)
    }

    pub fn role(&self, key: u32) -> Role {
        self.roles[key as usize]
    }

    pub fn bytes(&self, key: u32) -> &[u8] {
        self.names.text(key)
    }

    pub fn name(&self, key: u32) -> &str {
        match std::str::from_utf8(self.bytes(key)) {
            Ok(name) => name,
            Err(_) => &self.lossy[&key],
        }
    }

    /// The code of a list of keys, each as 4 bytes.
    pub fn shape(&mut self, keys: &[u8]) -> Result<u32, Limit> {
        if keys.len() > 4 * PROPERTIES {
            return Err(Limit::Properties);
        }
        let shape = self.shapes.code(keys, 0)?;
        if shape as usize == self.facts.len() {
            let mut keys: Vec<_> = keys_of(keys).collect();
            let has_index = keys
                .iter()
                .any(|&key| array_index(self.bytes(key)).is_some());
            keys.sort_unstable();
            self.facts.push(ShapeFacts {
                repeats: keys.windows(2).any(|pair| pair[0] == pair[1]),
                has_index,
            });
        }
        Ok(shape)
    }

    /// Takes away all names and shapes but the first ones.
    pub fn truncate(&mut self, names: usize, shapes: usize) {
        self.names.truncate(names);
        self.roles.truncate(names);
        self.lossy.split_off(&(names as u32));
        self.shapes.truncate(shapes);
        self.facts.truncate(shapes);
    }

    pub fn shape_count(&self) -> usize {
        self.shapes.len()
    }

    pub fn of_shape(&self, shape: usize) -> &[u8] {
        self.shapes.text(shape as u32)
    }

    /// Some key is there twice.
    pub fn repeats(&self, shape: usize) -> bool {
        self.facts[shape].repeats
    }

    /// Some key is an array index, which JavaScript lists first.
    pub fn has_index(&self, shape: usize) -> bool {
        self.facts[shape].has_index
    }
}

pub fn keys_of(shape: &[u8]) -> impl ExactSizeIterator<Item = u32> {
    shape
        .as_chunks()
        .0
        .iter()
        .map(|&key| u32::from_le_bytes(key))
}

/// Gives codes to the strings of a value.
pub trait Codes {
    fn keys(&mut self) -> &mut Keys;
    /// For strings that are no ids, for numbers, and for true and false.
    fn text(&mut self, text: &[u8]) -> Result<u32, Limit>;
    fn id(&mut self, text: &[u8]) -> Result<u32, Limit>;
}

/// One JSON value as cells, in the order of the text. The cell of an object or an array is followed by the number of its cells.
#[derive(Default)]
pub struct Cells {
    pub cells: Vec<u32>,
    open: Vec<Open>,
    /// The keys of the open objects, each as 4 bytes.
    keys: Vec<u8>,
    /// What the last key says about the values after it.
    role: Role,
    /// Some object has a key twice.
    repeats: bool,
}

struct Open {
    /// The place of its cell.
    at: usize,
    /// Where its keys start in `keys`, or None for an array.
    keys: Option<usize>,
    items: u32,
    role: Role,
}

impl Cells {
    /// For the value of a property.
    pub fn under(role: Role) -> Cells {
        Cells {
            role,
            ..Cells::default()
        }
    }

    pub fn depth(&self) -> usize {
        self.open.len()
    }

    /// Whether the value is whole after this event.
    pub fn event(&mut self, event: Event<'_>, codes: &mut impl Codes) -> Result<bool, Limit> {
        if self.cells.len() > VALUES {
            return Err(Limit::Values);
        }
        let word = match event {
            Event::Key(name) => {
                let from = self.open.last().and_then(|open| open.keys);
                if from.is_some_and(|from| self.keys.len() - from == 4 * PROPERTIES) {
                    return Err(Limit::Properties);
                }
                let key = codes.keys().code(name)?;
                self.role = codes.keys().role(key);
                self.keys.extend(key.to_le_bytes());
                return Ok(false);
            }
            Event::StartObject => return Ok(self.start(Some(self.keys.len()))),
            Event::StartArray => return Ok(self.start(None)),
            Event::EndObject | Event::EndArray => {
                let Some(open) = self.open.pop() else {
                    return Ok(true);
                };
                self.cells[open.at] = match open.keys {
                    None => cell(ARRAY, open.items),
                    Some(from) => {
                        let shape = codes.keys().shape(&self.keys[from..])?;
                        self.keys.truncate(from);
                        self.repeats |= codes.keys().repeats(shape as usize);
                        cell(OBJECT, shape)
                    }
                };
                self.cells[open.at + 1] = (self.cells.len() - open.at) as u32;
                self.role = open.role;
                return Ok(self.open.is_empty());
            }
            Event::Text(text) if self.role == Role::Id && text.len() > ID_BYTES => {
                return Err(Limit::IdBytes);
            }
            Event::Text(text) if self.role.holds_ids() => cell(ID, codes.id(text)?),
            Event::Text(text) => cell(TEXT, codes.text(text)?),
            Event::Number(text) => cell(LITERAL, codes.text(text.as_bytes())?),
            Event::Bool(value) => {
                cell(LITERAL, codes.text(if value { b"true" } else { b"false" })?)
            }
            Event::Null => cell(NULL, 0),
        };
        self.count_item();
        self.cells.push(word);
        Ok(self.open.is_empty())
    }

    fn start(&mut self, keys: Option<usize>) -> bool {
        self.count_item();
        self.open.push(Open {
            at: self.cells.len(),
            keys,
            items: 0,
            role: self.role,
        });
        if self.role == Role::Id {
            // What stands deeper is not the id of the object.
            self.role = Role::Reference;
        }
        self.cells.extend([0, 0]);
        false
    }

    fn count_item(&mut self) {
        if let Some(open) = self.open.last_mut() {
            open.items += 1;
        }
    }

    /// Of a repeated key only the last value stays, at the place of the first. Gives the number of values that went.
    pub fn drop_repeats(&mut self, keys: &mut Keys) -> Result<u64, Limit> {
        if !std::mem::take(&mut self.repeats) {
            return Ok(0);
        }
        let from = std::mem::take(&mut self.cells);
        self.copy_without_repeats(&from, 0, keys)
    }

    fn copy_without_repeats(
        &mut self,
        from: &[u32],
        at: usize,
        keys: &mut Keys,
    ) -> Result<u64, Limit> {
        let mut word = from[at];
        if !is_container(word) {
            self.cells.push(word);
            return Ok(0);
        }
        let (mut values, mut next) = (Vec::new(), at + 2);
        while next < after(from, at) {
            values.push(next);
            next = after(from, next);
        }
        let mut dropped = 0;
        if kind(word) == OBJECT && keys.repeats(payload(word)) {
            let shape = keys.of_shape(payload(word)).as_chunks::<4>().0.to_vec();
            let order = key_order(&shape, JsonForm::Source);
            dropped = (shape.len() - order.len()) as u64;
            values = order.iter().map(|&at| values[at]).collect();
            let shape: Vec<_> = order.iter().map(|&at| shape[at]).collect();
            word = cell(OBJECT, keys.shape(shape.as_flattened())?);
        }
        let start = self.cells.len();
        self.cells.extend([word, 0]);
        for at in values {
            dropped += self.copy_without_repeats(from, at, keys)?;
        }
        self.cells[start + 1] = (self.cells.len() - start) as u32;
        Ok(dropped)
    }
}

/// The strings of a document while it is read.
struct Interners {
    keys: Keys,
    texts: Interner,
    prefixes: Interner,
    /// The part of each id behind its last `/` or `#`, beside the code of the part before.
    tails: Interner,
    last_prefix: u32,
}

impl Codes for Interners {
    fn keys(&mut self) -> &mut Keys {
        &mut self.keys
    }

    fn text(&mut self, text: &[u8]) -> Result<u32, Limit> {
        self.texts.code(text, 0)
    }

    fn id(&mut self, text: &[u8]) -> Result<u32, Limit> {
        let (prefix, tail) = text.split_at(prefix_length(text));
        if self.last_prefix as usize == self.prefixes.len()
            || self.prefixes.text(self.last_prefix) != prefix
        {
            self.last_prefix = self.prefixes.code(prefix, 0)?;
        }
        self.tails.code(tail, self.last_prefix)
    }
}

/// Nodes on their way into a document. Nodes of one structure and type are a group.
struct Builder {
    codes: Interners,
    value: Cells,
    /// Each pattern once: the cells of a node with the numbers from 0 on in place of the strings, and behind them the cells of its type.
    patterns: Interner,
    pattern: Vec<u8>,
    /// Group -> the strings of each of its nodes.
    widths: Vec<u32>,
    group_of: Vec<u32>,
    /// The codes of the strings of all nodes, in the order of the text.
    leaves: Vec<u32>,
    /// The cells of all nodes.
    cells: usize,
    repeated_keys: u64,
}

impl Builder {
    fn new() -> Builder {
        Builder {
            codes: Interners {
                keys: Keys::new(),
                texts: Interner::new(),
                prefixes: Interner::new(),
                tails: Interner::new(),
                last_prefix: 0,
            },
            value: Cells::default(),
            patterns: Interner::new(),
            pattern: Vec::new(),
            widths: Vec::new(),
            group_of: Vec::new(),
            leaves: Vec::new(),
            cells: 0,
            repeated_keys: 0,
        }
    }

    /// Takes the events of nodes, one node after the other.
    fn event(&mut self, event: Event<'_>) -> Result<(), Limit> {
        if self.value.event(event, &mut self.codes)? {
            self.repeated_keys += self.value.drop_repeats(&mut self.codes.keys)?;
            self.add_node()?;
            self.value.cells.clear();
        }
        Ok(())
    }

    fn add_node(&mut self) -> Result<(), Limit> {
        let cells = &self.value.cells;
        let first = self.leaves.len();
        self.pattern.clear();
        let mut at = 0;
        while let Some(&word) = cells.get(at) {
            at += 1;
            if is_container(word) {
                self.pattern.extend(word.to_le_bytes());
                self.pattern.extend(cells[at].to_le_bytes());
                at += 1;
            } else if is_leaf(word) {
                let number = (self.leaves.len() - first) as u32;
                self.pattern.extend(cell(kind(word), number).to_le_bytes());
                self.leaves.push(payload(word) as u32);
            } else {
                self.pattern.extend(word.to_le_bytes());
            }
        }
        let mut at = 2;
        for key in keys_of(self.codes.keys.of_shape(payload(cells[0]))) {
            let end = after(cells, at);
            if self.codes.keys.role(key) == Role::Type {
                self.pattern
                    .extend(cells[at..end].iter().flat_map(|word| word.to_le_bytes()));
            }
            at = end;
        }
        self.cells += cells.len();
        if self.cells > VALUES {
            return Err(Limit::Values);
        }
        let group = self.patterns.code(&self.pattern, 0)?;
        if group as usize == self.widths.len() {
            self.widths.push((self.leaves.len() - first) as u32);
        }
        self.group_of.push(group);
        Ok(())
    }

    fn finish(self) -> Document {
        let mut rows = vec![0; self.widths.len()];
        for &group in &self.group_of {
            rows[group as usize] += 1;
        }
        let (pattern, starts, _) = self.patterns.into_parts();
        let mut sum = 0;
        let mut groups = Vec::with_capacity(rows.len());
        for ((&rows, width), start) in rows.iter().zip(self.widths).zip(starts) {
            groups.push(Spot {
                slot: start / 4,
                first: sum,
                rows,
            });
            sum += rows * width;
        }
        // Each string of the pattern has a column in `values`, with a row for each node of the group.
        let mut values = vec![0; self.leaves.len()];
        let mut next: Vec<_> = groups.iter().map(|group| group.first as usize).collect();
        let mut leaves = &self.leaves[..];
        for &group in &self.group_of {
            let group = group as usize;
            let end = groups.get(group + 1).map_or(sum, |group| group.first);
            let width = (end - groups[group].first) / rows[group];
            let (row, rest) = leaves.split_at(width as usize);
            for (column, &leaf) in row.iter().enumerate() {
                values[next[group] + column * rows[group] as usize] = leaf;
            }
            next[group] += 1;
            leaves = rest;
        }
        let codes = self.codes;
        let (tails, prefix_of) = Strings::of_ids(codes.tails);
        let base = Base {
            places: Places::new(&self.group_of, groups.len()),
            groups,
            values: values.into_iter().collect(),
            texts: Strings::new(codes.texts),
            tails,
            prefix_of,
            prefixes: Strings::new(codes.prefixes),
            plain_ids: OnceLock::new(),
        };
        let pattern = pattern.as_chunks().0.iter();
        let pattern = pattern.map(|&word| u32::from_le_bytes(word)).collect();
        Document::from_base(base, codes.keys, pattern, self.cells)
    }
}

impl Strings {
    fn new(interner: Interner) -> Strings {
        Strings::of_ids(interner).0
    }

    fn of_ids(interner: Interner) -> (Strings, Column) {
        let (mut bytes, starts, besides) = interner.into_parts();
        bytes.shrink_to_fit();
        let strings = Strings {
            count: starts.len() - 1,
            starts: starts.into_iter().collect(),
            bytes,
        };
        (strings, besides.into_iter().collect())
    }
}

#[derive(Clone, Copy, PartialEq)]
enum At {
    Start,
    /// In the root, outside of `@graph`.
    Root,
    /// Behind the key `@graph`.
    GraphKey,
    Graph,
}

/// Keeps the root apart from the nodes in its `@graph`. Without a `@graph`, the root is the node.
struct RootBuilder {
    at: At,
    root: Builder,
    has_type: bool,
    has_graph: bool,
    nodes: Builder,
}

impl RootBuilder {
    /// The names of the root and of the nodes count together, so both use one table.
    fn swap_keys(&mut self) {
        std::mem::swap(&mut self.root.codes.keys, &mut self.nodes.codes.keys);
    }
}

impl Consumer for RootBuilder {
    fn event(&mut self, event: Event<'_>, offset: u64) -> Result<(), ReadError> {
        let past = |limit| ReadError::TooLarge { limit, offset };
        match (self.at, event) {
            (At::Start, Event::StartObject) => self.at = At::Root,
            (At::Start, _) => return Err(ReadError::RootNotObject),
            (At::Root, Event::Key(name)) if self.root.value.depth() == 1 => {
                self.has_type |= name == b"type";
                if name == b"@graph" {
                    self.at = At::GraphKey;
                }
            }
            (At::Root, _) => {}
            (At::GraphKey, Event::StartArray) => {
                self.at = At::Graph;
                self.has_graph = true;
                self.swap_keys();
            }
            (At::GraphKey, _) => return Err(ReadError::GraphNotArray),
            (At::Graph, event) if self.nodes.value.depth() > 0 => {
                return self.nodes.event(event).map_err(past);
            }
            (At::Graph, Event::StartObject) if self.nodes.group_of.len() == NODES => {
                return Err(past(Limit::Nodes));
            }
            (At::Graph, Event::StartObject) => return self.nodes.event(event).map_err(past),
            (At::Graph, Event::EndArray) => {
                self.at = At::Root;
                self.swap_keys();
            }
            (At::Graph, _) => {
                let position = self.nodes.group_of.len() as u64;
                return Err(ReadError::NodeNotObject { position });
            }
        }
        if event == Event::EndObject && self.root.value.depth() == 1 {
            let keys = &self.root.value.keys;
            let mut keys: Vec<_> = keys_of(keys).collect();
            keys.sort_unstable();
            if keys.windows(2).any(|pair| pair[0] == pair[1]) {
                return Err(ReadError::RepeatedRootKey);
            }
            if !self.has_graph && !self.has_type {
                return Err(ReadError::NoGraphOrType);
            }
        }
        self.root.event(event).map_err(past)
    }
}

/// Reads a document that arrives in pieces.
///
/// ```
/// use spdx3_rs::Reader;
///
/// let mut reader = Reader::new().max_bytes(1_000_000);
/// reader.push(br#"{"@graph": [{"type": "Pers"#)?;
/// reader.push(br#"on", "spdxId": "urn:a"}]}"#)?;
/// let document = reader.finish()?;
/// assert!(document.get("urn:a").is_some());
/// # Ok::<(), spdx3_rs::ReadError>(())
/// ```
pub struct Reader {
    parser: Parser,
    builder: RootBuilder,
    bytes: u64,
    max_bytes: u64,
    failed: bool,
}

impl Default for Reader {
    fn default() -> Reader {
        Reader::new()
    }
}

impl Reader {
    /// A reader that has read nothing.
    pub fn new() -> Reader {
        Reader {
            parser: Parser::new(),
            builder: RootBuilder {
                at: At::Start,
                root: Builder::new(),
                has_type: false,
                has_graph: false,
                nodes: Builder::new(),
            },
            bytes: 0,
            max_bytes: u64::MAX,
            failed: false,
        }
    }

    /// Sets the longest input that is read. Without it there is no such limit.
    ///
    /// This does not bound the memory, which can be many times the size of the text.
    pub fn max_bytes(mut self, bytes: u64) -> Reader {
        self.max_bytes = bytes;
        self
    }

    /// Reads the next piece of the text. A piece can end anywhere, also inside a character.
    ///
    /// After an error, each further call gives [`ReadError::Failed`].
    pub fn push(&mut self, chunk: &[u8]) -> Result<(), ReadError> {
        if self.failed {
            return Err(ReadError::Failed);
        }
        self.bytes += chunk.len() as u64;
        let read = if self.bytes > self.max_bytes {
            Err(ReadError::TooLarge {
                limit: Limit::InputBytes,
                offset: self.max_bytes,
            })
        } else {
            self.parser.push(chunk, &mut self.builder)
        };
        self.failed = read.is_err();
        read
    }

    /// Ends the text and gives the document.
    pub fn finish(mut self) -> Result<Document, ReadError> {
        self.push(b"")?;
        let counts = self.parser.finish(&mut self.builder)?;
        let RootBuilder {
            root,
            mut nodes,
            has_graph,
            ..
        } = self.builder;
        let repeated_keys = root.repeated_keys + nodes.repeated_keys;
        let mut document = root.finish();
        if has_graph {
            nodes.codes.keys = document.keys.clone();
            let root = Root::new(document);
            document = nodes.finish();
            document.root = Some(Arc::new(root));
        }
        document.report = ReadReport {
            replaced_utf8: counts.replaced_utf8,
            inexact_numbers: counts.inexact_numbers,
            repeated_keys,
            standard_context: document.has_standard_context(),
        };
        Ok(document)
    }
}

impl Document {
    /// Reads a document from a file, a socket or another source of bytes.
    ///
    /// ```
    /// use spdx3_rs::Document;
    ///
    /// let json = r#"{"@graph": [{"type": "Person", "spdxId": "urn:a"}]}"#;
    /// assert_eq!(Document::read(json.as_bytes())?.len(), 1);
    /// # Ok::<(), spdx3_rs::ReadError>(())
    /// ```
    pub fn read(mut input: impl Read) -> Result<Document, ReadError> {
        let mut reader = Reader::new();
        let mut chunk = vec![0; 1 << 16];
        loop {
            match input.read(&mut chunk) {
                Ok(0) => return reader.finish(),
                Ok(length) => reader.push(&chunk[..length])?,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => return Err(ReadError::Io(error)),
            }
        }
    }

    /// Reads a document that is in memory.
    pub fn from_slice(json: &[u8]) -> Result<Document, ReadError> {
        let mut reader = Reader::new();
        reader.push(json)?;
        reader.finish()
    }

    /// The same document without what edits left behind.
    pub(crate) fn rebuilt(&self) -> Document {
        const WITHIN: &str = "a document stays within what the reader accepts";
        let mut reader = Reader::new();
        let mut json = Vec::new();
        let mut pieces = self.clone().into_json_pieces(&WriteOptions::default());
        while pieces.next(&mut json, 1 << 16) {
            reader.push(&json).expect(WITHIN);
            json.clear();
        }
        let mut document = reader.finish().expect(WITHIN);
        document.report = self.report.clone();
        document
    }
}
