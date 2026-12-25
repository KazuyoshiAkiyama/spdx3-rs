// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Views of the parts of a document.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};

use crate::column::Bits;
use crate::links::{Link, LinkKey, Target};
use crate::schema;
use crate::store::*;
use crate::write::{JsonForm, Writer, write_string};

/// The number of a node. It stays the same when the document changes, and no other node of the document gets it.
///
/// In another document it means another node or none.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct NodeId(pub(crate) u32);

/// The number of a string. Equal numbers mean equal strings, but one string can have several numbers.
///
/// In another document it means another string or none. Unstable: it can change before version 1.0.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct TextId(u32);

/// The number of the name of a property, for a program that asks many objects for one property.
///
/// In another document it means another name or none.
///
/// ```
/// # let json = br#"{"@graph": [{"type": "Person", "name": "Ann"}, {"type": "Person", "name": "Bo"}]}"#;
/// # let document = spdx3_rs::Document::from_slice(json)?;
/// let name = document.key("name").unwrap();
/// let names: Vec<_> = document.nodes().filter_map(|node| node.object().value(name)).collect();
/// assert_eq!(names[1].as_text().unwrap(), "Bo");
/// assert_eq!(document.key_name(name), Some("name"));
/// # Ok::<(), spdx3_rs::ReadError>(())
/// ```
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Key(pub(crate) u32);

macro_rules! numbers {
    ($($name:ident)*) => {$(
        impl From<u32> for $name {
            fn from(number: u32) -> $name {
                $name(number)
            }
        }

        impl From<$name> for u32 {
            fn from(id: $name) -> u32 {
                id.0
            }
        }
    )*};
}
numbers!(NodeId TextId Key);

/// An object of `@graph`: an element of SPDX or a `CreationInfo`.
///
/// ```
/// # let json = br#"{"@graph": [{"type": "software_File", "spdxId": "urn:a", "createdBy": ["urn:b"]}]}"#;
/// # let document = spdx3_rs::Document::from_slice(json)?;
/// let node = document.nodes().next().unwrap();
/// assert_eq!(node.id().unwrap(), "urn:a");
/// assert_eq!(node.class().unwrap(), "software_File");
/// assert!(node.is("Element"));
/// assert_eq!(node.links().count(), 1);
/// # Ok::<(), spdx3_rs::ReadError>(())
/// ```
#[derive(Clone, Copy)]
pub struct Node<'a> {
    document: &'a Document,
    /// Not removed.
    number: u32,
}

/// A JSON object.
///
/// ```
/// # let json = br#"{"@graph": [{"type": "Hash", "algorithm": "md5"}]}"#;
/// # let document = spdx3_rs::Document::from_slice(json)?;
/// let object = document.nodes().next().unwrap().object();
/// assert_eq!(object.text("algorithm").unwrap(), "md5");
/// assert!(object.get("hashValue").is_none());
/// let keys: Vec<_> = object.iter().map(|(key, _)| key).collect();
/// assert_eq!(keys, ["type", "algorithm"]);
/// # Ok::<(), spdx3_rs::ReadError>(())
/// ```
#[derive(Clone, Copy)]
pub struct Object<'a> {
    document: &'a Document,
    at: Spot,
}

/// A JSON array.
///
/// ```
/// # use spdx3_rs::Value;
/// # let json = br#"{"@graph": [{"type": "Bom", "element": ["urn:a", "urn:b"]}]}"#;
/// # let document = spdx3_rs::Document::from_slice(json)?;
/// # let object = document.nodes().next().unwrap().object();
/// let Some(Value::Array(elements)) = object.get("element") else { panic!() };
/// assert_eq!(elements.iter().len(), 2);
/// assert_eq!(elements.iter().last().unwrap().as_text().unwrap(), "urn:b");
/// # Ok::<(), spdx3_rs::ReadError>(())
/// ```
#[derive(Clone, Copy)]
pub struct Array<'a> {
    document: &'a Document,
    at: Spot,
}

/// A string.
///
/// It is not a `&str`, because a document stores the common start of many ids once, and because a string of JSON can hold half of a character that has two in UTF-16.
/// It compares, sorts and hashes by its content.
///
/// ```
/// # let json = br#"{"@graph": [{"type": "Person", "spdxId": "https://example.org/ann"}]}"#;
/// # let document = spdx3_rs::Document::from_slice(json)?;
/// let id = document.nodes().next().unwrap().id().unwrap();
/// assert_eq!(id, "https://example.org/ann");
/// assert_eq!(id.to_string(), "https://example.org/ann");
/// let (start, end) = id.as_parts().unwrap();
/// assert_eq!([start, end].concat(), "https://example.org/ann");
/// # Ok::<(), spdx3_rs::ReadError>(())
/// ```
#[derive(Clone, Copy)]
pub struct Text<'a> {
    start: &'a [u8],
    end: &'a [u8],
    id: TextId,
}

/// A number, as the document writes it.
///
/// ```
/// # use spdx3_rs::Value;
/// # let json = br#"{"@graph": [{"type": "software_Package", "size": 12.50}]}"#;
/// # let document = spdx3_rs::Document::from_slice(json)?;
/// # let object = document.nodes().next().unwrap().object();
/// let Some(Value::Number(size)) = object.get("size") else { panic!() };
/// assert_eq!(size.as_str(), "12.50");
/// assert_eq!(size.as_f64(), 12.5);
/// assert_eq!(size.as_i64(), None);
/// # Ok::<(), spdx3_rs::ReadError>(())
/// ```
#[derive(Clone, Copy)]
pub struct Number<'a>(&'a str);

/// A node that is a relationship.
///
/// ```
/// # use spdx3_rs::Target;
/// # let json = br#"{"@graph": [{"type": "Relationship", "relationshipType": "contains", "from": "urn:a", "to": ["urn:b"]}]}"#;
/// # let document = spdx3_rs::Document::from_slice(json)?;
/// let relationship = document.nodes().next().unwrap().relationship().unwrap();
/// assert_eq!(relationship.kind().unwrap(), "contains");
/// let Some(Target::Unknown(id)) = relationship.to().next() else { panic!() };
/// assert_eq!(id, "urn:b");
/// # Ok::<(), spdx3_rs::ReadError>(())
/// ```
#[derive(Clone, Copy)]
pub struct Relationship<'a>(Node<'a>);

/// A JSON value. Its `Display` is compact JSON, which other libraries can read.
///
/// ```
/// # let json = br#"{"@graph": [{"type": "Hash", "algorithm": "md5"}]}"#;
/// # let document = spdx3_rs::Document::from_slice(json)?;
/// let object = document.nodes().next().unwrap().object();
/// assert_eq!(object.get("algorithm").unwrap().to_string(), r#""md5""#);
/// assert_eq!(object.to_string(), r#"{"type":"Hash","algorithm":"md5"}"#);
/// # Ok::<(), spdx3_rs::ReadError>(())
/// ```
#[derive(Clone, Copy)]
#[non_exhaustive]
#[allow(missing_docs)]
pub enum Value<'a> {
    Null,
    Bool(bool),
    Number(Number<'a>),
    Text(Text<'a>),
    Object(Object<'a>),
    Array(Array<'a>),
}

impl Document {
    /// The number of nodes.
    pub fn len(&self) -> usize {
        self.node_count as usize - self.removed.len()
    }

    /// Whether there is no node.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// All nodes in the order of `@graph`.
    pub fn nodes(&self) -> impl ExactSizeIterator<Item = Node<'_>> {
        (0..self.len()).map(|position| self.at(position))
    }

    /// The node with a number, or None if it was removed.
    pub fn node(&self, at: NodeId) -> Option<Node<'_>> {
        self.top(at.0)?;
        Some(Node::new(self, at.0))
    }

    /// The place of a node in `@graph`, from 0 on. It becomes smaller when a node before it is removed.
    pub fn position(&self, at: NodeId) -> Option<usize> {
        self.top(at.0)?;
        Some(at.0 as usize - self.removed.partition_point(|&removed| removed < at.0))
    }

    /// The node at a place in `@graph`.
    pub fn nth(&self, position: usize) -> Option<Node<'_>> {
        (position < self.len()).then(|| self.at(position))
    }

    fn at(&self, position: usize) -> Node<'_> {
        // Before the removed node at the place n of the list, there are n fewer nodes than its number says.
        let (mut low, mut high) = (0, self.removed.len());
        while low < high {
            let middle = (low + high) / 2;
            if self.removed[middle] as usize - middle <= position {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        Node::new(self, (position + low) as u32)
    }

    /// All nodes of a class or of a class that inherits from it, in the order of `@graph`.
    ///
    /// ```
    /// # let json = br#"{"@graph": [{"type": "software_File"}, {"type": "Person"}]}"#;
    /// # let document = spdx3_rs::Document::from_slice(json)?;
    /// assert_eq!(document.of_class("Agent").count(), 1);
    /// assert_eq!(document.of_class("Element").count(), 2);
    /// # Ok::<(), spdx3_rs::ReadError>(())
    /// ```
    pub fn of_class<'a>(&'a self, class: &str) -> impl Iterator<Item = Node<'a>> + use<'a> {
        let mut found = Bits::new(self.node_count as usize);
        let places = &self.base.places;
        // All nodes of a group have equal types.
        for (group, &top) in self.base.groups.iter().enumerate() {
            if self.is_of(top, class) {
                let members = places.range(group);
                members.for_each(|at| found.set(places.members.get(at) as usize));
            }
        }
        self.set_edited(&mut found, |top| self.is_of(top, class));
        let found = found.list().into_iter();
        found.map(|number| Node::new(self, number))
    }

    /// Sets the bits of the edited nodes as `is_hit` says, and unsets those of the removed ones.
    pub(crate) fn set_edited(&self, bits: &mut Bits, is_hit: impl Fn(Spot) -> bool) {
        for &node in self.edited.keys() {
            bits.unset(node as usize);
            if self.top(node).is_some_and(&is_hit) {
                bits.set(node as usize);
            }
        }
    }

    fn is_of(&self, top: Spot, class: &str) -> bool {
        self.types(top)
            .filter_map(|word| std::str::from_utf8(self.parts(word).0).ok())
            .any(|name| schema::is_subclass(name, class))
    }

    /// The number of a property name, or None if the document never had it.
    pub fn key(&self, name: &str) -> Option<Key> {
        self.keys.find(name).map(Key)
    }

    /// The name of a property. Half of a character that has two in UTF-16 is U+FFFD.
    pub fn key_name(&self, key: Key) -> Option<&str> {
        ((key.0 as usize) < self.keys.len()).then(|| self.keys.name(key.0))
    }

    /// The string with a number.
    ///
    /// Unstable: it can change before version 1.0.
    pub fn text(&self, at: TextId) -> Option<Text<'_>> {
        let base = &self.base;
        let count = match kind(at.0) {
            TEXT => base.texts.count + self.more_texts.len(),
            ID => self.id_count(),
            _ => 0,
        };
        (payload(at.0) < count).then(|| Text::new(self, at.0))
    }

    fn value(&self, at: Spot) -> Value<'_> {
        let document = self;
        let word = self.word(at);
        match kind(word) {
            NULL => Value::Null,
            LITERAL => match self.literal(word) {
                "true" => Value::Bool(true),
                "false" => Value::Bool(false),
                number => Value::Number(Number(number)),
            },
            OBJECT => Value::Object(Object { document, at }),
            ARRAY | GROWN => Value::Array(Array { document, at }),
            _ => Value::Text(Text::new(self, word)),
        }
    }

    fn fmt_json(&self, at: Spot, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&String::from_utf8_lossy(&self.json_of(at)))
    }

    /// The compact JSON of a value.
    pub(crate) fn json_of(&self, at: Spot) -> Vec<u8> {
        let mut writer = Writer::new(JsonForm::Source, 0);
        self.events(at, JsonForm::Source, &mut |event| writer.event(event));
        writer.out
    }
}

impl<'a> Node<'a> {
    pub(crate) fn new(document: &'a Document, number: u32) -> Node<'a> {
        Node { document, number }
    }

    pub(crate) fn top(self) -> Spot {
        self.document
            .top(self.number)
            .expect("a view is of a node that is there")
    }

    /// Its number, which stays valid when the document changes.
    pub fn at(self) -> NodeId {
        NodeId(self.number)
    }

    /// Its `spdxId`, or its `@id` if it has no `spdxId`.
    pub fn id(self) -> Option<Text<'a>> {
        let document = self.document;
        let id = document.word(document.id_of(self.top())?);
        Some(Text::new(document, id))
    }

    /// Its class. Of several types, the first one that is known and has none of its subclasses beside it, else the first.
    pub fn class(self) -> Option<Text<'a>> {
        let text = |word| Text::new(self.document, word);
        let types: Vec<_> = self.document.types(self.top()).map(text).collect();
        let names: Vec<_> = types.iter().filter_map(|text| text.to_str()).collect();
        let is_primary = |text: &&Text<'_>| {
            text.to_str().is_some_and(|name| {
                let is_above =
                    |other: &Cow<'_, str>| *other != name && schema::is_subclass(other, &name);
                schema::is_known(&name) && !names.iter().any(is_above)
            })
        };
        types.iter().find(is_primary).or(types.first()).copied()
    }

    /// Whether one of its types is `class` or inherits from it, as [`schema::is_subclass`] says.
    pub fn is(self, class: &str) -> bool {
        self.document.is_of(self.top(), class)
    }

    /// Its properties.
    pub fn object(self) -> Object<'a> {
        Object {
            document: self.document,
            at: self.top(),
        }
    }

    /// The node as a relationship, if the name of its class ends in `Relationship`.
    pub fn relationship(self) -> Option<Relationship<'a>> {
        let is_relationship = self.document.is_relationship(self.top());
        is_relationship.then_some(Relationship(self))
    }

    /// The references of the node and of the objects inside of it, in the order of the document. An id that stands there twice comes twice.
    pub fn links(self) -> impl Iterator<Item = Link<'a>> {
        self.document.links_of(self.number, None)
    }

    /// The references to the node, in the order of the nodes that have them. With a repeated id, the first node gets them all.
    ///
    /// The first call after reading or after a change takes time in proportion to the whole document.
    pub fn referrers(self) -> impl Iterator<Item = Link<'a>> {
        self.document.referrers_of(self.number)
    }
}

impl<'a> Object<'a> {
    /// The value of a property.
    pub fn get(self, key: &str) -> Option<Value<'a>> {
        self.value(self.document.key(key)?)
    }

    /// The value of a property whose key was looked up before.
    pub fn value(self, key: Key) -> Option<Value<'a>> {
        let document = self.document;
        document.member(self.at, key.0).map(|at| document.value(at))
    }

    /// The value of a property if it is a string.
    pub fn text(self, key: &str) -> Option<Text<'a>> {
        self.get(key)?.as_text()
    }

    /// The properties in the order of the document.
    pub fn iter(self) -> impl ExactSizeIterator<Item = (&'a str, Value<'a>)> {
        let document = self.document;
        document
            .children(self.at)
            .map(|(key, value)| (document.keys.name(key), document.value(value)))
    }
}

impl<'a> Array<'a> {
    /// The items.
    pub fn iter(self) -> impl ExactSizeIterator<Item = Value<'a>> {
        let document = self.document;
        document
            .children(self.at)
            .map(|(_, value)| document.value(value))
    }
}

impl<'a> Value<'a> {
    /// The value if it is a string.
    pub fn as_text(self) -> Option<Text<'a>> {
        match self {
            Value::Text(text) => Some(text),
            _ => None,
        }
    }
}

impl<'a> Relationship<'a> {
    /// Its `relationshipType`.
    pub fn kind(self) -> Option<Text<'a>> {
        self.0.object().text("relationshipType")
    }

    /// What its `from` names.
    pub fn from(self) -> impl Iterator<Item = Target<'a>> {
        self.ends("from", LinkKey::From)
    }

    /// What its `to` names.
    pub fn to(self) -> impl Iterator<Item = Target<'a>> {
        self.ends("to", LinkKey::To)
    }

    fn ends(self, name: &str, key: LinkKey) -> impl Iterator<Item = Target<'a>> + use<'a> {
        let Node { document, number } = self.0;
        let name = document.key(name).into_iter();
        name.flat_map(move |name| document.links_of(number, Some(name)))
            .filter(move |link| link.key == key)
            .map(|link| link.to)
    }
}

impl<'a> Number<'a> {
    /// The text in the document.
    pub fn as_str(self) -> &'a str {
        self.0
    }

    /// The nearest floating-point number. It is infinite if the number is too large.
    pub fn as_f64(self) -> f64 {
        self.0.parse().unwrap_or(f64::NAN)
    }

    /// The number if it is written as a whole one, without a point or an exponent, and fits.
    pub fn as_i64(self) -> Option<i64> {
        self.0.parse().ok()
    }
}

impl<'a> Text<'a> {
    /// The string of a cell.
    pub(crate) fn new(document: &'a Document, word: u32) -> Text<'a> {
        let word = document.current_word(word);
        let (start, end) = document.parts(word);
        let id = TextId(word);
        Text { start, end, id }
    }

    /// Its number.
    ///
    /// Unstable: it can change before version 1.0.
    pub fn id(self) -> TextId {
        self.id
    }

    /// The string in two parts, without a copy. Where it is split can change with each version. None if it has half of a character that has two in UTF-16.
    pub fn as_parts(self) -> Option<(&'a str, &'a str)> {
        Some((
            std::str::from_utf8(self.start).ok()?,
            std::str::from_utf8(self.end).ok()?,
        ))
    }

    /// The string, copied if it is stored in two parts. None if it has half of a character that has two in UTF-16.
    pub fn to_str(self) -> Option<Cow<'a, str>> {
        Some(match self.as_parts()? {
            (text, "") | ("", text) => Cow::Borrowed(text),
            (start, end) => Cow::Owned([start, end].concat()),
        })
    }

    /// The string, with U+FFFD for half of a character that has two in UTF-16.
    pub fn to_string_lossy(self) -> Cow<'a, str> {
        self.to_str().unwrap_or_else(|| {
            let text = [self.start, self.end].concat();
            Cow::Owned(String::from_utf8_lossy(&text).into_owned())
        })
    }

    fn bytes(self) -> impl Iterator<Item = u8> {
        self.start.iter().chain(self.end).copied()
    }
}

impl PartialEq for Text<'_> {
    fn eq(&self, other: &Text<'_>) -> bool {
        self.bytes().eq(other.bytes())
    }
}

impl Eq for Text<'_> {}

impl PartialOrd for Text<'_> {
    fn partial_cmp(&self, other: &Text<'_>) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Text<'_> {
    fn cmp(&self, other: &Text<'_>) -> Ordering {
        self.bytes().cmp(other.bytes())
    }
}

impl Hash for Text<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.bytes().for_each(|byte| state.write_u8(byte));
        state.write_u8(0xff);
    }
}

impl PartialEq<str> for Text<'_> {
    fn eq(&self, other: &str) -> bool {
        other.as_bytes().strip_prefix(self.start) == Some(self.end)
    }
}

impl PartialEq<&str> for Text<'_> {
    fn eq(&self, other: &&str) -> bool {
        self == *other
    }
}

impl fmt::Display for Text<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&self.to_string_lossy())
    }
}

impl fmt::Display for Number<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl fmt::Display for Object<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.document.fmt_json(self.at, f)
    }
}

impl fmt::Display for Array<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.document.fmt_json(self.at, f)
    }
}

impl fmt::Display for Value<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Null => f.write_str("null"),
            Value::Bool(value) => value.fmt(f),
            Value::Number(number) => number.fmt(f),
            Value::Text(text) => {
                let mut out = Vec::new();
                write_string(&mut out, text.start, text.end);
                f.write_str(&String::from_utf8_lossy(&out))
            }
            Value::Object(object) => object.fmt(f),
            Value::Array(array) => array.fmt(f),
        }
    }
}

macro_rules! debug_as_json {
    ($($name:ident)*) => {$(
        impl fmt::Debug for $name<'_> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Display::fmt(self, f)
            }
        }
    )*};
}
debug_as_json!(Number Object Array Value);

impl fmt::Debug for Text<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&*self.to_string_lossy(), f)
    }
}

impl fmt::Debug for Node<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.object(), f)
    }
}
