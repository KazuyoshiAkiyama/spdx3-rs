// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The links between nodes, and the way from an id to its nodes.

use crate::build::Role;
use crate::column::Links;
use crate::intern::Table;
use crate::store::*;
use crate::value::{Key, Node, Text};

/// What a node refers to, or what refers to it.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct Link<'a> {
    /// The property that has the reference.
    pub key: LinkKey,
    /// The node that has the reference, itself or in an object inside of it.
    pub from: Node<'a>,
    /// What the reference names.
    pub to: Target<'a>,
}

/// The property that has a reference.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum LinkKey {
    /// `from` of a node that is a relationship.
    From,
    /// `to` of a node that is a relationship.
    To,
    /// Another property, or a property of an object inside of the node.
    Property(Key),
}

/// What an id in a reference names.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub enum Target<'a> {
    /// The first node with the id.
    Node(Node<'a>),
    /// The id, which no node has.
    Unknown(Text<'a>),
}

/// The code of a `LinkKey`: these two, or the code of the key and 2.
const FROM: u32 = 0;
const TO: u32 = 1;

impl LinkKey {
    fn of(code: u32) -> LinkKey {
        match code {
            FROM => LinkKey::From,
            TO => LinkKey::To,
            key => LinkKey::Property(Key(key - 2)),
        }
    }
}

/// What would take a walk over all nodes to answer. Made again when it is needed after an edit.
pub struct Index {
    /// Id -> the nodes that have it.
    owners: Links,
    /// Id -> the nodes that refer to it, with a place in `link_keys`.
    referrers: Links,
    /// The codes of the link keys in use.
    link_keys: Vec<u32>,
}

/// Which strings of a group are ids of nodes.
#[derive(Default)]
struct Plan {
    /// The column of the own id.
    own: Option<u32>,
    /// The column of each reference, and the place of its key in `Index::link_keys`.
    references: Vec<[u32; 2]>,
}

impl Index {
    fn new(document: &Document) -> Index {
        let base = &document.base;
        let mut place_of = vec![NONE; document.keys.len() + 2];
        let mut link_keys = Vec::new();
        let mut plan = |top: Spot, column: &dyn Fn(Spot) -> u32| {
            let mut references = Vec::new();
            let is_relationship = document.is_relationship(top);
            document.each_reference(document.children(top), is_relationship, &mut |link, id| {
                let place = &mut place_of[link as usize];
                if *place == NONE {
                    *place = link_keys.len() as u32;
                    link_keys.push(link);
                }
                references.push([column(id), *place]);
            });
            Plan {
                own: document.id_of(top).map(column),
                references,
            }
        };
        let groups: Vec<_> = base
            .groups
            .iter()
            .map(|&top| {
                plan(top, &|id| {
                    payload(document.pattern[id.slot as usize]) as u32
                })
            })
            .collect();
        // For an edited node, the ids themselves.
        let edited: Vec<_> = document
            .edited
            .keys()
            .map(|&node| {
                let top = document.top(node);
                let plan = top.map(|top| plan(top, &|id| payload(document.word(id)) as u32));
                (node, plan.unwrap_or_default())
            })
            .collect();

        // The nodes with their plans, and as in a `Spot` where the row starts and how long a column is.
        let (groups, edited) = (&groups, &edited);
        let nodes = &|| {
            let mut next: Vec<_> = base.groups.iter().map(|group| group.first).collect();
            let mut edited = edited.iter().peekable();
            (0..document.node_count).filter_map(move |node| {
                let mut found = None;
                if (node as usize) < base.places.count() {
                    let group = base.places.group(node as usize);
                    found = Some((node, &groups[group], next[group], base.groups[group].rows));
                    next[group] += 1;
                }
                match edited.next_if(|(edited, _)| *edited == node) {
                    Some((_, plan)) => Some((node, plan, 0, 0)),
                    None => found,
                }
            })
        };
        let id = |column: u32, row: u32, rows: u32| {
            document.current(match rows {
                0 => column,
                _ => base.values.get((row + column * rows) as usize),
            })
        };
        let owners = Links::new(document.id_count(), 0, |to| {
            for (node, plan, row, rows) in nodes() {
                if let Some(column) = plan.own {
                    to.add(id(column, row, rows), node, 0);
                }
            }
        });
        let code_bits = u32::BITS - (link_keys.len() as u32).leading_zeros();
        let referrers = Links::new(document.id_count(), code_bits, |to| {
            for (node, plan, row, rows) in nodes() {
                for &[column, link] in &plan.references {
                    to.add(id(column, row, rows), node, link);
                }
            }
        });
        Index {
            owners,
            referrers,
            link_keys,
        }
    }
}

impl Document {
    pub(crate) fn index(&self) -> &Index {
        self.index.get_or_init(|| Index::new(self).into())
    }

    /// Visits the references in members of an object, with the code of the link key and the place of the id. Only the object of a node can be a relationship.
    fn each_reference(
        &self,
        members: Children<'_>,
        is_relationship: bool,
        visit: &mut impl FnMut(u32, Spot),
    ) {
        for (key, value) in members {
            let link = match self.keys.name(key) {
                "from" if is_relationship => FROM,
                "to" if is_relationship => TO,
                _ if self.keys.role(key) == Role::Reference => key + 2,
                _ => NONE,
            };
            self.references_in(value, link, visit);
        }
    }

    /// Visits the references in a value whose own link key has the code `link`, or NONE.
    fn references_in(&self, value: Spot, link: u32, visit: &mut impl FnMut(u32, Spot)) {
        match kind(self.pattern[value.slot as usize]) {
            ID if link != NONE => visit(link, value),
            OBJECT => {
                if link != NONE
                    && let Some(id) = self.id_of(value)
                {
                    visit(link, id);
                }
                self.each_reference(self.children(value), false, visit);
            }
            ARRAY | GROWN => self
                .children(value)
                .for_each(|(_, item)| self.references_in(item, link, visit)),
            _ => {}
        }
    }

    /// By the name, so that a class that the schema table does not know counts too.
    pub(crate) fn is_relationship(&self, top: Spot) -> bool {
        self.types(top)
            .any(|class| self.parts(class).0.ends_with("Relationship"))
    }

    /// The links from a node, or only those from its property `only`.
    pub(crate) fn links_of(&self, node: u32, only: Option<Key>) -> impl Iterator<Item = Link<'_>> {
        let mut found = Vec::new();
        let from = Node::new(self, node);
        let mut members = self.children(from.top());
        if let Some(key) = only {
            members = members.only(key.0);
        }
        let is_relationship = self.is_relationship(from.top());
        self.each_reference(members, is_relationship, &mut |link, id| {
            found.push((link, payload(self.word(id)) as u32));
        });
        found.into_iter().map(move |(link, id)| Link {
            key: LinkKey::of(link),
            from,
            to: self.target(self.current(id)),
        })
    }

    pub(crate) fn referrers_of(&self, node: u32) -> impl Iterator<Item = Link<'_>> {
        let index = self.index();
        let to = Node::new(self, node);
        // With a repeated id, the references mean the first node.
        let id = self
            .id_of(to.top())
            .map(|id| self.current(payload(self.word(id)) as u32))
            .filter(|&id| self.owners(id).next() == Some(node));
        id.into_iter().flat_map(move |id| {
            index.referrers.get(id).map(move |(from, link)| Link {
                key: LinkKey::of(index.link_keys[link as usize]),
                from: Node::new(self, from),
                to: Target::Node(to),
            })
        })
    }

    fn target(&self, id: u32) -> Target<'_> {
        match self.owners(id).next() {
            Some(node) => Target::Node(Node::new(self, node)),
            None => Target::Unknown(Text::new(self, cell(ID, id))),
        }
    }

    /// The nodes with an id, ascending.
    fn owners(&self, id: u32) -> impl Iterator<Item = u32> {
        self.index().owners.get(id).map(|(node, _)| node)
    }

    /// The first node with an id.
    ///
    /// ```
    /// # let json = br#"{"@graph": [{"type": "Person", "spdxId": "urn:a"}]}"#;
    /// # let document = spdx3_rs::Document::from_slice(json)?;
    /// assert!(document.get("urn:a").unwrap().is("Agent"));
    /// assert!(document.get("urn:b").is_none());
    /// # Ok::<(), spdx3_rs::ReadError>(())
    /// ```
    pub fn get(&self, id: &str) -> Option<Node<'_>> {
        self.all(id).next()
    }

    /// All nodes with an id. A correct document has at most one.
    pub fn all<'a>(&'a self, id: &str) -> impl Iterator<Item = Node<'a>> + use<'a> {
        let id = self.find_id(id.as_bytes());
        id.into_iter()
            .flat_map(|id| self.owners(id))
            .map(|node| Node::new(self, node))
    }

    /// The hash of the id with a code.
    fn id_hash(&self, table: &Table, code: u32) -> u32 {
        let (start, end) = self.parts(cell(ID, code));
        table.hash([start, end].concat().as_bytes(), 0)
    }

    /// The code of an id. A code that a rename gave another id is passed over.
    // Of two codes with one id, the later one was made while the first was renamed, and `Table` finds the first one.
    pub(crate) fn find_id(&self, id: &[u8]) -> Option<u32> {
        let table = self.id_table.get_or_init(|| {
            let mut table = Table::new(self.id_count() + 1);
            for code in 0..self.id_count() as u32 {
                table.enter(code, |table, code| self.id_hash(table, code));
            }
            table
        });
        table.find(table.hash(id, 0), |code| {
            let (start, end) = self.parts(cell(ID, code));
            id.strip_prefix(start.as_bytes()) == Some(end.as_bytes())
                && !self.renamed.contains_key(&code)
        })
    }

    /// Adds an id that `find_id` does not find.
    pub(crate) fn add_id(&mut self, id: &[u8]) -> u32 {
        let code = self.id_count() as u32;
        self.more_ids.push(string_of(id));
        if let Some(mut table) = self.id_table.take() {
            table.enter(code, |table, code| self.id_hash(table, code));
            self.id_table = table.into();
        }
        code
    }
}
