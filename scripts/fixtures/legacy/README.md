# Frozen synthetic store samples

The two files in each directory are the segment and metadata of a disposable
NMG1 store. [SHA256SUMS](SHA256SUMS) records the bytes checked into this tree.
The [client tests](../../test_client_consistency.py) copy them to private
temporary directories. Both CLI and MCP must report `rebuild required` before
creating any v2 files. Keep the originals intact.

- `v0.4.2` comes from `crates/norma-store/tests/fixtures/v0.4.2-snapshot/`
  in the repository's `v0.4.4` tag. The space `compat-v042` includes a
  superseded port, a conflict and a pinned guard.
- `v0.4.4` was generated on Linux x86-64 with the executable from the
  [published v0.4.4 zipapp](https://github.com/veritaswiki/Norma/releases/tag/v0.4.4)
  after verifying its SHA-256 against the [preview instructions](../../../docs/linux-preview.md).
  A read with that binary confirmed a conflict between 9090 and 7070.
  The store's timestamps and IDs vary across runs. Only the compacted
  `nmg1.seg` and `nmg1.meta` were retained.

To generate an equivalent 0.4.4 sample, set `NORMA_044` to the verified
executable extracted from that zipapp, then use Bash and jq.

```bash
set -eu
test "$("$NORMA_044" --version)" = "norma 0.4.4"
sample=$(mktemp -d)
legacy_port() {
  "$NORMA_044" --data-dir "$sample" assert --space compat-v044 --kind state \
    --subject svc:api --slot port --value "$1" --witness tool_receipt \
    --evidence-ref "demo:$1" --json "${@:2}"
}
old=$(legacy_port 8080 | jq -er .atom.atom_id)
legacy_port 9090 --supersedes-id "$old" | jq .superseded_ids
legacy_port 7070 --read-cut-seq 0 | jq .contested_conflict_group
"$NORMA_044" --data-dir "$sample" compact --json | jq -e .integrity_ok
"$NORMA_044" --data-dir "$sample" compile --space compat-v044 \
  --query 'svc:api port' --max-tokens 256 --format json | jq -r .full_text
sha256sum "$sample"/nmg1.{meta,seg}
```

## Linux I/O check

To verify the old backends, set `NORMA_044` as above and run this from the
repository root on Linux with `strace`, jq and permission to use io_uring.
Disable memory mapping in both runs. The trace must contain actual operations
on the ring or a positional read of the segment, as appropriate. A call to
`io_uring_setup` by itself does not establish which path read the data.

```bash
(
  set -euo pipefail
  umask 077
  test "$("$NORMA_044" --version)" = "norma 0.4.4"
  root=$(mktemp -d)
  trap 'rm -rf -- "$root"' EXIT
  (cd scripts/fixtures/legacy && sha256sum -c SHA256SUMS)
  for mode in uring direct; do
    mkdir "$root/$mode"
    cp scripts/fixtures/legacy/v0.4.4/nmg1.* "$root/$mode/"
    unset NORMA_DISABLE_URING
    if [[ "$mode" == direct ]]; then export NORMA_DISABLE_URING=1; fi
    NORMA_MMAP=0 strace -f -yy -s 12 -e trace=io_uring_setup,io_uring_enter,pread64,read \
      -o "$root/$mode.trace" "$NORMA_044" --data-dir "$root/$mode" compile \
      --space compat-v044 --query 'svc:api port' --max-tokens 256 --format json |
      jq -er .full_text > "$root/$mode.txt"
  done
  grep -E 'io_uring_enter.* = [1-9]' "$root/uring.trace"
  grep -E 'pread64.*nmg1.seg.*4096\) = [1-9]' "$root/direct.trace"
  cmp "$root/uring.txt" "$root/direct.txt"
  grep 'PROBE_REQUIRED' "$root/direct.txt"
)
```

A host that blocks io_uring cannot establish coverage of that backend. V2
uses its own log and blob readers. These legacy switches do not select a
v2 backend.
