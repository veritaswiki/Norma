#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
[[ $(uname -sm) == 'Linux x86_64' ]]
export RUSTUP_TOOLCHAIN=1.95.0 CARGO_TARGET_DIR="$PWD/target"
export RUSTFLAGS="--remap-path-prefix=$PWD=/norma --remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo"
export CFLAGS="-ffile-prefix-map=$PWD=/norma"
NORMA_DISTRIBUTION=1 cargo build --release --locked -p norma-cli
cargo tree --locked -p norma-cli --prefix none --format '{p} {l}' | sed "s| ($PWD/[^)]*)||g" > target/dependencies.txt
export RUST_DOC="$(rustc --print sysroot)/share/doc/rust"
python3 - <<'PY'
import hashlib, os, tomllib, zipfile
from pathlib import Path

version = tomllib.loads(Path('Cargo.toml').read_text())['workspace']['package']['version']
out = Path(f'target/norma-{version}-linux-x86_64.pyz')
rust = Path(os.environ['RUST_DOC'])
files = {str(p): p for p in Path('licenses').glob('*.txt')}
for name in ('LICENSE', 'NOTICE', 'THIRD_PARTY.md', 'Cargo.lock'):
    files[name] = Path(name)
for p in [rust/'COPYRIGHT-library.html', *(rust/'licenses').glob('*.txt')]:
    files['rust/'+str(p.relative_to(rust))] = p
files['dependencies.txt'] = Path('target/dependencies.txt')
files['norma'] = Path('target/release/norma')
files['__main__.py'] = Path('scripts/preview.py')
with zipfile.ZipFile(out, 'w') as archive:
    for name, path in sorted(files.items()):
        archive.writestr(zipfile.ZipInfo(name), path.read_bytes(), zipfile.ZIP_DEFLATED, 9)
digest = hashlib.sha256(out.read_bytes()).hexdigest()
out.with_suffix('.pyz.sha256').write_text(f'{digest}  {out.name}\n')
print(digest, out)
PY
