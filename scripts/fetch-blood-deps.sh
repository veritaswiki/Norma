#!/usr/bin/env bash
# Populate Blood's workspace receipts before frozen checks on a fresh checkout.
set -euo pipefail
cd -P "$(dirname "$0")/.."
compiler=${1:-${NORMA_BLOOD_BIN:-blood}}
original=$(mktemp)
trap 'rm -f -- "$original"' EXIT
cp package.lock "$original"
"$compiler" pkg fetch
cmp "$original" package.lock || { echo "Blood changed package.lock during fetch" >&2; exit 1; }
