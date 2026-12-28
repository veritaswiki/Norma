# Verify a fact against a workspace file · 检查事实所依赖的文件

A file anchor ties a recorded fact to the bytes observed when writing it.
This example uses a separate workspace and store. The first query includes
port 8080. After the file changes, a checked query drops the stale fact.
It does not infer or write the new port.

文件锚点把一条事实与写入时的文件内容关联。第一次查询能看到端口 8080。
文件变化后，带检查的查询会排除旧值。新端口仍需单独核实和写入。

Build the [CLI](../README.md#try-the-cli) first. Run the following in a
fresh Bash session from the repository root with `jq` available.

```bash
(
set -euo pipefail
demo=$(mktemp -d)
trap 'rm -rf -- "$demo"' EXIT
mkdir -m 700 "$demo/workspace" "$demo/store"
printf 'port=8080\n' > "$demo/workspace/service.conf"
norma_demo() { ./target/release/norma --data-dir "$demo/store" "$@"; }
norma_demo assert --space default --kind state --subject svc:api \
  --slot port --value 8080 --witness file_hash --anchor-file service.conf \
  --workspace-dir "$demo/workspace" --json | jq -er '.atom.anchors[0].file_digest.blake3_hex'
checked_context() {
  norma_demo compile --space default --query 'svc:api port' --format json \
    --check-file-anchors --workspace-dir "$demo/workspace" | jq -er .full_text
}
before=$(checked_context)
printf '%s\n' "$before"
[[ $before == *'svc:api.port = "8080"'* ]]
printf 'port=9090\n' > "$demo/workspace/service.conf"
after=$(checked_context)
printf '%s\n' "$after"
[[ $after != *'svc:api.port'* ]]
)
```

Use the same `--workspace-dir` on both calls and supply a relative path without
`..` or symlinks. An explicit `--anchor-digest` accepts 64 hexadecimal BLAKE3
digits in either case, optionally prefixed with `b3:`. Omit that option to hash
the file locally. A matching digest confirms that the bytes match. Verify the
claim separately. A checked query excludes anchors it cannot verify. Regular
files are limited to 4 MiB, with at most 256 distinct paths per probe batch.

读写两次调用应使用相同的 `--workspace-dir`。建议使用不含 `..` 和符号链接的
相对路径。要显式提供摘要，使用 `--anchor-digest` 和 64 位十六进制 BLAKE3
字符串，字母大小写均可，支持 `b3:` 前缀。省略该选项时，程序读取文件并计算摘要。
摘要只能证明文件内容一致，事实是否正确仍需核实。无法验证的文件锚点会被排除。
单个普通文件上限为 4 MiB，每批最多检查 256 个不同路径。
