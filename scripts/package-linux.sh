#!/usr/bin/env bash
set -euo pipefail
cd -P "$(dirname "$0")/.."
[[ $(uname -sm) == 'Linux x86_64' ]]
BLOOD_BIN="${NORMA_BLOOD_BIN:-$(command -v blood || echo "$HOME/.blood/bin/blood")}"
BLOOD_DB="${NORMA_BLOOD_DB:-/tmp/blood-db-pkg}"
TARGET_DIR="${NORMA_TARGET_DIR:-$PWD/target}"
VERSION=$(python3 -B -c 'from pathlib import Path; from scripts.package_preview import read_workspace_version; print(read_workspace_version(Path(".")))')
mkdir -p "$TARGET_DIR/release"
bash scripts/fetch-blood-deps.sh "$BLOOD_BIN"
"$BLOOD_BIN" --db "$BLOOD_DB" check --frozen
"$BLOOD_BIN" --db "$BLOOD_DB" build --frozen --release norma_cli.main -o "$TARGET_DIR/release/norma"
python3 -B scripts/package_preview.py \
  --repo "$PWD" \
  --target linux-x86_64 --mcpb \
  --binary "$TARGET_DIR/release/norma" \
  --output "$TARGET_DIR/norma-${VERSION}-linux-x86_64.pyz"
python3 -B scripts/check-mcp-registry.py --repo . \
  --candidate-bundle "$TARGET_DIR/norma-${VERSION}-linux-x64.mcpb"
