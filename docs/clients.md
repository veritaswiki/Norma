# Local MCP clients · 本地 MCP 客户端

## Source 2.0.0 · 四工具源码版

Use the [v2 candidate guide](source-preview.md#test-a-local-linux-candidate) or configure a local executable with the [MCP example](mcp.md). The v2 installer and Codex registration use `norma-preview-v2`. Give it a new directory. The published seven-tool client continues to use `norma-preview` and its original data.

Linux x86-64 上已在临时配置中通过 Codex CLI 0.180.0 app-server 调用 `mem_claim`、`mem_project`、`mem_deref` 和 `mem_inspect`，并在重启后读回更新。安装包测试会清理临时注册，模拟失败升级并比对卸载前后的库内容。MCPB 内的程序还通过了含空格路径下的 CLI 和 stdio 进程测试。此处未验证其他图形客户端或模型自主选用工具。

### Keeping one source of memory per task

Registering the stdio server makes tools available. Norma does not install a startup hook. A client should make a targeted `mem_project` request only when the task needs prior context. Bind the current workspace, repo, branch, directory, user and task before calling it. Pass only `full_text` into a custom prompt and skip the message when empty. The complete MCP response still has protocol overhead. Record the returned IDs separately so that a user can inspect or [withdraw a claim](mcp.md#withdrawing-an-injected-fact). On a clipped receipt, show that the list is incomplete.

Keep durable project rules in `AGENTS.md` or `CLAUDE.md`. Do not mirror them into claims or feed a recalled block back to another learner. A current instruction or checked-in policy takes precedence over suggestions from memory. Pause for a decision if they conflict. A prior exception cannot authorize a later action.

For a controlled Norma-only session, set `use_memories = false` and `generate_memories = false` under `[memories]` in an isolated [Codex profile](https://developers.openai.com/codex/memories/). For [Claude Code](https://code.claude.com/docs/en/memory), a project can opt out via `"autoMemoryEnabled": false`. These are host choices. Norma does not edit either setting or deduplicate another host's private context.

为当前任务选择一种记忆来源。注册 MCP 不会安装自动注入钩子。按需查询时传入当前作用域，正文为空就跳过注入。宿主可把实际发送给模型的 ID 与工具返回清单一起保存，便于追溯。不要将项目规则、其他宿主的自动摘要或上一次检索结果重复写回。

### Checking the Linux client

Run the following after building the Linux candidate. The preview script skips Codex registration when the CLI is absent. The replay uses local stdio and synthetic inputs. It requires no model credentials.

```bash
version=$(./target/release/norma --version | cut -d' ' -f2)
bash scripts/test-preview.sh "target/norma-${version}-linux-x86_64.pyz"
python3 -B scripts/memory_eval/eval_mcp_tool_calling.py --mode replay --json
python3 -B -m unittest -v scripts/test_client_consistency.py
```

For a real update, pass the observed claim ID in `causes` or the observed `head_seq` in `read_cut_seq`. See [two clients and a restart](mcp.md#two-clients-and-a-restart). The following section documents older client versions.

## Published 0.4.x · 七工具已发布版本

Norma provides a local stdio MCP server. [Verify and install the preview](linux-preview.md) first. The one-shot demo deletes its temporary server. For [Codex](https://developers.openai.com/codex/mcp/), use the separate `--codex-add` step in that guide, then `codex mcp get norma-preview`. Remove with `codex mcp remove norma-preview`.

Norma 提供本地 stdio MCP 服务。先按[试用说明](linux-preview.md)校验并执行 `--install`，一次性演示不保留程序。Codex 另行执行 `--codex-add`，用上面的命令检查和移除。

On Linux, Codex CLI 0.172.0-alpha.2 app-server called all seven tools in 0.4.4.
In a temporary profile, the test stored a synthetic log and port, compiled
the context, retrieved both records, promoted the fact, submitted feedback
and checked status. A restarted process read the port back. Run
`bash scripts/test-preview.sh target/norma-0.4.4-linux-x86_64.pyz` with
Codex on PATH to repeat the check. The script skips Codex if it is absent.

Linux 预览版 0.4.4 在临时 Codex 配置中实测了七项工具调用。测试写入模拟日志和端口、
编译上下文、取回记录、提升事实等级、提交反馈并检查状态，重启后也能读回端口。
复跑上面的脚本时，请确保 PATH 中有 Codex，否则脚本会跳过客户端测试。

For the [Linux MCPB](linux-preview.md#native-mcp-bundle--原生-mcp-包), we used
`@anthropic-ai/mcpb` 2.1.2 to unpack the bundle and generate the launch command.
The SDK required a data directory. We passed its command and arguments to
Codex over the standard registration interface. All seven calls and the
restart check passed, including with spaces in the paths. Removing the
registration and unpacked files preserved the synthetic store.

Linux 原生包由 MCPB SDK 解包。指定私有数据目录后，SDK 生成启动命令，
测试再把命令和参数交给 Codex 注册。路径含空格时，七项工具调用和重启读取
也通过了。移除注册与解包文件后，模拟数据库保持原样。

An additional upgrade test wrote a synthetic port with 0.4.3, backed up the
closed store and installed 0.4.4. The registered client read the port after
restart with unchanged configuration. After rollback, 0.4.3 read its offline
backup. Uninstall left the synthetic store intact. This checks one upgrade
scenario. Keep a backup even when the preview versions are close.

升级测试先用 0.4.3 写入模拟端口，关闭客户端并离线备份。安装 0.4.4 后保留原注册，
重启即可读回。回退后用 0.4.3 读取原备份成功，卸载后数据目录内容不变。
该结果仅覆盖这组模拟数据。下方跨客户端结果保留各自测试时的版本号。

## Choose one client · 每次只选一个客户端

Use a disposable profile. Check for an existing `norma-preview` first: Pi and agy can overwrite it. Stop if present. Run this Bash block once per client, keep the printed paths, and use synthetic data. Never start two writers on one store. A client can read and modify its entire store.

使用临时配置。先检查是否已有同名项，若有就停止，Pi 和 agy 可能覆盖它。每个客户端单独执行下面的 Bash 命令，保存输出的路径。只用合成数据。客户端能读写整个库，不要让两个进程同时写同一库。

```bash
N="$HOME/.local/opt/norma-preview/norma"
unset D
test -x "$N" && mkdir -p "$HOME/.local/share" &&
  D=$(mktemp -d "$HOME/.local/share/norma-preview.XXXXXXXX") &&
  printf '%s\n' "$N" "$D"
```

Continue only if two paths printed. Run **one** add command in the same shell. These commands edit client settings. The last line in each group is for removal **after** testing.

仅在成功输出两个路径后继续。在同一终端选一组执行，注册会修改客户端配置。每组最后一行是测试结束后的移除命令。

### [Pi 1.10.0](https://docs.pi.dev/latest/mcp)

Native MCP, user scope. `direct` exposes tools by name; the default `codemode` also connects. An extension owning `/mcp` can replace the built-in integration. Check `/mcp` in the session and `/reload` after changes.

原生支持，默认写入用户配置。`direct` 直接展示工具，默认 `codemode` 也能连接。若扩展接管 `/mcp`，会替代内置实现。会话内检查 `/mcp`，修改后执行 `/reload`。

```bash
pi mcp add --exposure direct norma-preview -- "${N:?}" --data-dir "${D:?}" mcp
pi mcp list
# After testing / 测完再移除
# pi mcp remove norma-preview
```

### [Claude Code 2.1.353](https://code.claude.com/docs/en/mcp)

Native stdio, private to the current project by default. Run removal from the same directory. `Connected` verifies health only. No Claude model was used.

原生 stdio，默认仅当前项目的个人配置可见。在同一目录移除。`Connected` 仅表示健康检查通过，未调用 Claude 模型。

```bash
claude mcp add norma-preview -- "${N:?}" --data-dir "${D:?}" mcp
claude mcp list
# After testing / 测完再移除
# claude mcp remove norma-preview
```

### [Google Antigravity CLI 1.6.1](https://antigravity.google/docs/cli/mcp)

Native stdio. These commands edit the user's `~/.gemini/config/mcp_config.json`. For workspace scope use `.agents/mcp_config.json` instead. `enabled` does not mean connected. Sign in normally and inspect `/mcp` before calling tools.

原生 stdio。下列命令修改用户配置。若只想配置工作区，改用 `.agents/mcp_config.json`。`enabled` 只表示启用。正常登录后在 `/mcp` 中检查连接。

```bash
agy mcp add norma-preview -- "${N:?}" --data-dir "${D:?}" mcp
agy mcp list
# After testing / 测完再移除
# agy mcp remove norma-preview
```

## JSON clients · JSON 配置

Replace both paths with the printed absolute paths. Merge only the named entry. Never replace a settings file. After testing remove just that entry and restart the client.

用上面输出的绝对路径替换两个占位符。只合并具名条目，不覆盖整个文件。测完仅移除该条并重启客户端。

```json
{
  "mcpServers": {
    "norma-preview": {
      "command": "/absolute/path/to/norma",
      "args": ["--data-dir", "/absolute/path/to/private-store", "mcp"]
    }
  }
}
```

| Client · 客户端 | Where · 位置 | Verified on Linux · 实测范围 |
| --- | --- | --- |
| [VS Code](https://code.visualstudio.com/docs/copilot/customization/mcp-servers) 1.151.1 | `.vscode/mcp.json`: change `mcpServers` to `servers`, add `"type":"stdio"` next to `command` | Start server and approve calls. 7/7 via `vscode.lm.invokeTool`, restart passed · 启动并确认调用，七项和重启通过 |
| [Cursor](https://cursor.com/docs/context/mcp) 3.35.11 | `.cursor/mcp.json` or `~/.cursor/mcp.json` | User config detected; sign-in required here · 识别用户配置，未登录阻塞 |
| [Amp](https://ampcode.com/manual) 0.0.1797997037-g3d9c0b | `.amp/settings.json` (`amp.mcpServers`), or `amp mcp add norma-preview -- "${N:?}" --data-dir "${D:?}" mcp` (`amp mcp remove norma-preview` after testing) | `amp mcp add`/`list`/`doctor`/`remove` verified: stdio handshake connects and discovers 7 tools; CLI has no standalone tool-call subcommand (interactive session calls unverified here) · `amp mcp add`/`list`/`doctor`/`remove` 实测通过，stdio 握手连接并发现七项工具；CLI 无独立工具调用子命令，会话内调用未在此环境实测 |
| [T3 Code](https://github.com/pingdotgg/t3code/blob/main/docs/user/tools.md) 0.1.17 | Settings → Tools or `~/.t3/userdata/settings.json` | Provider forwards the server on a new session; `t3 mcp` serves T3 itself · 由提供方接入，未验会话调用 |

## Verify before use · 如何验收

With 0.4.2, Codex 0.179.0 app-server, Pi 1.10.0 (built-in MCP) and VS Code 1.151.1 each ran all seven tools. No third-party Pi bridge was required. In a separate test, Codex wrote 8080, Pi replaced it with 9090 using the returned ID, and VS Code independently reported 7070. Each client exited before the next opened the same temporary directory. All three saw the conflict after restart. This checks sequential handoff, not concurrent editing, network sync or autonomous model selection. Claude Code reconnected twice; agy only retained its configuration.

0.4.2 上，Codex 0.179.0 app-server、Pi 1.10.0 内置 MCP 和 VS Code 1.151.1 各跑通七项工具，Pi 无需第三方桥接。另一次测试用同一临时目录，前一个客户端退出后才启动下一个：Codex 写入 8080，Pi 按返回的 ID 替换为 9090，VS Code 独立写入 7070。三者重启后都读到冲突。这验证了顺序交接，不代表并发编辑、网络同步或模型自主选工具。Claude Code 两次健康检查通过，agy 只验证了配置保留。

### Published 0.4.4 · 七工具验收

1. Call `mem_status` with `{"space_id":"default"}`. A tool list is insufficient. 调用工具，不能只看列表。
2. Follow the [0.4.4 port example](https://github.com/veritaswiki/Norma/blob/v0.4.4/docs/mcp.md). Use the first returned ID as `supersedes_id` for 9090. Check that 8080 disappears. 按示例用首次返回的 ID 显式替换，确认旧值消失。
3. Write 7070 independently without `supersedes_id`, `frame_id` or `read_cut_seq`. Restart on the same store. `mem_compile` should show `!CONFLICT` and `ARBITRATION_REQUIRED`. 独立写入 7070，重启后在同一库和空间确认冲突。不要把冲突当作端口探测结果。

### Norma v2 (`2.0.0` source build) 4-tool verification · Norma v2 四工具验收

When running a Norma v2 (`2.0.0`, Blood `0.0.26`) binary over stdio MCP (`mem_claim`, `mem_project`, `mem_deref`, `mem_inspect`):

1. Call `mem_inspect` with `{"space":"default","include_doctor":true}`. Confirm `"healthy": true`. A tool list alone is insufficient. 先调用 `mem_inspect` 验证健康状态，不能只看工具列表。
2. Follow the [port example](mcp.md). Pass the first returned `claim.id` in `causes` when writing `9090`. Check that `8080` disappears from `mem_project`. 按示例将首次返回的 `claim.id` 放入 `causes` 替换旧记录，确认旧值从上下文消失。
3. Write `7070` independently without `causes` or `read_cut_seq`. Restart on the same store. `mem_project` must emit value-free `!CONFLICT ... => ARBITRATION_REQUIRED`. Pass a positive `byte_limit` (`1..=16384`) or omit it on `mem_deref`. Stop clients and remove registrations before [uninstalling](linux-preview.md); data stays on disk. 独立写入 `7070`，重启后在同一库确认 `mem_project` 输出无冲突值的 `!CONFLICT ... => ARBITRATION_REQUIRED`。卸载前先停客户端并移除注册，数据目录保留。

For the seven-tool protocol use the [0.4.4 source](https://github.com/veritaswiki/Norma/tree/v0.4.4). The replay command at the top of this page exercises v2.

七工具协议和回放请使用 0.4.4 标签的源码。本页顶部的回放脚本使用 v2 四工具协议。
