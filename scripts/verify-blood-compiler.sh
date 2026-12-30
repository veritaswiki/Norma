#!/usr/bin/env bash
# Check the executable before running it, including on a cached local install.
set -euo pipefail
compiler=${1:?Expected a Blood executable}
version=${2#v}
if [[ "$version" == 0.0.26 && $(uname -sm) == "Linux x86_64" ]]; then
  expected=f6f1c44da629d35f7fc79dfb3fe16bbc4ed8aaeaba0877659229b579e2413f40
  actual=$(shasum -a 256 < "$compiler")
  [[ ${actual%% *} == "$expected" ]] || { echo "Blood executable checksum mismatch" >&2; exit 1; }
fi
BLOOD_TOOLCHAIN=local "$compiler" --version | grep -F "blood $version "
