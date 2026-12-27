// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The links between nodes, and the way from an id to its nodes.

use std::sync::{Mutex, OnceLock};

use crate::build::Role;
use crate::column::{Bits, Entries, Links};
use crate::intern::Table;
use crate::store::*;
use crate::value::{Key, Node, NodeId, Text};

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
    /// False if the reference is the value of a property of the node, or an item of the list that is the value. True if it is deeper: in an object, also as the id of that object, or in a list inside of a list. So `"to": "urn:a"` gives false and `"to": {"@id": "urn:a"}` gives true, although both name the same node.
    pub is_inside: bool,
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

/// The code of a `LinkKey`: these two, or the code of the key and 2. In `Plans::link_keys` it is doubled, and odd for `Link::is_inside`.
const FROM: u32 = 0;
const TO: u32 = 1;

impl LinkKey {
    fn of(code: u32) -> LinkKey {
        match code / 2 {
            FROM => LinkKey::From,
            TO => LinkKey::To,
            key => LinkKey::Property(Key(key - 2)),
        }
    }
}

/// Which strings of a node are ids. The nodes of a group share it.
#[derive(Default)]
struct Plan {
    /// The column of the own id, or for an edited node the id itself.
    own: Option<u32>,
    /// The same of each reference, and the place of its key in `Plans::link_keys`.
    references: Vec<[u32; 2]>,
}

const NO_NODE: u32 = u32::MAX;

/// The nodes that have an id. A correct document has one for each.
struct Owners {
    /// Id -> its first node, or NO_NODE.
    first: Vec<u32>,
    /// An id in the upper half and a further node of it in the lower one, ascending.
    more: Vec<u64>,
}

struct Plans {
    groups: Vec<Plan>,
    /// By the number of the node, ascending.
    edited: Vec<(u32, Plan)>,
    /// The codes of the link keys in use.
    link_keys: Vec<u32>,
}

/// What would take a walk over all nodes to answer. Made again when it is needed after an edit.
pub struct Index {
    plans: Plans,
    /// Id -> the nodes that have it.
    owners: Owners,
    /// Id -> the nodes that refer to it, with a place in `Plans::link_keys`. Made when it is first asked for.
    referrers: OnceLock<Links>,
    /// `referrers` in the making, and the next node to read.
    making: Mutex<Option<(Entries, u32)>>,
}

impl Plans {
    fn new(document: &Document) -> Plans {
        let mut place_of = vec![NONE; (document.keys.len() + 2) * 2];
        let mut link_keys = Vec::new();
        let mut plan = |top: Spot, column: &dyn Fn(Spot) -> u32| {
            let mut references = Vec::new();
            let is_relationship = document.is_relationship(top);
            document.each_reference(
                document.children(top),
                is_relationship,
                0,
                &mut |link, id| {
                    let place = &mut place_of[link as usize];
                    if *place == NONE {
                        *place = link_keys.len() as u32;
                        link_keys.push(link);
                    }
                    references.push([column(id), *place]);
                },
            );
            Plan {
                own: document.id_of(top).map(column),
                references,
            }
        };
        let column = |id: Spot| payload(document.pattern[id.slot as usize]) as u32;
        let groups = document.base.groups.iter();
        let groups = groups.map(|&top| plan(top, &column)).collect();
        let id = |id| payload(document.word(id)) as u32;
        let edited = document.edited.keys().map(|&node| {
            let plan = document.top(node).map(|top| plan(top, &id));
            (node, plan.unwrap_or_default())
        });
        Plans {
            edited: edited.collect(),
            groups,
            link_keys,
        }
    }

    /// The nodes with their plans, and with the place of the row and the length of a column as in a `Spot`.
    fn nodes(&self, document: &Document) -> impl Iterator<Item = (u32, &Plan, u32, u32)> {
        let base = &document.base;
        let mut next: Vec<_> = base.groups.iter().map(|group| group.first).collect();
        let mut edited = self.edited.iter().peekable();
        (0..document.node_count).filter_map(move |node| {
            let mut found = None;
            if (node as usize) < base.places.count() {
                let group = base.places.group(node as usize);
                found = Some((
                    node,
                    &self.groups[group],
                    next[group],
                    base.groups[group].rows,
                ));
                next[group] += 1;
            }
            match edited.next_if(|(edited, _)| *edited == node) {
                Some((_, plan)) => Some((node, plan, 0, 0)),
                None => found,
            }
        })
    }

    /// Adds the references of the nodes from `first` to before `end`.
    fn add_references(&self, document: &Document, to: &mut Entries, first: u32, end: u32) {
        for (node, plan, row, rows) in self.nodes(document) {
            if node < first {
                continue;
            }
            if node >= end {
                break;
            }
            for &[column, link] in &plan.references {
                to.add(document.id_at(column, row, rows), node, link);
            }
        }
    }
}

/// How many nodes `Document::prepare_referrers` reads at a time.
const STEP: u32 = 1 << 19;

impl Index {
    fn new(document: &Document) -> Index {
        let plans = Plans::new(document);
        let mut owners = Owners {
            first: vec![NO_NODE; document.id_count()],
            more: Vec::new(),
        };
        for (node, plan, row, rows) in plans.nodes(document) {
            if let Some(column) = plan.own {
                let id = document.id_at(column, row, rows);
                match &mut owners.first[id as usize] {
                    first if *first == NO_NODE => *first = node,
                    _ => owners.more.push(u64::from(id) << 32 | u64::from(node)),
                }
            }
        }
        owners.more.sort_unstable();
        Index {
            plans,
            owners,
            referrers: OnceLock::new(),
            making: Mutex::default(),
        }
    }
}

/// The hash of an id, whole or split at `prefix_length`.
fn hash_id(table: &Table, start: &[u8], end: &[u8]) -> u32 {
    let (start, end) = match end {
        b"" => start.split_at(prefix_length(start)),
        _ => (start, end),
    };
    table.hash(end, table.hash(start, 0))
}

impl Document {
    pub(crate) fn index(&self) -> &Index {
        self.index.get_or_init(|| Index::new(self).into())
    }

    /// Visits the references in members of an object, with the doubled code of the link key and the place of the id. Only the object of a node can be a relationship, and `inside` is 1 for the others.
    fn each_reference(
        &self,
        members: Children<'_>,
        is_relationship: bool,
        inside: u32,
        visit: &mut impl FnMut(u32, Spot),
    ) {
        for (key, value) in members {
            let link = match self.keys.name(key) {
                "from" if is_relationship => FROM * 2,
                "to" if is_relationship => TO * 2,
                _ if self.keys.role(key) == Role::Reference => (key + 2) * 2 + inside,
                _ => NONE,
            };
            self.references_in(value, link, visit);
        }
    }

    /// Visits the references in a value whose own link key has the doubled code `link`, or NONE.
    fn references_in(&self, value: Spot, link: u32, visit: &mut impl FnMut(u32, Spot)) {
        match kind(self.pattern[value.slot as usize]) {
            ID if link != NONE => visit(link, value),
            OBJECT => {
                if link != NONE
                    && let Some(id) = self.id_of(value)
                {
                    visit(link | 1, id);
                }
                self.each_reference(self.children(value), false, 1, visit);
            }
            ARRAY | GROWN => self.children(value).for_each(|(_, item)| {
                let is_list = matches!(kind(self.pattern[item.slot as usize]), ARRAY | GROWN);
                self.references_in(item, link | u32::from(is_list), visit)
            }),
            _ => {}
        }
    }

    /// By the name, so that a class that the schema table does not know counts too.
    pub(crate) fn is_relationship(&self, top: Spot) -> bool {
        self.types(top)
            .any(|class| self.parts(class).0.ends_with("Relationship"))
    }

    /// The id of a column of a `Plan`.
    #[inline(always)]
    fn id_at(&self, column: u32, row: u32, rows: u32) -> u32 {
        self.current(match rows {
            0 => column,
            _ => self.base.values.get((row + column * rows) as usize),
        })
    }

    /// The links from a node, or only those with the key `only`.
    pub(crate) fn links_of(
        &self,
        node: u32,
        only: Option<LinkKey>,
    ) -> impl Iterator<Item = Link<'_>> {
        let plans = &self.index().plans;
        let from = Node::new(self, node);
        let top = from.top();
        let plan = match top.rows {
            0 => {
                let at = plans.edited.partition_point(|&(edited, _)| edited < node);
                &plans.edited[at].1
            }
            _ => &plans.groups[self.base.places.group(node as usize)],
        };
        plan.references.iter().filter_map(move |&[column, link]| {
            let code = plans.link_keys[link as usize];
            let key = LinkKey::of(code);
            only.is_none_or(|only| only == key).then(|| Link {
                key,
                from,
                to: self.target(self.id_at(column, top.first, top.rows)),
                is_inside: code % 2 == 1,
            })
        })
    }

    /// Does the next step of the index that [`Node::referrers`] needs, for a program that has other work on the same thread, such as a web page. True if the index is there. [`Node::referrers`] does the steps that are left, and a change of the document discards them all. A step has no fixed length: it grows with the ids of the document.
    ///
    /// ```
    /// # let json = br#"{"@graph": [{"type": "Bom", "rootElement": ["urn:a"]}, {"type": "Person", "spdxId": "urn:a"}]}"#;
    /// # let document = spdx3_rs::Document::from_slice(json)?;
    /// while !document.prepare_referrers() {}
    /// assert_eq!(document.get("urn:a").unwrap().referrers().count(), 1);
    /// # Ok::<(), spdx3_rs::ReadError>(())
    /// ```
    pub fn prepare_referrers(&self) -> bool {
        self.make_referrers(STEP)
    }

    /// Reads up to `step` more nodes. All are read twice.
    fn make_referrers(&self, step: u32) -> bool {
        let index = self.index();
        let mut making = index.making.lock().expect("no holder panics");
        if index.referrers.get().is_some() {
            return true;
        }
        let (entries, next) = making.get_or_insert_with(|| {
            let links = index.plans.link_keys.len() as u32;
            let code_bits = u32::BITS - links.leading_zeros();
            (Entries::new(self.id_count(), code_bits), 0)
        });
        let end = next.saturating_add(step);
        index.plans.add_references(self, entries, *next, end);
        *next = end;
        if end < self.node_count {
            return false;
        }
        *next = 0;
        let Some(links) = entries.end() else {
            return false;
        };
        *making = None;
        index.referrers.set(links).is_ok()
    }

    pub(crate) fn referrers_of(&self, node: u32) -> impl Iterator<Item = Link<'_>> {
        let index = self.index();
        let to = Node::new(self, node);
        // With a repeated id, the references mean the first node.
        let id = self
            .id_of(to.top())
            .map(|id| self.current(payload(self.word(id)) as u32))
            .filter(|&id| self.owners(id).next() == Some(node));
        let referrers = loop {
            match index.referrers.get() {
                Some(referrers) => break referrers,
                None => self.make_referrers(u32::MAX),
            };
        };
        referrers.get(id).map(move |(from, link)| {
            let code = index.plans.link_keys[link as usize];
            Link {
                key: LinkKey::of(code),
                from: Node::new(self, from),
                to: Target::Node(to),
                is_inside: code % 2 == 1,
            }
        })
    }

    /// The references to any of the nodes, in the order of the nodes that have them. With a repeated id, the first node gets them all.
    ///
    /// It gives the same as [`Node::referrers`] of each node together. For many nodes at once it is faster, because it makes no index of the referrers. It searches the ids of the document at the call, and ignores a node that the document does not have.
    ///
    /// ```
    /// # let json = br#"{"@graph": [{"type": "Bom", "rootElement": ["urn:a", "urn:b"]}, {"type": "Person", "spdxId": "urn:a"}]}"#;
    /// # let document = spdx3_rs::Document::from_slice(json)?;
    /// let people = document.of_class("Person").map(|node| node.at());
    /// assert_eq!(document.links_to(people).count(), 1);
    /// # Ok::<(), spdx3_rs::ReadError>(())
    /// ```
    pub fn links_to(
        &self,
        nodes: impl IntoIterator<Item = NodeId>,
    ) -> impl Iterator<Item = Link<'_>> {
        let (mut asked, mut ids) = (
            Bits::new(self.node_count as usize),
            Bits::new(self.id_count()),
        );
        for node in nodes {
            let id = self.top(node.0).and_then(|top| self.id_of(top));
            if let Some(id) = id {
                asked.set(node.0 as usize);
                ids.set(self.current(payload(self.word(id)) as u32) as usize);
            }
        }
        let holders = self.nodes_with_ids(ids).into_iter();
        let links = holders.flat_map(|node| self.links_of(node, None));
        links.filter(
            move |link| matches!(link.to, Target::Node(node) if asked.has(node.at().0 as usize)),
        )
    }

    fn target(&self, id: u32) -> Target<'_> {
        match self.owners(id).next() {
            Some(node) => Target::Node(Node::new(self, node)),
            None => Target::Unknown(Text::new(self, cell(ID, id))),
        }
    }

    /// The nodes with an id, ascending.
    fn owners(&self, id: u32) -> impl Iterator<Item = u32> {
        let Owners { first, more } = &self.index().owners;
        let first = Some(first[id as usize]).filter(|&node| node != NO_NODE);
        let start = more.partition_point(|&pair| pair < u64::from(id) << 32);
        let more = more[start..]
            .iter()
            .take_while(move |&&pair| pair >> 32 == u64::from(id));
        first.into_iter().chain(more.map(|&pair| pair as u32))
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
        self.nodes_of_id(self.find_id(id.as_bytes()))
    }

    /// The nodes whose id is the string of a cell.
    pub(crate) fn nodes_of_text(&self, word: u32) -> impl Iterator<Item = Node<'_>> {
        let id = match kind(word) {
            ID => Some(payload(word) as u32),
            _ => self.find_id(self.parts(word).0.as_bytes()),
        };
        self.nodes_of_id(id)
    }

    fn nodes_of_id(&self, id: Option<u32>) -> impl Iterator<Item = Node<'_>> {
        id.into_iter()
            .flat_map(|id| self.owners(id))
            .map(|node| Node::new(self, node))
    }

    /// The hash of the id with a code.
    fn id_hash(&self, table: &Table, code: u32) -> u32 {
        let (start, end) = self.parts(cell(ID, code));
        hash_id(table, start.as_bytes(), end.as_bytes())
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
        table.find(hash_id(table, id, b""), |code| {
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
