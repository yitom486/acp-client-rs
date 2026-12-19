# 原生 CLI 实测记录

2026-12-20 在 Linux 上直接运行本机 CLI。生产接入见 [TurnForge 接入与能力矩阵](turnforge.md)。下表只描述列出版本与本次配置。

## 覆盖范围

6 个 CLI 都完成了初始化并通过 `SessionGroup` 先后创建两个会话。Codex、OpenCode、Copilot、Antigravity 返回了两次关闭确认。Claude 和 Pi 验证了 `release`，只释放本地绑定。

其中 5 个 CLI 在临时 HOME 和工作区内使用本地 HTTP 测试端点。Rust 经各自原生协议启动并驱动 CLI，端点只生成固定的模型响应并检查收到的内容。验证覆盖进程、协议、会话持久化、事件和控制。没有测试云端推理质量、真实计费、生产账号模型权限。文件和 MCP 测试使用临时工作区和数据库。

| CLI | 跨进程严格恢复 | A 执行期间新建 B、取消 B 后继续 A | 文字后接 PNG | 同轮追加 |
| --- | --- | --- | --- | --- |
| Codex 0.178.0 | ✅ Resume，按原生轮次 ID 核对历史 | ✅ B 确认取消，Ready | ✅ 默认模型 | ✅ |
| Claude Code 2.1.346 | ✅ Resume | ✅ B 确认取消，Invalid | ✅ | ❌ 拒绝 |
| Pi 1.8.0 | ✅ Resume | ✅ B 确认取消，Invalid | ✅ 测试模型声明图片 | ✅ |
| OpenCode 2.5.1 | ✅ Resume | ✅ B 确认取消，Ready | ✅ 测试模型声明图片 | ❌ 拒绝 |
| GitHub Copilot 1.0.114 | ✅ Load | ✅ B 确认取消，Ready | ✅ 本地提供方启用视觉 | ❌ 拒绝 |
| Antigravity CLI 1.6.1 | 🟡 原 ID 恢复空会话 | 未发起推理 | 仅握手声明 | 未实测 |

- `restore` 核验两轮流式正文、结束原因、原 ID 恢复与第三轮。端点核验第三次请求确实携带了前两轮的用户消息与回答。OpenCode 另用专门的小模型生成标题，单独处理标题请求。
- `overlap` 等端点先后收到 A、B，再通过 B 的 `TurnHandle::cancel` 取消。两个会话的内容互不混入。A 后续轮次开始后旧句柄取消返回 false。`Ready` 表示本地绑定可用，`Invalid` 需要释放后重新连接。取消确认不能证明外部操作已回滚。
- `media` 核对模型请求中的正文和图片顺序。Codex 与 Pi 的 `steer` 在同一个 Rust 轮次内触发第二次模型调用，另外三者返回 `MethodNotFound`。补充探测中 Codex 本地提供方指定 gpt-5.4 时无法确认图片能力，返回 `UnconfirmedBlock("image")`，端点没有收到请求。
- `abandon` 在首次轮询前丢弃 `TurnFuture` 得到 `NotSent`。端点确认收到消息后再丢弃得到 `Unknown`。5 个 CLI 都只收到一次已提交消息。此用例模拟调用方中断等待，未强杀 CLI 或切断远端网络。
- `disconnect` 在首轮成功、第二轮到达模型端后，通过 Linux pidfd 终止该测试驱动在临时工作区启动的唯一 CLI 子进程。5 个 CLI 均返回 `Disconnected` 与 `Outcome::Unknown`，随后按原 ID 严格恢复。Copilot 走 Load，其余走 Resume。端点只收到两次请求，未见重发。恢复成功无法证明被中断的轮次是否已产生副作用。
- `files` 在临时工作区让 Claude 实际运行 Write、Read、Edit。拒绝写入后文件不存在。允许写入后内容正确，预览不改动文件，执行恢复移除新建文件。另对已有文件做读、改、预览、恢复，最终内容与初始值相同。
- `claude_queue` 直接探测 Claude stream-json，验证多条排队、按 UUID 撤回及合并结果。[行为和宿主建议](runtimes.md#排队和轮中追加)。
- Antigravity 使用原账户的 `agy acp`、`agy login --status` 与 `agy usage --json`。登录和额度查询均成功，打开会话后看到 8 个模型和 47 个命令。ACP 握手未声明标准 AuthStatus / QuotaStatus。未改变凭据或登录目录，也未向云端提交消息。Cursor 和 DeepSeek 在本机未找到可执行文件。

## 用量与取消

端点每次固定返回 5 个输入和 2 个输出 token。Codex 的 `usage.session` 依次为 7、14、21，恢复后首轮的 `usage.turn` 为 None。Claude 与 Pi 每轮均为 7。OpenCode 的 `usage.unscoped` 依次为 7、7、7，Copilot 为 7、14、7。TurnForge 不应直接累加 ACP 的这些快照。

Claude 的中断回包包含成功的控制响应和同会话的失败终态。2.1.346 实测流式中断的 `terminal_reason` 为 `aborted_streaming`。客户端也识别 SDK 列出的 `aborted_tools`，后者仅用协议测试覆盖。缺少确认、普通 API 错误和自然完成竞态均不判为确认取消。

## TurnForge MCP 联测

[测试程序](../scripts/cli-mcp.rs)直接复用相邻 TurnForge 0.1.4 工作树中的 `MemoryServer` 和 `turnforge-memory` 源码。数据库与内容都是临时创建的。MCP 消息由 [rmcp 3.16.0](https://github.com/modelcontextprotocol/rust-sdk) 和实际 CLI 处理，Python 只作为测试入口和模型端点。

1. 官方 Rust 客户端与服务端通过内存通道验证 `2026-07-28` 的 `server/discover`，不允许旧版握手回退。列举并调用 `memory_search`，撤销工具权限后验证清单为空且直接调用失败。
2. 恢复测试工具权限，将服务传给真实 CLI。核验工具事件归属，并确认模型端收到授权笔记且不含来源问答。在原会话撤销来源读取权限后再次调用同一工具，核验本次工具结果中的笔记列表为空。撤权无法抹去已经交付的历史。各 CLI 的协议版本未强制指定。
3. 并行注册 `on_native_event` 和 `on_update`。核对原始工具 ID、会话归属、启动及更新顺序、两次 `Finished`。五个 CLI 都在原生工具帧中交付了测试查询参数，首次可见笔记标记，撤权后的新工具帧不含该标记。断言只针对这组测试工具和版本。

| CLI | 验证通过的配置 | 宿主审批 |
| --- | --- | --- |
| Codex 0.178.0 | stdio，测试模型选择 gpt-5.4，工具按命名空间发布。先通过线程原生检查 | 两次 `Config::with_mcp_approval` 都收到正确的线程和参数 |
| Claude Code 2.1.346 | stdio、Streamable HTTP，动态注册后按工具名检查。测试环境关闭延迟工具搜索 | 两次 `with_claude_reviewer` 都核验了会话、工具全名和输入 |
| Pi 1.8.0 | stdio、Streamable HTTP，独立配置目录启用内置 MCP，服务指定协议版本 2026-07-28 | 无宿主逐次审批，服务端实时核验数据权限 |
| OpenCode 2.5.1 | stdio，临时配置 `permission.execute = "deny"`，使 MCP 工具直接出现在模型目录。见[官方说明](https://opencode.ai/docs/mcp-servers/) | 本次未收到逐次审批，服务端实时校验数据权限 |
| Copilot 1.0.114 | 客户端指定 stdio 时 CLI 日志显示拒绝，但会话仍能创建。改用官方 `StreamableHttpService` 在回环端口挂载同一服务后通过 | `Permissions::with_reviewer` 模拟两次单次批准。请求只含展示标题，不能据此自动信任服务。测试预设的调用 ID 和参数仅供合成用例使用 |

运行下面的命令时，脚本临时生成 Cargo 测试项目，不改动应用依赖。默认离线，首次缺少依赖时追加 `--fetch`。使用可信的 TurnForge 源码和绝对 CLI 路径。回环 HTTP 服务只用于临时数据测试。

```sh
python3 scripts/check-cli.py codex-native /absolute/path/to/codex --case mcp --turnforge ../turnforge
python3 scripts/check-cli.py claude-native /absolute/path/to/claude --case mcp --turnforge ../turnforge
python3 scripts/check-cli.py pi-native /absolute/path/to/pi --case mcp --turnforge ../turnforge
python3 scripts/check-cli.py claude-native /absolute/path/to/claude --case mcp --turnforge ../turnforge --mcp-http
python3 scripts/check-cli.py pi-native /absolute/path/to/pi --case mcp --turnforge ../turnforge --mcp-http
python3 scripts/check-cli.py opencode /absolute/path/to/opencode --case mcp --turnforge ../turnforge
python3 scripts/check-cli.py copilot /absolute/path/to/copilot --case mcp --turnforge ../turnforge
```

## 复测

使用已安装、可信的可执行文件和已缓存的 Cargo 依赖。Python 只用标准库。运行脚本会创建临时目录和回环监听端口。临时 HOME 不提供操作系统级网络隔离，CLI 仍可能执行自己的联网检查。不要将生产配置或凭据写入测试环境。

```sh
python3 scripts/check-cli.py codex-native /absolute/path/to/codex
python3 scripts/check-cli.py claude-native /absolute/path/to/claude
python3 scripts/check-cli.py pi-native /absolute/path/to/pi
python3 scripts/check-cli.py opencode /absolute/path/to/opencode
python3 scripts/check-cli.py copilot /absolute/path/to/copilot
CODEX_TEST_CLI=/absolute/path/to/codex cargo test --locked --offline --all-features --test codex_discovery -- --ignored
```

可追加 `--case restore`、`--case overlap`、`--case media` 或 `--case abandon`。Claude 还可指定 `--case claude_queue` 或 `--case files`。强制断连只在显式指定 `--case disconnect` 时运行，需要 Linux 的 `/proc`、`pidfd_open` 和 `pidfd_send_signal`。以[脚本](../scripts/check-cli.py)退出码为准，它会在 [Rust 测试](../tests/cli_live.rs)结束后核对模型端请求。Codex 单独的发现测试覆盖实验队列空页、Skills、模型刷新及未持久化线程的历史查询拒绝。

Antigravity 按[登录与额度说明](runtimes.md#antigravity-的登录与额度)操作。用 `capabilities` 示例加 `--open` 检查目录，用 `sessions` 示例检查双会话。用 `runtime` 示例从空标准输入创建会话，再设置 `ACP_RESTORE_ID` 为刚返回的 ID 并在相同工作区用空标准输入重新启动。不要把账号、会话 ID、配额明细或对话内容写入共享日志。
