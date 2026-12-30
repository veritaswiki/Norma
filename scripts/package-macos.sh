#!/usr/bin/env bash
# Package Norma v2 preview zipapp for macOS Apple Silicon (aarch64-macos).
# Supports native Blood build on macOS arm64 or packaging a prebuilt binary via --binary.
set -euo pipefail

usage() {
  cat <<'EOF'
Usage: scripts/package-macos.sh [OPTIONS]

Build or package the Norma v2 preview zipapp (.pyz + .pyz.sha256) for macOS Apple Silicon.

Options:
  --binary PATH         Package a precompiled norma binary instead of running blood build.
  --output PATH         Override output .pyz path (default: target/norma-<version>-darwin-arm64.pyz).
  --dependencies PATH   Path to pre-generated dependencies.txt (optional with --binary).
  --dry-run             Validate arguments and print the packaging plan without building or writing files.
  -h, --help            Show this help message and exit.
EOF
}

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BINARY_PATH=""
OUTPUT_PATH=""
DEPS_PATH=""
DRY_RUN=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --binary)
      [[ $# -ge 2 ]] || { echo "package-macos.sh: --binary requires a path" >&2; exit 2; }
      BINARY_PATH="$2"
      shift 2
      ;;
    --output)
      [[ $# -ge 2 ]] || { echo "package-macos.sh: --output requires a path" >&2; exit 2; }
      OUTPUT_PATH="$2"
      shift 2
      ;;
    --dependencies)
      [[ $# -ge 2 ]] || { echo "package-macos.sh: --dependencies requires a path" >&2; exit 2; }
      DEPS_PATH="$2"
      shift 2
      ;;
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "package-macos.sh: unknown argument: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

resolve_abs() {
  case "$1" in
    /*) printf '%s\n' "$1" ;;
    *) printf '%s/%s\n' "$PWD" "$1" ;;
  esac
}

if [[ -n "$BINARY_PATH" ]]; then
  BINARY_PATH="$(resolve_abs "$BINARY_PATH")"
fi
if [[ -n "$OUTPUT_PATH" ]]; then
  OUTPUT_PATH="$(resolve_abs "$OUTPUT_PATH")"
fi
if [[ -n "$DEPS_PATH" ]]; then
  DEPS_PATH="$(resolve_abs "$DEPS_PATH")"
fi

cd -P "$REPO_ROOT"

if [[ -n "$BINARY_PATH" ]]; then
  if [[ ! -f "$BINARY_PATH" ]]; then
    echo "package-macos.sh: binary not found: $BINARY_PATH" >&2
    exit 1
  fi
  if [[ ! -s "$BINARY_PATH" ]]; then
    echo "package-macos.sh: binary is empty: $BINARY_PATH" >&2
    exit 1
  fi
fi

if [[ -n "$DEPS_PATH" && ! -f "$DEPS_PATH" ]]; then
  echo "package-macos.sh: dependencies file not found: $DEPS_PATH" >&2
  exit 1
fi

HOST_OS_ARCH="$(uname -sm)"
BLOOD_BIN="${NORMA_BLOOD_BIN:-$(command -v blood || echo "$HOME/.blood/bin/blood")}"
BLOOD_DB="${NORMA_BLOOD_DB:-/tmp/blood-db-pkg-macos}"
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

if [[ -z "$BINARY_PATH" && "$DRY_RUN" -eq 0 && "$HOST_OS_ARCH" != "Darwin arm64" ]]; then
  echo "package-macos.sh: building from source requires macOS Apple Silicon (Darwin arm64); current host is '$HOST_OS_ARCH'. Pass --binary <path> to package a prebuilt binary or --dry-run to validate." >&2
  exit 1
fi

if [[ "$DRY_RUN" -eq 1 ]]; then
  MODE="native-build"
  if [[ -n "$BINARY_PATH" ]]; then
    MODE="prebuilt-binary"
  fi
  echo "mode=$MODE version='$VERSION' toolchain='$TOOLCHAIN' host='$HOST_OS_ARCH' blood_bin='$BLOOD_BIN' blood_db='$BLOOD_DB' binary='${BINARY_PATH:-$TARGET_DIR/release/norma}' output='${OUTPUT_PATH:-auto}'"
  exit 0
fi

PACKAGER_ARGS=(
  python3 -B scripts/package_preview.py
  --repo "$PWD"
  --target darwin-arm64
)

if [[ -z "$BINARY_PATH" ]]; then
  mkdir -p "$TARGET_DIR/release"
  "$BLOOD_BIN" --db "$BLOOD_DB" check --frozen
  "$BLOOD_BIN" --db "$BLOOD_DB" build --release norma_cli.main -o "$TARGET_DIR/release/norma"
  staging=$(mktemp -d)
  trap 'rm -rf -- "$staging"' EXIT
  BINARY_PATH="$staging/norma"
  python3 -B scripts/macos_uuid.py "$TARGET_DIR/release/norma" "$BINARY_PATH"
  codesign --sign - --identifier io.github.veritaswiki.norma --timestamp=none "$BINARY_PATH"
  xcrun dwarfdump --uuid "$BINARY_PATH" | grep ' (arm64) '
  codesign --verify --strict "$BINARY_PATH"

  if [[ -z "$DEPS_PATH" ]]; then
    DEPS_PATH="$TARGET_DIR/dependencies-darwin-arm64.txt"
    python3 -B - "$VERSION" "$TOOLCHAIN" <<'PY' > "$DEPS_PATH"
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
  fi
else
  if ! python3 -B - "$BINARY_PATH" <<'PY'
import sys
magic = open(sys.argv[1], 'rb').read(4)
sys.exit(0 if magic in (b'\xcf\xfa\xed\xfe', b'\xfe\xed\xfa\xcf', b'\xca\xfe\xba\xbe', b'\xbe\xba\xfe\xca') else 1)
PY
  then
    echo "package-macos.sh: warning: $BINARY_PATH does not have a Mach-O header (continuing because --binary was explicitly specified)" >&2
  fi
fi

PACKAGER_ARGS+=(--binary "$BINARY_PATH")
if [[ -n "$OUTPUT_PATH" ]]; then
  PACKAGER_ARGS+=(--output "$OUTPUT_PATH")
fi
if [[ -n "$DEPS_PATH" ]]; then
  PACKAGER_ARGS+=(--dependencies "$DEPS_PATH")
fi

"${PACKAGER_ARGS[@]}"
