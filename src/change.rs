// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The states of a document.

use crate::store::*;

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

impl Document {
    /// The present state. An edit gives another one.
    ///
    /// Unstable: it can change before version 1.0.
    pub fn revision(&self) -> Revision {
        self.revision
    }
}
