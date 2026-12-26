// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Changes of a document, and the way back.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, OnceLock};

use crate::build::{Cells, Codes, Keys, Role};
use crate::find::WrongRevision;
use crate::limits::{DEPTH, ID_BYTES, NODES, STRINGS, TEXT_BYTES, TYPES, VALUES};
use crate::read::{Consumer, Event, Limit, Parser, ReadError};
use crate::store::*;
use crate::value::NodeId;

/// A list of changes that a document makes together, or not at all.
///
/// Values are given as JSON; [`json_string`](crate::json_string) makes the JSON of a string. A wrong one is an error of [`Document::apply`]. A lone surrogate in it, such as `\ud800`, becomes U+FFFD.
///
/// ```
/// use spdx3_rs::{Change, Document, json_string};
///
/// let json = br#"{"@graph": [{"type": "Person", "spdxId": "urn:a", "name": "Ann"}]}"#;
/// let mut document = Document::from_slice(json)?;
/// let ann = document.get("urn:a").unwrap().at();
///
/// let mut change = Change::new();
/// change.set(ann, "name", &json_string("Ann \"A.\" Lee")).unset(ann, "comment");
/// change.append(r#"{"type": "Person", "spdxId": "urn:b", "name": "Bo"}"#);
/// let mut undo = document.apply(change)?;
/// assert_eq!(document.node(ann).unwrap().object().text("name").unwrap(), "Ann \"A.\" Lee");
///
/// document.revert(&mut undo)?;
/// assert_eq!(document.len(), 1);
/// document.revert(&mut undo)?; // Now this is the redo.
/// assert_eq!(document.len(), 2);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone, Default)]
pub struct Change(Vec<Operation>);

#[derive(Debug, Clone)]
enum Operation {
    Root(String),
    Append(String),
    Node(NodeId, Edit),
}

#[derive(Debug, Clone)]
enum Edit {
    Set(String, String),
    Unset(String),
    Insert(String, String),
    Replace(String),
    Remove,
    Rename(String),
}

impl Change {
    /// No change yet.
    pub fn new() -> Change {
        Change::default()
    }

    fn add(&mut self, at: NodeId, edit: Edit) -> &mut Change {
        self.0.push(Operation::Node(at, edit));
        self
    }

    /// Replaces the root object, but not its nodes: `json` has an empty `@graph`, as in [`Document::root_json`].
    pub fn root(&mut self, json: &str) -> &mut Change {
        self.0.push(Operation::Root(json.into()));
        self
    }

    /// Sets a property of a node. A new one comes last. If it is the id, the references to it stay: [`Change::rename`] moves them.
    pub fn set(&mut self, at: NodeId, key: &str, json: &str) -> &mut Change {
        self.add(at, Edit::Set(key.into(), json.into()))
    }

    /// Takes a property of a node away, if it is there.
    pub fn unset(&mut self, at: NodeId, key: &str) -> &mut Change {
        self.add(at, Edit::Unset(key.into()))
    }

    /// Puts one more item at the end of an array. A property that is missing becomes an array with the item, and one that is no array becomes an array with its value and the item.
    pub fn insert(&mut self, at: NodeId, key: &str, json: &str) -> &mut Change {
        self.add(at, Edit::Insert(key.into(), json.into()))
    }

    /// Replaces the object of a node. The node keeps its place and its number.
    pub fn replace(&mut self, at: NodeId, json: &str) -> &mut Change {
        self.add(at, Edit::Replace(json.into()))
    }

    /// Puts a node at the end of `@graph`. [`Undo::changed`] tells its number.
    pub fn append(&mut self, json: &str) -> &mut Change {
        self.0.push(Operation::Append(json.into()));
        self
    }

    /// Removes a node. References to it stay.
    pub fn remove(&mut self, at: NodeId) -> &mut Change {
        self.add(at, Edit::Remove)
    }

    /// Gives a node another id, and moves all references to it. Every node with the old id gets the new one. If a node has the new id already, the references name the first of both.
    pub fn rename(&mut self, at: NodeId, id: &str) -> &mut Change {
        self.add(at, Edit::Rename(id.into()))
    }
}

/// The way back from a change, and after [`Document::revert`] the way forward again. See [`Change`].
pub struct Undo {
    /// The document that it belongs to.
    identity: u64,
    /// The state of the document that it needs, and the one that it leads to.
    from: Revision,
    to: Revision,
    changed: Vec<NodeId>,
    /// What the maps of the document had for each changed key, None for no entry.
    edited: BTreeMap<u32, Option<u32>>,
    renamed: BTreeMap<u32, Option<u32>>,
    root: Option<Arc<Root>>,
}

impl Undo {
    /// The nodes that the operations on nodes were for, in their order. So an append tells the number of its node.
    pub fn changed(&self) -> &[NodeId] {
        &self.changed
    }
}

impl fmt::Debug for Undo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Undo({:?})", self.changed)
    }
}

/// A state of a document. Equal ones mean equal content, and no other state ever gets the same.
///
/// Unstable: it can change before version 1.0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Revision(u64);

impl Revision {
    pub(crate) fn next() -> Revision {
        Revision(unique())
    }
}

/// Why a change was not made. The document is as before.
#[derive(Debug)]
#[non_exhaustive]
pub enum EditError {
    /// The JSON of an operation cannot be used.
    Json {
        /// The number of the operation in the change, from 0 on.
        operation: usize,
        /// What is wrong with the JSON.
        error: ReadError,
    },
    /// The JSON of an operation is past a limit, or the document would be.
    TooLarge {
        /// The number of the operation in the change, from 0 on.
        operation: usize,
        /// The limit.
        limit: Limit,
    },
    /// The node of an operation is not there.
    NoNode {
        /// The number of the operation in the change, from 0 on.
        operation: usize,
        /// The number of the node.
        at: NodeId,
    },
    /// The document is one object without `@graph`. So nodes cannot come or go, and the object keeps its `type` and gets no property `@graph`. [`Change::root`] gives the document a `@graph`.
    NoGraph {
        /// The number of the operation in the change, from 0 on.
        operation: usize,
    },
    /// The JSON of [`Change::root`] has no `@graph`, or one with nodes.
    NoEmptyGraph {
        /// The number of the operation in the change, from 0 on.
        operation: usize,
    },
    /// The [`Undo`] is for another state or another document.
    WrongRevision,
}

impl fmt::Display for EditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EditError::Json { operation, error } => write!(f, "operation {operation}: {error}"),
            EditError::TooLarge { operation, limit } => write!(f, "operation {operation}: {limit}"),
            EditError::NoNode { operation, at } => {
                write!(f, "operation {operation}: there is no node {}", at.0)
            }
            EditError::NoGraph { operation } => {
                write!(f, "operation {operation}: the document has no @graph")
            }
            EditError::NoEmptyGraph { operation } => {
                write!(f, "operation {operation}: the root has no empty @graph")
            }
            EditError::WrongRevision => WrongRevision.fmt(f),
        }
    }
}

impl std::error::Error for EditError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            EditError::Json { error, .. } => Some(error),
            _ => None,
        }
    }
}

/// The strings of an edit go behind those that were read.
impl Codes for Document {
    fn keys(&mut self) -> &mut Keys {
        &mut self.keys
    }

    fn text(&mut self, text: &[u8]) -> Result<u32, Limit> {
        let code = self.base.texts.count + self.more_texts.len();
        self.check_room(code, text)?;
        self.more_texts.push(string_of(text));
        Ok(code as u32)
    }

    fn id(&mut self, text: &[u8]) -> Result<u32, Limit> {
        if let Some(code) = self.find_id(text) {
            return Ok(code);
        }
        self.check_room(self.id_count(), text)?;
        Ok(self.add_id(text))
    }
}

/// Makes the cells of one value for a document.
struct ValueReader<'a> {
    cells: Cells,
    document: &'a mut Document,
}

impl Consumer for ValueReader<'_> {
    fn event(&mut self, event: Event<'_>, offset: u64) -> Result<(), ReadError> {
        self.cells.event(event, offset, self.document).map(drop)
    }
}

/// Puts a value into a map, or takes one away with None. Gives what was there.
fn put(map: &mut BTreeMap<u32, u32>, key: u32, value: Option<u32>) -> Option<u32> {
    match value {
        Some(value) => map.insert(key, value),
        None => map.remove(&key),
    }
}

impl Document {
    /// Makes a change, and gives the way back.
    ///
    /// The first change that names an id, and the first call for ids or links after any change, take time in proportion to the document. So put changes that belong together into one [`Change`].
    ///
    /// A change that is refused leaves nothing in the document. What another one brought stays in memory after [`Document::revert`], which can make it again. The JSON and the image of the document are without it.
    pub fn apply(&mut self, change: Change) -> Result<Undo, EditError> {
        let mut undo = Undo {
            identity: self.identity.number(),
            from: Revision::next(),
            to: self.revision,
            changed: Vec::new(),
            edited: BTreeMap::new(),
            renamed: BTreeMap::new(),
            root: self.root.clone(),
        };
        let before = self.sizes();
        for (operation, change) in change.0.into_iter().enumerate() {
            if let Err(error) = self.operate(change, &mut undo) {
                self.exchange(&mut undo);
                self.cut(before);
                self.enter_state(undo.to);
                return Err(match error {
                    Refusal::Json(error) => EditError::Json { operation, error },
                    Refusal::TooLarge(limit) => EditError::TooLarge { operation, limit },
                    Refusal::NoNode(at) => EditError::NoNode { operation, at },
                    Refusal::NoGraph => EditError::NoGraph { operation },
                    Refusal::NoEmptyGraph => EditError::NoEmptyGraph { operation },
                });
            }
        }
        self.enter_state(undo.from);
        self.is_as_read = false;
        Ok(undo)
    }

    /// Takes a change back, or makes it again if it was taken back. Changes are taken back in the opposite order.
    ///
    /// After an error, neither the document nor `undo` has changed.
    pub fn revert(&mut self, undo: &mut Undo) -> Result<(), EditError> {
        if undo.identity != self.identity.number() || undo.from != self.revision {
            return Err(EditError::WrongRevision);
        }
        self.exchange(undo);
        std::mem::swap(&mut undo.from, &mut undo.to);
        self.enter_state(undo.from);
        Ok(())
    }

    /// The present state. [`Document::revert`] brings the old one back.
    ///
    /// Unstable: it can change before version 1.0.
    pub fn revision(&self) -> Revision {
        self.revision
    }

    /// The sizes of what edits add to.
    pub(crate) fn sizes(&self) -> [usize; 10] {
        [
            self.pattern.len(),
            self.cells,
            self.moved_values.len(),
            self.grown.len(),
            self.more_texts.len(),
            self.more_ids.len(),
            self.more_bytes,
            self.keys.len(),
            self.keys.shape_count(),
            self.node_count as usize,
        ]
    }

    /// Takes away what a refused change added.
    fn cut(&mut self, sizes: [usize; 10]) {
        let [
            pattern,
            cells,
            moved_values,
            grown,
            more_texts,
            more_ids,
            more_bytes,
            names,
            shapes,
            node_count,
        ] = sizes;
        self.pattern.truncate(pattern);
        self.cells = cells;
        self.moved_values.truncate(moved_values);
        self.grown.truncate(grown);
        self.more_texts.truncate(more_texts);
        if more_ids < self.more_ids.len() {
            self.more_ids.truncate(more_ids);
            self.id_table = OnceLock::new();
        }
        self.more_bytes = more_bytes;
        self.keys.truncate(names, shapes);
        self.node_count = node_count as u32;
        self.edited.split_off(&self.node_count);
    }

    fn exchange(&mut self, undo: &mut Undo) {
        for (&node, state) in &mut undo.edited {
            *state = put(&mut self.edited, node, *state);
        }
        for (&id, state) in &mut undo.renamed {
            *state = put(&mut self.renamed, id, *state);
        }
        std::mem::swap(&mut self.root, &mut undo.root);
    }

    fn enter_state(&mut self, revision: Revision) {
        self.revision = revision;
        self.index.take();
        let removed = self.edited.iter().filter(|&(_, &slot)| slot == NONE);
        self.removed = removed.map(|(&node, _)| node).collect();
    }

    fn operate(&mut self, operation: Operation, undo: &mut Undo) -> Result<(), Refusal> {
        let (at, edit) = match operation {
            Operation::Root(json) => {
                let read = Document::from_slice(json.as_bytes())?;
                if read.root.is_none() || !read.is_empty() {
                    return Err(Refusal::NoEmptyGraph);
                }
                if self.root.is_none() {
                    for node in self.nodes() {
                        self.check_depth(node.top(), read.node_depth())?;
                    }
                }
                self.keys.add_names(&read.keys)?;
                self.root = read.root;
                return Ok(());
            }
            Operation::Append(json) => {
                self.root.as_ref().ok_or(Refusal::NoGraph)?;
                let node = self.node_count;
                if node as usize >= NODES {
                    return Err(Limit::Nodes.into());
                }
                let slot = self.object(&json)?;
                self.node_count += 1;
                undo.changed.push(NodeId(node));
                undo.edited.insert(node, Some(NONE));
                self.edited.insert(node, slot);
                return Ok(());
            }
            Operation::Node(at, edit) => (at, edit),
        };
        let top = self.top(at.0).ok_or(Refusal::NoNode(at))?;
        undo.changed.push(at);
        let depth = self.node_depth() + 1;
        let slot = match edit {
            Edit::Set(key, json) => {
                let role = self.role_of(&key)?;
                let value = self.read_value(role, &json, depth)?;
                self.with_member(top, &key, Some(value))?
            }
            // So a name that is not there needs no room.
            Edit::Unset(key) if self.named(top, &key).is_none() => return Ok(()),
            Edit::Unset(key) => self.with_member(top, &key, None)?,
            Edit::Insert(key, json) => {
                let role = self.role_of(&key)?;
                let last = self.read_value(role.inside(), &json, depth + 1)?;
                let before = match self.named(top, &key) {
                    Some(value) => {
                        if kind(self.word(value)) == OBJECT {
                            self.check_depth(value, depth + 1)?;
                        }
                        value
                    }
                    None => self.push_cells(&[cell(ARRAY, 0), 2])?,
                };
                self.grown.push(Grown { before, last });
                let grown = self.push_cells(&[cell(GROWN, self.grown.len() as u32 - 1)])?;
                if role == Role::Type && self.children(grown).len() > TYPES {
                    return Err(Limit::Types.into());
                }
                self.with_member(top, &key, Some(grown))?
            }
            Edit::Replace(json) => self.object(&json)?,
            Edit::Remove => {
                self.root.as_ref().ok_or(Refusal::NoGraph)?;
                NONE
            }
            Edit::Rename(id) => return self.rename(at, top, &id, undo),
        };
        if self.root.is_none() && !self.can_be_root(Spot::own(slot)) {
            return Err(Refusal::NoGraph);
        }
        let before = put(&mut self.edited, at.0, Some(slot));
        undo.edited.entry(at.0).or_insert(before);
        Ok(())
    }

    fn rename(&mut self, at: NodeId, top: Spot, id: &str, undo: &mut Undo) -> Result<(), Refusal> {
        if id.len() > ID_BYTES {
            return Err(Limit::IdBytes.into());
        }
        let Some(old) = self.id_of(top) else {
            let id = self.id(id.as_bytes())?;
            let value = self.push_cells(&[cell(ID, id)])?;
            let slot = self.with_member(top, "spdxId", Some(value))?;
            let before = put(&mut self.edited, at.0, Some(slot));
            undo.edited.entry(at.0).or_insert(before);
            return Ok(());
        };
        let old = payload(self.word(old)) as u32;
        let new = self.id(id.as_bytes())?;
        // The second one keeps the way from the cells short when a node is renamed many times.
        for code in [self.current(old), old] {
            if code != new {
                let before = self.renamed.insert(code, new);
                undo.renamed.entry(code).or_insert(before);
            }
        }
        Ok(())
    }

    /// Keeps the strings within the limits of the reader, so that `rebuilt` can read them again.
    fn check_room(&mut self, count: usize, text: &[u8]) -> Result<(), Limit> {
        if count >= STRINGS {
            return Err(Limit::Strings);
        }
        let base = &self.base;
        let read = [&base.texts, &base.tails, &base.prefixes].map(|strings| strings.text.len());
        let read = read.into_iter().max().unwrap_or_default();
        if text.len() > TEXT_BYTES.saturating_sub(read + self.more_bytes) {
            return Err(Limit::TextBytes);
        }
        self.more_bytes += text.len();
        Ok(())
    }

    /// Appends cells to the pattern, within the limits of the reader. Their leaves are strings and not columns.
    fn push_cells(&mut self, cells: &[u32]) -> Result<Spot, Limit> {
        if cells.len() > VALUES - self.cells {
            return Err(Limit::Values);
        }
        self.cells += cells.len();
        let slot = self.pattern.len() as u32;
        self.pattern.extend_from_slice(cells);
        Ok(Spot::own(slot))
    }

    /// Refuses a value of the document that would be too deep inside `depth` objects and arrays.
    fn check_depth(&self, value: Spot, depth: usize) -> Result<(), Limit> {
        if !matches!(kind(self.word(value)), OBJECT | ARRAY | GROWN) {
            return Ok(());
        }
        if depth == DEPTH {
            return Err(Limit::Depth);
        }
        self.children(value)
            .try_for_each(|(_, child)| self.check_depth(child, depth + 1))
    }

    fn role_of(&mut self, key: &str) -> Result<Role, Limit> {
        let key = self.keys.code(key.as_bytes())?;
        Ok(self.keys.role(key))
    }

    /// Reads a value that stands inside `depth` objects and arrays.
    fn read_value(&mut self, role: Role, json: &str, depth: usize) -> Result<Spot, Refusal> {
        let mut parser = Parser::at_depth(depth);
        let mut value = ValueReader {
            cells: Cells::under(role),
            document: self,
        };
        parser.push(json.as_bytes(), &mut value)?;
        parser.finish(&mut value)?;
        let cells = value.cells.cells;
        Ok(self.push_cells(&cells)?)
    }

    /// Reads the object of a node, and gives its place in the pattern.
    fn object(&mut self, json: &str) -> Result<u32, Refusal> {
        let object = self.read_value(Role::Other, json, self.node_depth())?;
        if kind(self.word(object)) != OBJECT {
            return Err(ReadError::RootNotObject.into());
        }
        Ok(object.slot)
    }

    /// Writes an object with one property set or taken away. The other values stay where they are.
    fn with_member(&mut self, top: Spot, key: &str, value: Option<Spot>) -> Result<u32, Limit> {
        let key = self.keys.code(key.as_bytes())?;
        let mut members: Vec<_> = self.children(top).collect();
        match (members.iter().position(|&(other, _)| other == key), value) {
            (Some(at), Some(value)) => members[at].1 = value,
            (Some(at), None) => _ = members.remove(at),
            (None, Some(value)) => members.push((key, value)),
            (None, None) => {}
        }
        let shape: Vec<_> = members
            .iter()
            .flat_map(|(key, _)| key.to_le_bytes())
            .collect();
        let shape = self.keys.shape(&shape)?;
        let mut cells = vec![cell(OBJECT, shape), members.len() as u32 + 2];
        for (_, value) in members {
            let mut word = self.word(value);
            if is_container(word) {
                word = cell(ELSEWHERE, self.moved_values.len() as u32);
                self.moved_values.push(value);
            }
            cells.push(word);
        }
        Ok(self.push_cells(&cells)?.slot)
    }
}

/// An `EditError` without the number of the operation.
enum Refusal {
    Json(ReadError),
    TooLarge(Limit),
    NoNode(NodeId),
    NoGraph,
    NoEmptyGraph,
}

impl From<ReadError> for Refusal {
    fn from(error: ReadError) -> Refusal {
        match error {
            ReadError::TooLarge { limit, .. } => Refusal::TooLarge(limit),
            error => Refusal::Json(error),
        }
    }
}

impl From<Limit> for Refusal {
    fn from(limit: Limit) -> Refusal {
        Refusal::TooLarge(limit)
    }
}
