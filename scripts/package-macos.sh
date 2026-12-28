#!/usr/bin/env bash
# Package Norma preview zipapp for macOS Apple Silicon (aarch64-apple-darwin).
# Supports native build on macOS arm64 or packaging a prebuilt binary via --binary.
set -euo pipefail

usage() {
  cat <<'EOF'
Usage: scripts/package-macos.sh [OPTIONS]

Build or package the Norma preview zipapp (.pyz + .pyz.sha256) for macOS Apple Silicon (aarch64-apple-darwin).

Options:
  --binary PATH         Package a precompiled norma binary instead of running cargo build.
  --output PATH         Override output .pyz path (default: target/norma-<version>-darwin-arm64.pyz).
  --dependencies PATH   Path to pre-generated dependencies.txt (optional with --binary).
  --rust-doc PATH       Path to Rust share/doc/rust directory (optional with --binary).
  --dry-run             Validate arguments and print the packaging plan without building or writing files.
  -h, --help            Show this help message and exit.
EOF
}

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BINARY_PATH=""
OUTPUT_PATH=""
DEPS_PATH=""
RUST_DOC_PATH=""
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
    --rust-doc)
      [[ $# -ge 2 ]] || { echo "package-macos.sh: --rust-doc requires a path" >&2; exit 2; }
      RUST_DOC_PATH="$2"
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

# Cargo resolves symlinks (including macOS /var -> /private/var) before
# displaying paths. Remap and strip the same physical prefix in both builds.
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
RUST_TARGET="aarch64-apple-darwin"
TOOLCHAIN="${RUSTUP_TOOLCHAIN:-stable}"
TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}"

if [[ -z "$BINARY_PATH" && "$DRY_RUN" -eq 0 && "$HOST_OS_ARCH" != "Darwin arm64" ]]; then
  echo "package-macos.sh: building from source requires macOS Apple Silicon (Darwin arm64); current host is '$HOST_OS_ARCH'. Pass --binary <path> to package a prebuilt binary or --dry-run to validate." >&2
  exit 1
fi

if [[ "$DRY_RUN" -eq 1 ]]; then
  MODE="native-build"
  if [[ -n "$BINARY_PATH" ]]; then
    MODE="prebuilt-binary"
  fi
  echo "mode=$MODE host='$HOST_OS_ARCH' rust_target=$RUST_TARGET toolchain=$TOOLCHAIN binary='${BINARY_PATH:-$TARGET_DIR/$RUST_TARGET/release/norma}' output='${OUTPUT_PATH:-auto}'"
  exit 0
fi

PACKAGER_ARGS=(
  python3 -B scripts/package_preview.py
  --repo "$PWD"
  --target darwin-arm64
)

if [[ -z "$BINARY_PATH" ]]; then
  export RUSTUP_TOOLCHAIN="$TOOLCHAIN"
  export CARGO_TARGET_DIR="$TARGET_DIR"
  export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-13.0}"
  export RUSTFLAGS="--remap-path-prefix=$PWD=/norma --remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo"
  export CFLAGS="-ffile-prefix-map=$PWD=/norma"

  # Recent dyld requires LC_UUID. Delay ad hoc signing until the final
  # stripped bytes determine the UUID. Only stamp our own fresh builds.
  linker="$(rustc --print sysroot)/lib/rustlib/$RUST_TARGET/bin/gcc-ld/ld64.lld"
  [[ -x "$linker" ]] || { echo "Missing Rust Mach-O linker: $linker" >&2; exit 1; }
  export ZERO_AR_DATE=1
  NORMA_DISTRIBUTION=1 cargo rustc --release --locked --target "$RUST_TARGET" \
    -p norma-cli --bin norma -- -C "link-arg=-fuse-ld=$linker" -C link-arg=-Wl,-no_adhoc_codesign
  staging=$(mktemp -d)
  trap 'rm -rf -- "$staging"' EXIT
  BINARY_PATH="$staging/norma"
  python3 -B scripts/macos_uuid.py "$CARGO_TARGET_DIR/$RUST_TARGET/release/norma" "$BINARY_PATH"
  codesign --sign - --identifier io.github.veritaswiki.norma --timestamp=none "$BINARY_PATH"
  xcrun dwarfdump --uuid "$BINARY_PATH" | grep ' (arm64) '
  codesign --verify --strict "$BINARY_PATH"

  if [[ -z "$DEPS_PATH" ]]; then
    DEPS_PATH="$CARGO_TARGET_DIR/dependencies-darwin-arm64.txt"
    cargo tree --color never --locked -p norma-cli --target "$RUST_TARGET" --prefix none --format '{p} {l}' \
      | sed "s| ($PWD/[^)]*)||g" > "$DEPS_PATH"
  fi
  if [[ -z "$RUST_DOC_PATH" ]]; then
    RUST_DOC_PATH="$(rustc --print sysroot)/share/doc/rust"
  fi
else
  # Warn (do not fail) if a prebuilt binary does not start with a Mach-O / Fat magic header.
  if ! python3 - "$BINARY_PATH" <<'PY'
import sys
magic = open(sys.argv[1], 'rb').read(4)
sys.exit(0 if magic in (b'\xcf\xfa\xed\xfe', b'\xfe\xed\xfa\xcf', b'\xca\xfe\xba\xbe', b'\xbe\xba\xfe\xca') else 1)
PY
  then
    echo "package-macos.sh: warning: $BINARY_PATH does not have a Mach-O header (continuing because --binary was explicitly specified)" >&2
  fi
  PACKAGER_ARGS+=(--allow-missing-rust-doc)
fi

PACKAGER_ARGS+=(--binary "$BINARY_PATH")
if [[ -n "$OUTPUT_PATH" ]]; then
  PACKAGER_ARGS+=(--output "$OUTPUT_PATH")
fi
if [[ -n "$DEPS_PATH" ]]; then
  PACKAGER_ARGS+=(--dependencies "$DEPS_PATH")
fi
if [[ -n "$RUST_DOC_PATH" ]]; then
  PACKAGER_ARGS+=(--rust-doc "$RUST_DOC_PATH")
fi

"${PACKAGER_ARGS[@]}"
