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
client_test() {
    python3 - "$client" "$1" <<'PY'
import subprocess, sys
subprocess.run([sys.executable, "-B", *sys.argv[1:]], check=True, timeout=45)
PY
}
version=$(python3 - "$package" <<'PY'
import json, sys, zipfile
with zipfile.ZipFile(sys.argv[1]) as archive:
    print(json.loads(archive.read("target.json"))["version"])
PY
)
case "$version" in
    2.*) export NORMA_PREVIEW_NAME=norma-preview-v2 ;;
    0.4.*) export NORMA_PREVIEW_NAME=norma-preview ;;
    *) echo "Unsupported preview version $version" >&2; exit 1 ;;
esac
preview
test -z "$(find "$TMPDIR" "$HOME" "$CODEX_HOME" -mindepth 1 -print -quit)"
if [[ $NORMA_PREVIEW_NAME == norma-preview-v2 ]]; then
    mkdir -p "$HOME/.local/opt/norma-preview"
    echo legacy > "$HOME/.local/opt/norma-preview/norma"
fi
preview --install
bin=$HOME/.local/opt/$NORMA_PREVIEW_NAME/norma
test "$("$bin" --version)" = "norma $version"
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
    client_test --all-tools-test
    client_test --read-test
    codex mcp remove "$NORMA_PREVIEW_NAME"
    codex mcp list --json | python3 -c 'import json, sys; sys.exit(bool(json.load(sys.stdin)))'
else
    echo "Codex absent, skipping registration tests" >&2
fi
cp -R "$HOME/.local/share" stores-before
preview --uninstall
test ! -L "$bin" && test ! -e "$(dirname "$bin")/$previous" || exit 1
diff -r stores-before "$HOME/.local/share"
if [[ $NORMA_PREVIEW_NAME == norma-preview-v2 ]]; then
    grep -qx legacy "$HOME/.local/opt/norma-preview/norma"
fi
