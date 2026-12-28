#!/usr/bin/env bash
set -euo pipefail
cd -P "$(dirname "$0")/.."
[[ $(uname -sm) == 'Linux x86_64' ]]
export RUSTUP_TOOLCHAIN="${RUSTUP_TOOLCHAIN:-1.95.0}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}"
export RUSTFLAGS="--remap-path-prefix=$PWD=/norma --remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo"
export CFLAGS="-ffile-prefix-map=$PWD=/norma"
NORMA_DISTRIBUTION=1 cargo build --release --locked -p norma-cli
cargo tree --color never --locked -p norma-cli --prefix none --format '{p} {l}' | sed "s| ($PWD/[^)]*)||g" > "$CARGO_TARGET_DIR/dependencies.txt"
RUST_DOC="$(rustc --print sysroot)/share/doc/rust"
python3 -B scripts/package_preview.py \
  --repo "$PWD" \
  --target linux-x86_64 --mcpb \
  --binary "$CARGO_TARGET_DIR/release/norma" \
  --dependencies "$CARGO_TARGET_DIR/dependencies.txt" \
  --rust-doc "$RUST_DOC"
