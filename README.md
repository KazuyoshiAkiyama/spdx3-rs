<!--
SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
SPDX-License-Identifier: MIT OR Apache-2.0
-->

# spdx3-rs

spdx3-rs is a Rust library that reads, searches, edits and writes SPDX 3 documents in JSON-LD. It also compiles to WebAssembly. It is at an early stage: it is not on crates.io, and its API can still change.

```rust,no_run
use spdx3_rs::{Change, Document, WriteOptions, json_string};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut document = Document::read(std::fs::File::open("sbom.spdx.json")?)?;
    for package in document.of_class("software_Package") {
        println!("{:?}, {} references", package.object().text("name"), package.referrers().count());
    }

    let first = document.find("zlib").nodes(&document)?.next().map(|node| node.at());
    if let Some(node) = first {
        let mut change = Change::new();
        change.set(node, "comment", &json_string("checked"));
        document.apply(change)?;
    }
    document.write_json(&WriteOptions::default(), std::io::stdout())?;
    Ok(())
}
```

What you can rely on:

- A document that is read and written keeps its order, its numbers as they are spelled (unless `Reader::javascript_numbers` is called), and properties that SPDX does not define. White space and the escapes of strings are not kept as written. Bytes that are not UTF-8, and lone surrogates such as `\ud83d`, are read as U+FFFD, and `ReadReport` tells it.
- A change is made whole or not at all, and can be undone.
- Input that is not a document gives an error, and so does an object with two properties of one name. So does input that is past a limit, for example more than 64 levels of nesting: the module `limits` lists all, which hold for changes too. `Reader::max_bytes` sets one for the size of the input. On `wasm32-unknown-unknown`, call `set_hash_seed` with a random number first, or a prepared document can take very long to read.

The library does not validate documents, convert other formats, read SPDX 2 documents, or process JSON-LD in general: it does not expand short ids or apply other contexts. To get a value as a type of your own, give the text of `Value` to a JSON library, for example `serde_json::from_str(&value.to_string())`. A JSON library can refuse numbers past its range.

spdx3-rs is not an official product of the SPDX project, and is not related to the crate `spdx-rs`, which is for SPDX 2.

## License

Licensed under either of the [MIT License](LICENSES/MIT.txt) or the [Apache License, Version 2.0](LICENSES/Apache-2.0.txt), at your option. `src/schema_table.rs` is extracted from the SPDX 3.0.1 JSON Schema and is also under the [Community Specification License 1.0](LICENSES/Community-Spec-1.0.txt). [SOURCES.md](tests/fixtures/SOURCES.md) gives the licenses of the test documents. Contributions are accepted under the same terms.
