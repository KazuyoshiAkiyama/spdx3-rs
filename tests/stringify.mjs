// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

// Writes tests/stringify.txt: JSON texts, and what JavaScript makes of them. Run it with `node tests/stringify.mjs`.
// An empty line separates the cases. A case is the input, and if JSON.parse accepts it, the output of JSON.stringify without and with an indent,
// or "repeated name" if an object has a name twice, which the library refuses. A lone surrogate is U+FFFD in the output, as in the library.

import { writeFileSync } from 'node:fs';

let state = 1;
// The generator of Park and Miller.
const below = (end) => (state = (state * 48271) % 2147483647) % end;
const pick = (items) => items[below(items.length)];
const some = (count, make) => Array.from({ length: below(count) }, make);

const PIECES = [
  'a', 'plain text of more than sixteen bytes', '/', '\\/', '\\"', '\\\\', '\\b', '\\f', '\\n', '\\r', '\\t', '\\u0000', '\\u001f', '\\u007F',
  '\u007f', 'é', '\\u00e9', '한글', '\u2028', '\ufeff', '😀', '\\ud83d\\ude00', '\\uD83D', '\\ude00', '\\ud7ff', '\\ue000', '\\uffff',
];
const string = () => `"${some(6, () => pick(PIECES)).join('')}"`;

const KEYS = ['0', '1', '7', '10', '01', '-1', '1.5', '4294967294', '4294967295', '99999999999', 'type', 'a', '', '__proto__', 'constructor', '+1', '\\u0031', 'é'];
const key = () => (below(3) ? `"${pick(KEYS)}"` : string());

const digits = (count) => some(count, () => below(10)).join('');
const bits = new DataView(new ArrayBuffer(8));
const NUMBERS = [
  () => String(below(100000)),
  () => pick(['0', '-0', '0.0', '1.0', '-1.50', '1e21', '1e20', '999999999999999999999', '123456789012345678901', '1e-6', '1e-7', '0.000001', '0.0000001', '1.5e-7']),
  () => pick(['1e400', '-1e400', '1e-400', '5e-324', '3e-324', '2e-324', '1.7976931348623157e308', '1.7976931348623159e308', '9007199254740993', '0.1000000000000000055', '28526167841016.812', '8.209073602596753e-289', '1E+2', '1e0005']),
  () => `${pick(['', '-'])}${1 + below(9)}${digits(30)}${pick(['', `.${digits(30)}5`])}${pick(['', `e${pick(['', '+', '-'])}${below(330)}`])}`,
  // Two shortest texts are equally near.
  () => `${2 ** 50 + below(2 ** 31) * 2 ** 19}.${pick(['25', '75'])}`,
  () => `${pick(['', '-'])}0.${'0'.repeat(below(12))}${digits(20)}1`,
  () => {
    bits.setUint32(0, below(2 ** 31 - 1) * 2 + below(2));
    bits.setUint32(4, below(2 ** 31 - 1) * 2 + below(2));
    const number = bits.getFloat64(0);
    return Number.isFinite(number) ? String(number) : '0';
  },
];
const number = () => pick(NUMBERS)();

const space = () => pick(['', '', '', ' ', '\t', '\r', '  ']);
const spaced = (text) => `${space()}${text}${space()}`;

function value(depth) {
  const kind = below(depth > 2 ? 4 : 8);
  if (kind === 0) return pick(['true', 'false', 'null']);
  if (kind === 1) return string();
  if (kind < 4) return number();
  if (kind < 6) return `[${some(5, () => spaced(value(depth + 1))).join(',') || space()}]`;
  return `{${some(5, () => `${spaced(key())}:${spaced(value(depth + 1))}`).join(',') || space()}}`;
}

const ODD = ['"', '\\', '{', '}', '[', ']', ',', ':', '0', '1', '-', '.', 'e', ' ', '\t', 'n', '\u00a0', '\\u12'];

/** Leaves out, puts in or replaces one UTF-16 unit, or changes nothing. Half of a surrogate pair becomes U+FFFD, as in the file. */
function damaged(text) {
  const at = below(text.length);
  return (text.slice(0, at) + pick(['', pick(ODD)]) + text.slice(at + below(2))).toWellFormed();
}

/** Whether an object of a JSON text has a name twice. */
function repeats(json) {
  const open = [];
  for (const [token, text] of json.matchAll(/("(?:[^"\\]|\\.)*")\s*:|"(?:[^"\\]|\\.)*"|[{}]/g)) {
    if (token === '{') open.push(new Set());
    else if (token === '}') open.pop();
    else if (text) {
      const name = JSON.parse(text).toWellFormed();
      if (open.at(-1).has(name)) return true;
      open.at(-1).add(name);
    }
  }
  return false;
}

/** Makes a lone surrogate U+FFFD. JSON.stringify writes no other escape that starts with `\ud`. */
const wellFormed = (json) => json.replace(/\\(?:(ud[0-9a-f]{3})|.)/g, (escape, lone) => (lone ? '\ufffd' : escape));

function record(input) {
  let parsed;
  try {
    parsed = JSON.parse(input);
  } catch {
    return input;
  }
  if (repeats(input)) return `${input}\nrepeated name`;
  return [input, wellFormed(JSON.stringify(parsed)), wellFormed(JSON.stringify(parsed, null, 2))].join('\n');
}

const inputs = new Set();
while (inputs.size < 500) inputs.add(spaced(value(0)));
for (const input of [...inputs]) inputs.add(damaged(input));
inputs.delete('');
writeFileSync(new URL('stringify.txt', import.meta.url), `${[...inputs].map(record).join('\n\n')}\n`);
