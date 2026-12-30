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

if [[ -z "$BINARY_PATH" && "$DRY_RUN" -eq 0 && "$HOST_OS_ARCH" != "Darwin arm64" ]]; then
  echo "package-macos.sh: building from source requires macOS Apple Silicon (Darwin arm64); current host is '$HOST_OS_ARCH'. Pass --binary <path> to package a prebuilt binary or --dry-run to validate." >&2
  exit 1
fi

if [[ "$DRY_RUN" -eq 1 ]]; then
  MODE="native-build"
  if [[ -n "$BINARY_PATH" ]]; then
    MODE="prebuilt-binary"
  fi
  VERSION=$(python3 -B -c 'from pathlib import Path; from scripts.package_preview import read_workspace_version; print(read_workspace_version(Path(".")))')
  TOOLCHAIN=$(sed -nE 's/^[[:space:]]*toolchain:[[:space:]]*"([^"]+)".*/\1/p' workspace.blood)
  [[ -n "$TOOLCHAIN" ]] || { echo "Missing Blood toolchain" >&2; exit 1; }
  echo "mode=$MODE version='$VERSION' toolchain='v${TOOLCHAIN#v}' blood_db='$BLOOD_DB' host='$HOST_OS_ARCH' blood_bin='$BLOOD_BIN' binary='${BINARY_PATH:-$TARGET_DIR/release/norma}' output='${OUTPUT_PATH:-auto}'"
  exit 0
fi

PACKAGER_ARGS=(
  python3 -B scripts/package_preview.py
  --repo "$PWD"
  --target darwin-arm64
)

if [[ -z "$BINARY_PATH" ]]; then
  mkdir -p "$TARGET_DIR/release"
  bash scripts/fetch-blood-deps.sh "$BLOOD_BIN"
  "$BLOOD_BIN" --db "$BLOOD_DB" check --frozen
  "$BLOOD_BIN" --db "$BLOOD_DB" build --frozen --release norma_cli.main -o "$TARGET_DIR/release/norma"
  staging=$(mktemp -d)
  trap 'rm -rf -- "$staging"' EXIT
  BINARY_PATH="$staging/norma"
  # Apple linkers may ad hoc sign native arm64 output. Stamp only a staged,
  # unsigned copy and sign it again after deriving the content UUID.
  cp "$TARGET_DIR/release/norma" "$staging/unsigned"
  if codesign -d "$staging/unsigned" >/dev/null 2>&1; then
    codesign --remove-signature "$staging/unsigned"
  fi
  python3 -B scripts/macos_uuid.py "$staging/unsigned" "$BINARY_PATH"
  codesign --sign - --identifier io.github.veritaswiki.norma --timestamp=none "$BINARY_PATH"
  xcrun dwarfdump --uuid "$BINARY_PATH" | grep ' (arm64) '
  codesign --verify --strict "$BINARY_PATH"

fi

PACKAGER_ARGS+=(--binary "$BINARY_PATH")
if [[ -n "$OUTPUT_PATH" ]]; then
  PACKAGER_ARGS+=(--output "$OUTPUT_PATH")
fi
if [[ -n "$DEPS_PATH" ]]; then
  PACKAGER_ARGS+=(--dependencies "$DEPS_PATH")
fi

"${PACKAGER_ARGS[@]}"
