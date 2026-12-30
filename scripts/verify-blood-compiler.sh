#!/usr/bin/env bash
# Check the executable before running it, including on a cached local install.
set -euo pipefail
compiler=${1:?Expected a Blood executable}
version=${2#v}
sha256_file() {
  local path=$1
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$path" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 < "$path" | awk '{print $1}'
  else
    python3 -B -c 'import hashlib, sys; print(hashlib.sha256(open(sys.argv[1], "rb").read()).hexdigest())' "$path"
  fi
}

# Also verify cached extracted compiler binaries against the official release archives.
expected=""
case "$version-$(uname -sm)" in
  "0.0.26-Linux x86_64") expected=f6f1c44da629d35f7fc79dfb3fe16bbc4ed8aaeaba0877659229b579e2413f40 ;;
  "0.0.26-Darwin arm64") expected=24396022cdd65d8bbf61c8f4d4e3e091847107a4add767a15f679929cf5aef7b ;;
esac
if [[ -n "$expected" ]]; then
  actual=$(sha256_file "$compiler")
  [[ "$actual" == "$expected" ]] || { echo "Blood executable checksum mismatch" >&2; exit 1; }
fi
BLOOD_TOOLCHAIN=local "$compiler" --version | grep -F "blood $version "
