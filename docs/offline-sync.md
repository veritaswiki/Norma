# Offline exchange · 离线同步

A v2 JSONL export contains the selected **history**, including superseded claims, evidence and referenced blobs. Treat the whole file as sensitive. Use trusted sources, a private temporary directory, and an offline backup before changing a real store. Spaces filter records. Anyone who can read a store may access its other spaces and blobs.

## Try two local stores

After the [v2 build](../README.md#try-the-cli), run this example from the checkout in Bash. It creates a competing observation at the receiving end. No network, extra service or key is needed.

```bash
(
  set -euo pipefail
  umask 077
  work=$(mktemp -d)
  trap 'rm -rf -- "$work"' EXIT
  demo_peer() { ./target/release/norma --data-dir "$work/$1" --json "${@:2}"; }
  demo_peer a claim --space shared --slot svc.port --value 9090 >/dev/null
  demo_peer a claim --space local --slot svc.port --value 9999 >/dev/null
  demo_peer b claim --space shared --slot svc.port --value 7070 >/dev/null
  demo_peer a admin export --space shared --out "$work/shared.jsonl"
  demo_peer b admin import "$work/shared.jsonl" --space shared --verify-only |
    jq -e '.claims_imported == 1 and .head_seq == 1'
  demo_peer b admin export --format backup --out "$work/backup"
  demo_peer b admin sync "$work/shared.jsonl" --space shared |
    jq -e '.merged_added == 1 and .contested_slots == 1'
  demo_peer b admin sync "$work/shared.jsonl" --space shared |
    jq -e '.merged_added == 0 and .head_seq == 2'
  demo_peer b inspect --space shared --contested | jq '.contested[].tip_ids'
)
```

- `--space` selects one space on export, import and sync. Omitting it selects all spaces. Both `--out -` and a file contain the referenced blobs. Shell redirection uses your own umask.
- `admin import --verify-only` and `--dry-run` check the bundle without updating the store. A selected blob reference must be satisfied by the bundle or the destination. Verification does not establish who sent the file or whether all claims arrived. Check the sender and transport separately.
- `admin sync` can also read a local v2 directory. Repeat a merge to pick up later changes. Equal IDs are deduplicated. Concurrent claims stay contested until a verified update covers every tip, as in the [arbitration example](mcp.md#two-clients-and-a-restart).
- `admin export --format backup` is a full-store snapshot. Use a new private directory. Preserve that copy and verify it separately before recovery. A merge can append more than one log entry and has no batch rollback guarantee.

## Optional signed and encrypted rehearsal

Run `bash scripts/test-offline-sync.sh` on a machine with Bash, jq, GnuPG including `gpgconf` and [`--assert-signer`](https://www.gnupg.org/documentation/manuals/gnupg/GPG-Configuration-Options.html). The [test](../scripts/test-offline-sync.sh) creates two disposable keyrings, verifies the expected sender and successful decryption, then validates and merges one synthetic space. It rejects unsigned data, an unexpected signer and a signed message without encryption. A second application must preserve the conflict and the original blob. You can also opt into this rehearsal via `python3 -B scripts/verify-norma.py --tier l2 --include-offline-sync --json` (or combine `--include-offline-sync` with `--tier l3 --include-perf`).

This is a local integration test. It never distributes keys or sends files to a peer. The empty passphrases apply only to throwaway test keys. It writes temporary plaintext. For real data, authenticate fingerprints independently, review the selected history, and use your established key management and transport policies. A decryption process can emit plaintext before it reports a failure. Never pipe its output into a live writer.

离线演练只在临时目录里处理模拟记录和一次性密钥。确认发送者、解密成功和导入预检通过后才执行同步。拒收未签名、签名者不符或仅签名未加密的数据。正式交接还需核验身份、审阅历史记录、保护明文并管理密钥。核心程序没有增加网络监听、静态加密或 GnuPG 运行依赖。
