// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the library knows of the SPDX 3 model. Names are as in the official JSON-LD context, such as `software_File`.

use std::cmp::Reverse;

use crate::schema_table::{CLASSES, REFERENCE_KEYS};

/// The versions of SPDX whose classes and properties are known.
pub const VERSIONS: &[&str] = &["3.0.1"];

/// Whether `class` is `of` or inherits from it, directly or not.
///
/// A class that SPDX does not define is a subclass of itself only.
///
/// ```
/// use spdx3_rs::schema::is_subclass;
///
/// assert!(is_subclass("software_File", "Element"));
/// assert!(is_subclass("software_File", "software_File"));
/// // CreationInfo is not an Element in SPDX.
/// assert!(!is_subclass("CreationInfo", "Element"));
/// ```
pub fn is_subclass(class: &str, of: &str) -> bool {
    let parent = |class: &&str| {
        let at = CLASSES
            .binary_search_by_key(class, |&(name, _)| name)
            .ok()?;
        CLASSES[at].1
    };
    std::iter::successors(Some(class), parent).any(|class| class == of)
}

/// Whether SPDX defines the class.
pub(crate) fn is_known(class: &str) -> bool {
    CLASSES
        .binary_search_by_key(&class, |&(name, _)| name)
        .is_ok()
}

/// The order of [`Node::class`](crate::Node::class). SPDX defines none, so this is the one of the spdx3tohtml page.
pub(crate) fn precedence(class: &str) -> impl Ord + use<> {
    const PROFILES: [&str; 9] = [
        "ai",
        "dataset",
        "build",
        "security",
        "expandedlicensing",
        "simplelicensing",
        "software",
        "extension",
        "core",
    ];
    let is_known = is_known(class);
    let profile = match class.split_once('_') {
        Some((profile, _)) => profile,
        None if is_known => "core",
        None => "",
    };
    let place = PROFILES.iter().position(|&name| name == profile);
    (
        class.is_empty(),
        !is_known,
        place.unwrap_or(PROFILES.len()),
        // As localeCompare of JavaScript, which has `_` before the digits.
        class.to_lowercase().replace('_', "!"),
        Reverse(class.to_string()),
    )
}

/// Whether the strings under the property `key` are ids of other objects.
///
/// ```
/// use spdx3_rs::schema::is_reference;
///
/// assert!(is_reference("createdBy"));
/// assert!(!is_reference("name"));
/// ```
pub fn is_reference(key: &str) -> bool {
    REFERENCE_KEYS.binary_search(&key).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes_inherit_over_several_steps() {
        for (class, of, expected) in [
            (
                "security_CvssV3VulnAssessmentRelationship",
                "Relationship",
                true,
            ),
            ("security_CvssV3VulnAssessmentRelationship", "Element", true),
            ("SpdxDocument", "ElementCollection", true),
            (
                "Relationship",
                "security_CvssV3VulnAssessmentRelationship",
                false,
            ),
            ("software_Package", "software_File", false),
            ("File", "Element", false),
            ("example_Unknown", "example_Unknown", true),
            ("example_Unknown", "Element", false),
        ] {
            assert_eq!(is_subclass(class, of), expected, "{class} {of}");
        }
    }

    #[test]
    fn every_name_of_the_tables_is_found() {
        for (class, parent) in CLASSES {
            assert!(
                parent.is_none_or(|parent| is_subclass(class, parent)),
                "{class}"
            );
        }
        assert!(REFERENCE_KEYS.iter().all(|key| is_reference(key)));
        for key in ["from", "to", "creationInfo", "element"] {
            assert!(is_reference(key), "{key}");
        }
        for key in ["type", "spdxId", "comment", "relationshipType"] {
            assert!(!is_reference(key), "{key}");
        }
    }
}
