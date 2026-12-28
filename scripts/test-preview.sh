#!/usr/bin/env bash
# Run against a locally built zipapp. Never use the caller's Codex profile.
set -euo pipefail
package=$(realpath "$1")
client=$(realpath "$(dirname "$0")/codex-tools.py")
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
export HOME="$scratch/home" CODEX_HOME="$scratch/codex" TMPDIR="$scratch/tmp"
mkdir "$HOME" "$CODEX_HOME" "$TMPDIR"
cd "$scratch"
preview() { python3 "$package" "$@"; }
preview
test -z "$(find "$TMPDIR" "$HOME" "$CODEX_HOME" -mindepth 1 -print -quit)"
preview --install
bin=$HOME/.local/opt/norma-preview/norma
previous=$(readlink "$bin")
python3 - "$package" <<'PY'
import sys, zipfile
with zipfile.ZipFile(sys.argv[1]) as src, zipfile.ZipFile('broken.pyz', 'w') as dst:
    dst.writestr('__main__.py', src.read('__main__.py'))
    if 'target.json' in src.namelist():
        dst.writestr('target.json', src.read('target.json'))
    dst.writestr('norma', b'not an executable')
PY
if python3 broken.pyz --install; then exit 1; fi
test "$(readlink "$bin")" = "$previous"
test -x "$bin"
test ! -e "$CODEX_HOME/config.toml"
mkdir -p "$HOME/.local/share/norma-preview-old"
echo keep > "$HOME/.local/share/norma-preview-old/data"
if command -v codex >/dev/null; then
    preview --codex-add
    cp "$CODEX_HOME/config.toml" before
    if preview --codex-add; then exit 1; fi
    cmp before "$CODEX_HOME/config.toml"
    timeout 30 python3 "$client" --all-tools-test
    timeout 30 python3 "$client" --read-test
    codex mcp remove norma-preview
    codex mcp list --json | python3 -c 'import json, sys; sys.exit(bool(json.load(sys.stdin)))'
fi
preview --uninstall
test ! -L "$bin" && test ! -e "$(dirname "$bin")/$previous" || exit 1
grep -x keep "$HOME/.local/share/norma-preview-old/data"
