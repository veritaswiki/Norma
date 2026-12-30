# Third-party notices

Norma v2 (`2.0.0`) is pure Blood (`0.0.26`) with zero vendored dependencies and zero FFI/C libraries. `package.lock` pins every external package version, Git commit, and BLAKE3 content hash.

## Locked Blood packages (`package.lock`)

All 6 locked external packages come from the Blood standard package collection ([anomalyco/blood](https://github.com/anomalyco/blood), `refs/tags/v0.0.26`, commit `5e39bf1df33b6f948a10ad29dc8060682bf0233d`):

| Package | Role in Norma v2 |
| --- | --- |
| `bitmap` (`0.1.0`) | Compressed Roaring bitmaps for inverted posting lists in `norma_store` |
| `graph` (`0.1.0`) | Compact `CsrUnGraph` for 1–3 hop entity/causal recall expansion in `norma_store` |
| `jsonrpc` (`0.1.0`) | JSON-RPC 2.0 protocol types and framing in `norma_mcp` |
| `regex` (`0.1.0`) | Linear-time `AhoCorasick` and `Matcher` for 28-class secret/PII redaction in `norma_core` |
| `trie` (`0.1.0`) | Prefix `RadixMap` for slot prefix lookup in `norma_store` |
| `verify` (`0.1.0`) | Property/model verification helpers in `norma_eval` |

Check the Blood toolchain's `LICENSE`, `THIRD-PARTY-NOTICES.md`, and `UNICODE-LICENSE.txt` alongside `licenses/` before redistributing compiled binaries.

## Built-in EN/ZH concept synsets

`packages/norma_core/concepts.blood` contains project-authored bilingual English/Chinese engineering concept synsets and trigram tokenizers with zero external lexicon downloads or runtime data files.

## Historical v0.4.x preview notices

Published `v0.4.4` binary preview archives were built from the historical Rust tree and bundle their corresponding license files (`licenses/*.txt`, `NOTICE`, and `Cargo.lock` inside each archive). External public benchmarks referenced in historical `v0.4.3` results retain their upstream licenses (e.g., [LongMemEval-cleaned](https://huggingface.co/datasets/xiaowu0162/longmemeval-cleaned/tree/98d7416c24c778c2fee6e6f3006e7a073259d48f) MIT; [LoCoMo](https://github.com/snap-research/locomo/blob/3eb6f2c585f5e1699204e3c3bdf7adc5c28cb376/LICENSE.txt) CC BY-NC 4.0) and are not distributed with Norma.

## NVIDIA Inception program badge

The unmodified PNG at `site/public/assets/nvidia-inception-program-badge.png` is from NVIDIA’s official Inception member badge download (Zip Inception Badges, 2023-08-08). It is included solely to identify Norma’s program membership on the project website and README. The badge remains NVIDIA intellectual property, is not covered by Norma’s Apache-2.0 license, and no rights to reuse the mark are granted by this repository. Consult the [NVIDIA member badge guidelines](https://design.nvidia.com/partners/inception/nvidia-inception-program/member-badge) for permitted use.

© 2025 NVIDIA, the NVIDIA logo, and NVIDIA Inception are trademarks and/or registered trademarks of NVIDIA Corporation in the U.S. and other countries.
