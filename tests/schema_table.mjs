// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

// Writes src/schema_table.rs from the JSON Schema of SPDX. Run it with `node tests/schema_table.mjs`.

import assert from 'node:assert';
import { readFileSync, writeFileSync } from 'node:fs';

const file = (path) => new URL(`../${path}`, import.meta.url);
const definitions = JSON.parse(readFileSync(file('schema/spdx-json-schema-3.0.1.json'), 'utf8')).$defs;
const reference = (value) => value.$ref?.replace('#/$defs/', '');

/** The definition of the class whose objects may stand as the value of a property. */
function range(value) {
  const name = reference(value);
  if (name?.endsWith('_derived')) return definitions[name];
  const parts = name ? [definitions[name]] : [...(value.anyOf ?? []), ...(value.items ? [value.items] : [])];
  return parts.map(range).find(Boolean);
}

const keys = new Set();
const classes = [];
for (const [name, { allOf = [] }] of Object.entries(definitions)) {
  const [, className] = /^(.+)_props$/.exec(name) ?? [];
  if (!className) continue;
  const parents = allOf.map(reference).filter((parent) => parent?.endsWith('_props'));
  assert(parents.length < 2, `${className} has two parents`);
  const parent = parents.length ? `Some("${parents[0].replace(/_props$/, '')}")` : 'None';
  classes.push(`("${className}", ${parent})`);
  for (const [key, value] of allOf.flatMap((part) => Object.entries(part.properties ?? {}))) {
    if (range(value)?.anyOf?.some((part) => reference(part) === 'BlankNodeOrIRI')) keys.add(`"${key}"`);
  }
}
const rows = (items) => [...items].sort().map((item) => `    ${item},\n`).join('');

// REUSE-IgnoreStart
writeFileSync(file('src/schema_table.rs'), `\
// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: (MIT OR Apache-2.0) AND Community-Spec-1.0
// SPDX-FileComment: Extracted from the SPDX 3.0.1 JSON Schema, which names no copyright holder.

//! \`node tests/schema_table.mjs\` writes this file.

/// The properties whose strings are ids, in order.
pub const REFERENCE_KEYS: &[&str] = &[
${rows(keys)}];

/// Each class or enumeration with its parent, in order.
pub const CLASSES: &[(&str, Option<&str>)] = &[
${rows(classes)}];
`);
// REUSE-IgnoreEnd
