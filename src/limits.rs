// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The limits of a document. What is past one of them is refused with an error, in a text that is read and in a [`Change`](crate::Change).

use crate::column::MAX;

/// Objects and arrays inside each other, the root included.
pub const DEPTH: usize = 2_000;

/// Nodes, also those that were removed.
pub const NODES: usize = 0x0fff_ffff;

/// Different ids, and as many different other strings and numbers.
pub const STRINGS: usize = 0x0fff_ffff;

/// Bytes of different ids, and as many of different other strings and numbers. Where addresses have 32 bits, the memory ends before.
pub const TEXT_BYTES: usize = u32::MAX as usize;

/// Values in all nodes together. An object or array counts as two, and beside what it holds.
pub const VALUES: usize = 0x0fff_ffff;

const _: () = assert!(NODES <= MAX && STRINGS <= MAX && VALUES <= MAX);
