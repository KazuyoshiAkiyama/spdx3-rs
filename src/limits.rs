// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The limits of a document, far above what SBOMs need.
//!
//! What is past one of them is refused: a text and a [`Change`](crate::Change) with an error that names the [`Limit`](crate::Limit), an image with [`ImageError::Damaged`](crate::ImageError::Damaged).
//! In a change, the document stays within them after each operation, not only at the end.
//! Lengths in bytes are those of the UTF-8 text after its escapes are resolved.

use crate::column::MAX;

/// Objects and arrays inside each other, the root included.
pub const DEPTH: usize = 64;

/// Bytes of one string.
pub const STRING_BYTES: usize = 4 << 20;

/// Bytes of the id of one object, which is the string that is the value of its `spdxId` or `@id`. A string that refers to an id has only the limit of [`STRING_BYTES`].
pub const ID_BYTES: usize = 32 << 10;

/// Bytes of the name of one property.
pub const NAME_BYTES: usize = 1 << 10;

/// Characters of one number, as it is written.
pub const NUMBER_CHARS: usize = 64;

/// Properties of one object, the root included.
///
/// This also refuses a document whose `@context` is the official context as an object, which has 257 terms. SPDX 3.0.1 and its JSON schema ask for the URL of the context there.
pub const PROPERTIES: usize = 256;

/// Items of the array that is the value of `type` or `@type`, in each object.
pub const TYPES: usize = 100;

/// Different names of properties in the whole document, those of the root and `@graph` itself included. A name that was read or that a change brought counts also when no object has it any more.
pub const NAMES: usize = 4_096;

/// Nodes, also those that were removed or taken back.
pub const NODES: usize = 8 << 20;

/// Different ids, and as many different other strings and numbers. What changes brought counts too, also after it was taken back, and of the others equal ones count again.
pub const STRINGS: usize = MAX;

/// Bytes of the strings and numbers that are no ids, as [`STRINGS`] counts them. Ids have as many for their starts up to the last `/` or `#`, of which equal ones count once, and as many for the rest.
/// What changes brought, ids and others together, counts against the fullest of the three.
///
/// Where addresses have 32 bits, the memory can end before, which can abort the program.
pub const TEXT_BYTES: usize = u32::MAX as usize;

/// Values in all nodes together. An object or array counts as two, beside what it holds. What changes brought counts too, also after it was replaced or taken back. Each change of a property counts all values that the node has directly again.
pub const VALUES: usize = MAX;
