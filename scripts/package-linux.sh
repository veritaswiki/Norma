#!/usr/bin/env bash
set -euo pipefail
cd -P "$(dirname "$0")/.."
[[ $(uname -sm) == 'Linux x86_64' ]]
BLOOD_BIN="${NORMA_BLOOD_BIN:-$(command -v blood || echo "$HOME/.blood/bin/blood")}"
TARGET_DIR="${NORMA_TARGET_DIR:-$PWD/target}"
mkdir -p "$TARGET_DIR/release"
"$BLOOD_BIN" check --frozen
"$BLOOD_BIN" build --release norma_cli.main -o "$TARGET_DIR/release/norma"
python3 -B - <<'PY' > "$TARGET_DIR/dependencies.txt"
import re
from pathlib import Path
lock = Path("package.lock").read_text(encoding="utf-8")
pkgs = sorted(set(re.findall(r'(?m)^\s*name:\s*"([^"]+)"', lock)))
print("norma_cli 2.0.0 Apache-2.0")
for p in pkgs:
    print(f"{p} blood-v0.0.26")
PY
python3 -B scripts/package_preview.py \
  --repo "$PWD" \
  --target linux-x86_64 --mcpb \
  --binary "$TARGET_DIR/release/norma" \
  --dependencies "$TARGET_DIR/dependencies.txt"
