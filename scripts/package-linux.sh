#!/usr/bin/env bash
set -euo pipefail
cd -P "$(dirname "$0")/.."
[[ $(uname -sm) == 'Linux x86_64' ]]
BLOOD_BIN="${NORMA_BLOOD_BIN:-$(command -v blood || echo "$HOME/.blood/bin/blood")}"
BLOOD_DB="${NORMA_BLOOD_DB:-/tmp/blood-db-pkg}"
TARGET_DIR="${NORMA_TARGET_DIR:-$PWD/target}"
META="$(python3 -B - <<'PY'
import re
from pathlib import Path
vm = re.search(r'(?m)^\s*version:\s*"([^"]+)"', Path("packages/norma_cli/package.blood").read_text(encoding="utf-8"))
tm = re.search(r'(?m)^\s*toolchain:\s*"([^"]+)"', Path("workspace.blood").read_text(encoding="utf-8"))
if not vm or not tm:
    raise SystemExit("missing version or toolchain in workspace manifests")
print(f"{vm.group(1)} v{tm.group(1).lstrip('v')}")
PY
)"
read -r VERSION TOOLCHAIN <<< "$META"
mkdir -p "$TARGET_DIR/release"
"$BLOOD_BIN" --db "$BLOOD_DB" check --frozen
"$BLOOD_BIN" --db "$BLOOD_DB" build --release norma_cli.main -o "$TARGET_DIR/release/norma"
python3 -B - "$VERSION" "$TOOLCHAIN" <<'PY' > "$TARGET_DIR/dependencies.txt"
import re
import sys
from pathlib import Path
version, toolchain = sys.argv[1], sys.argv[2]
lock = Path("package.lock").read_text(encoding="utf-8")
pkgs = sorted(set(re.findall(r'(?m)^\s*name:\s*"([^"]+)"', lock)))
print(f"norma_cli {version} Apache-2.0")
for p in pkgs:
    print(f"{p} blood-{toolchain}")
PY
python3 -B scripts/package_preview.py \
  --repo "$PWD" \
  --target linux-x86_64 --mcpb \
  --binary "$TARGET_DIR/release/norma" \
  --output "$TARGET_DIR/norma-${VERSION}-linux-x86_64.pyz" \
  --dependencies "$TARGET_DIR/dependencies.txt"
