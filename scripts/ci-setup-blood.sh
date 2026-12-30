#!/usr/bin/env bash
# Install the pinned native compiler in an isolated GitHub Actions runner directory.
set -euo pipefail
version=${BLOOD_VERSION#v}
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "Invalid Blood version" >&2; exit 1; }
case "$(uname -sm)" in
  "Linux x86_64") host=linux-x86_64 ;;
  "Darwin arm64") host=macos-arm64 ;;
  *) echo "No CI toolchain for $(uname -sm)" >&2; exit 1 ;;
esac
dir=$(mktemp -d "$RUNNER_TEMP/norma-blood.XXXXXXXX")
archive="blood-$version-$host.tar.gz"
base="https://github.com/anomalyco/blood/releases/download/v$version"
download() {
  curl --proto '=https' --proto-redir '=https' --retry 3 --max-time 180 -fsSL "$base/$1" -o "$dir/$1"
}
case "$version-$host" in
  0.0.26-linux-x86_64) digest=48d8559540831112ae35d5699db990eec5176566eee8e3ac29505fd34e62c1e6 ;;
  0.0.26-macos-arm64) digest=d057a989731a975d68da322a5cee546b72dff5a0553ae9a7df0bf3cdbe2bf028 ;;
  *) # Explicit manual workflow override.
    download SHA256SUMS.txt
    digest=$(awk -v file="$archive" '$2 == file {print $1}' "$dir/SHA256SUMS.txt")
    [[ $digest =~ ^[0-9a-f]{64}$ ]] || { echo "Missing or ambiguous toolchain checksum" >&2; exit 1; }
    ;;
esac
download "$archive"
(cd "$dir" && printf '%s  %s\n' "$digest" "$archive" | shasum -a 256 -c - && tar -xzf "$archive")
export BLOOD_TOOLCHAIN=local
bash scripts/verify-blood-compiler.sh "$dir/blood" "$version"
echo "$dir" >> "$GITHUB_PATH"
echo "BLOOD_TOOLCHAIN=local" >> "$GITHUB_ENV"
bash scripts/fetch-blood-deps.sh "$dir/blood"
