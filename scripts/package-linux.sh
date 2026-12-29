#!/usr/bin/env bash
set -euo pipefail
cd -P "$(dirname "$0")/.."
[[ $(uname -sm) == 'Linux x86_64' ]]
BLOOD_BIN="${NORMA_BLOOD_BIN:-$(command -v blood || echo "$HOME/.blood/bin/blood")}"
BLOOD_DB="${NORMA_BLOOD_DB:-/tmp/blood-db-pkg}"
TARGET_DIR="${NORMA_TARGET_DIR:-$PWD/target}"
VERSION="$(python3 -B - <<'PY'
import re
from pathlib import Path
m = re.search(r'(?m)^\s*version:\s*"([^"]+)"', Path("packages/norma_cli/package.blood").read_text(encoding="utf-8"))
if not m:
    raise SystemExit("missing version in packages/norma_cli/package.blood")
print(m.group(1))
PY
)"
mkdir -p "$TARGET_DIR/release"
"$BLOOD_BIN" --db "$BLOOD_DB" check --frozen
"$BLOOD_BIN" --db "$BLOOD_DB" build --release norma_cli.main -o "$TARGET_DIR/release/norma"
python3 -B - "$VERSION" <<'PY' > "$TARGET_DIR/dependencies.txt"
import re
import sys
from pathlib import Path
version = sys.argv[1]
lock = Path("package.lock").read_text(encoding="utf-8")
pkgs = sorted(set(re.findall(r'(?m)^\s*name:\s*"([^"]+)"', lock)))
print(f"norma_cli {version} Apache-2.0")
for p in pkgs:
    print(f"{p} blood-v0.0.26")
PY
python3 -B scripts/package_preview.py \
  --repo "$PWD" \
  --target linux-x86_64 --mcpb \
  --binary "$TARGET_DIR/release/norma" \
  --output "$TARGET_DIR/norma-${VERSION}-linux-x86_64.pyz" \
  --dependencies "$TARGET_DIR/dependencies.txt"
