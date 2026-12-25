// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The limits of a document. No real SBOM comes near them.
//!
//! What is past one of them is refused with an error that names the [`Limit`](crate::Limit): in a text that is read, in a [`Change`](crate::Change) and in an image.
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

/// Properties of one object, the root included. A repeated one counts each time.
///
/// This also refuses a document whose `@context` is the official context as an object, which has 257 terms. SPDX 3.0.1 and its JSON schema ask for the URL of the context there.
pub const PROPERTIES: usize = 256;

/// Different names of properties in the whole document, those of the root and `@graph` itself included. A name that a change brought, replaced or took away counts on, also after [`Document::revert`](crate::Document::revert).
pub const NAMES: usize = 4_096;

/// Nodes, also those that were removed or taken back.
pub const NODES: usize = 8 << 20;

/// Different ids, and as many different other strings and numbers. Of the others, equal ones that changes bring count again.
pub const STRINGS: usize = 0x0fff_ffff;

/// Bytes of the strings that [`STRINGS`] counts, for ids and for the others. Where addresses have 32 bits, the memory ends before.
pub const TEXT_BYTES: usize = u32::MAX as usize;

/// Values in all nodes together. An object or array counts as two, beside what it holds. What changes brought counts too, also after it was replaced or taken back.
pub const VALUES: usize = 0x0fff_ffff;

const _: () = assert!(NODES <= MAX && STRINGS <= MAX && VALUES <= MAX);
