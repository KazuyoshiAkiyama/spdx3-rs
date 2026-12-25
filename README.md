<!--
SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
SPDX-License-Identifier: MIT OR Apache-2.0
-->

# spdx3-rs

spdx3-rs is a Rust library for SPDX 3 documents in JSON-LD. It is at an early stage and cannot read a document yet.

The library is planned to read a document, follow the links between its elements, search and change it, and write it back. It is meant to compile to WebAssembly as well.

spdx3-rs is not an official product of the SPDX project.

## License

Licensed under either of the [MIT License](LICENSES/MIT.txt) or the [Apache License, Version 2.0](LICENSES/Apache-2.0.txt), at your option. `src/schema_table.rs` is extracted from the SPDX 3.0.1 JSON Schema and is also under the [Community Specification License 1.0](LICENSES/Community-Spec-1.0.txt). [SOURCES.md](tests/fixtures/SOURCES.md) gives the licenses of the test documents. Contributions are accepted under the same terms.
