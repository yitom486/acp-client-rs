# 宿主、客户端与工具的绑定规范

换智能体时先看它提供的协议。换客户端时检查应用依赖的 Rust 接口。换工具时检查工具由谁执行、谁授权。这三项可以分别选择。

## 哪些接口可以替换

| 接入位置 | 当前约定 | 更换实现时要做什么 |
| --- | --- | --- |
| 宿主与标准 ACP 智能体 | [ACP v1](https://agentclientprotocol.com/protocol/v1/schema) 的请求、响应、通知和能力协商 | 可用另一套兼容客户端。重新握手，按实际声明选择操作，单独核对不稳定方法和厂商扩展 |
| 宿主与 Codex、Claude Code、Pi | 直连 App Server、stream-json、JSONL RPC。由本库在进程内映射为 ACP 类型 | 换库时确认它支持相应的原生协议和所需语义。仅支持 ACP 的客户端无法直接与这三个原生入口通信 |
| 应用与本库 | [Cargo.toml](../Cargo.toml) 直接依赖官方 Rust SDK `agent-client-protocol = "=5.9.0"`。统一入口使用它的 v1 类型 | 调用 `Launch`、`SessionGroup`、`prompt_many`、`release` 或匹配本库 `Error` 的代码需要适配。这些 Rust 接口不属于 ACP 协议 |
| 智能体与独立工具服务 | [MCP 工具规范](https://modelcontextprotocol.io/specification/2025-11-25/server/tools) 定义工具发现和调用 | 其他兼容的 MCP 客户端也可连接同一服务。核对传输、认证、工具参数和授权范围 |

本库独立于 TS 版 `@yitom/acp-client`。两者没有运行时依赖关系，也不共享二进制接口。目前本库仅提供 Rust API，没有 Node 或 Python 绑定。

## 宿主怎样选客户端

- **想保留替换整套客户端的能力**，把客户端类型、错误和回调留在宿主的接入模块。已有调度或工作流接口时，直接实现这些接口。只用标准 ACP 的宿主也可直接使用官方 SDK，自行负责进程、审批、超时和清理。
- **只想复用本库的打开策略**，为已连接的后端实现 [`SessionBackend`](../src/ports.rs)。`capabilities()` 返回当前连接的恢复能力。`execute(cwd, request)` 每次执行一次 `New`、`Resume` 或 `Load`，返回实际会话 ID。[策略层](../src/application.rs)负责选择方法和核对 ID。这个接口只覆盖打开会话，无法把任意后端注册进 [`SessionGroup`](../src/adapters/runtime/group.rs) 或自动获得流式对话和取消。
- **只想更换内置 CLI**，用 `lookup` 和经过核准的绝对路径构造 `Launch`，按[运行时支持矩阵](runtimes.md)检查所需能力。各入口在同一 crate 内直接启动 CLI，无需额外的协议转换进程。

### 下游实例

以下是本地工作树核对结果，具体应用以各自的依赖清单和锁文件为准。

| 项目 | 实际依赖与替换位置 |
| --- | --- |
| [AgentPools](https://github.com/yitom486/agentpools/blob/932d235/src/backend.rs) | 核心通过 `AgentBackend` 和 `AgentSession` 管理工作进程和租约，可由宿主接入其他客户端 |
| [TurnForge](https://github.com/yitom486/turnforge/blob/1051d50/src/ports/runtime.rs) | 核心通过 `Runtime` 和 `Session` 调用执行端。可选的 `acp-runtime` 使用 `agentpools-acp-engine`。两者都不要求直接依赖本库 |
| [ForgeDesk](https://github.com/yitom486/forge-desk) | 本地清单固定本库 Git 提交 `29ad5a2`，启用 `codex` 和 `stdio`。接入代码直接使用本库的连接、错误和工具事件。要启用本次统一入口，需更新依赖、启用 `runtimes` 并迁移调用点 |

[下游联测](../scripts/downstream.rs)展示宿主如何组合三个库。联测通过只说明该组合在测试场景下可用，不能据此判断应用已经升级。

## 会话与授权怎样绑定

以下约定供宿主接入或更换客户端时使用。业务身份和授权由宿主维护，ACP 不规定应用数据库的结构。

1. **确定归属**。由宿主从可信上下文取得工作区、用户、频道和会话名。另行记录运行时、原生协议、绝对工作目录和区分账户与会话存储的非敏感配置标识。不要让模型指定用户身份，也不要把密钥或完整环境写入标识。
2. **绑定真实会话**。新建成功后保存上述范围与实际返回的会话 ID。恢复前核对范围。单会话入口用 `OpenMode::RestoreOnly`，组入口明确选 `resume_session` 或 `load_session`。恢复失败或 ID 不符时停止发送。换客户端后，只有确认仍指向同一原生会话存储且能严格恢复时才沿用旧 ID。
3. **区分轮次和工具调用**。按会话和当前轮次路由更新、取消与审批。工具调用 ID 只用来关联事件。授权还要核对当前服务配置、实际发现的工具、精确工具名、参数和用户权限。服务端仍应校验调用凭据。服务被替换或凭据变化时重新确认授权。
4. **确认结束**。取消信号送达后继续等待最终结果。超时、断线或取消未确认时保留结果未知的状态，避免自动重发。释放本地资源与远端关闭、归档、删除分别处理。

例如，[审批联测](../scripts/approvals.rs)给用户的阅读专题授予 `math` 服务的 `add` 工具权限。切换到同名主聊、另一位用户或写作专题时，`Key` 随之改变，原来的授权不会自动生效。

## MCP 管理边界

- **ForgeDesk** 展示服务状态与审批界面，按会话和请求关联一次性回答。
- **TurnForge** 作为宿主选择可信服务，绑定工作区、用户和会话，持有凭据、授权、撤销及审计策略。自有服务或直接连接 MCP 时使用[官方 Rust SDK rmcp](https://github.com/modelcontextprotocol/rust-sdk)。当前内置记忆服务使用 `rmcp = "=3.16.0"`，按需开启 TurnForge 的 `mcp` 或 `mcp-stdio`。外部服务还要自行校验权限。这里是职责划分，现有 TurnForge 记忆服务并未覆盖任意第三方服务的全生命周期管理。
- **acp-client** 负责会话配置、原生发现检查、转发工具活动与审批。生产依赖保持 `features = ["runtimes"]`，不引入第二个 MCP 客户端进程。CLI 直连时由它自己执行 MCP 协商与工具调用。AgentPools 可受宿主委托管理进程和租约。

MCP [协议版本](https://modelcontextprotocol.io/docs/2026-07-28/learn/versioning)按日期标记，SDK 包版本独立演进。联测用官方 SDK 的 `ClientLifecycleMode::Discover` 指定 `2026-07-28`，再用各 CLI 自身的协议实现分别测试。[联测记录](cli-validation.md#turnforge-mcp-联测)列出传输与限制。

用 `NewSessionRequest::new(cwd).mcp_servers(servers)` 给标准 ACP、Codex 和 Claude 会话组传入服务。单会话使用 `Launch::open_codex` 的 `Config`、`Launch::open_acp` 的 `SessionOptions` 或 `Launch::open_native` 的 `NativeTools::with_claude_mcp_servers`。Pi 使用独立的配置目录。空闲时可登记必需的工具，下例适用于 Codex 和已配置服务的 Claude 会话。

```rust
group.require_mcp_tool(&id, "turnforge-memory", "memory_search").await?;
group.ensure_mcp(&id).await?;
```

`Session` 省略第一个会话 ID 参数。登记后每轮发送前都会核验。未登记任何要求时，`ensure_mcp` 成功不代表发现了工具。Codex 与 Claude 通过原生状态查询检查，调用 `monitor_mcp` 返回 `MethodNotFound`。Pi 无此项发现能力。

标准 ACP 使用 `group.monitor_mcp(&id, server).await?` 获取监视器。只在能够观察 **该会话真实使用的 MCP 传输** 时登记。若 CLI 内部持有连接，宿主独立建立的 rmcp 探测连接只能验证服务可达，不能把它的结果登记给 CLI。此时让 CLI 自行发现，按实际调用核对结果。若业务必须在发送前证明工具就绪而证据不足，应停止发送。

## 三种工具入口

| 入口 | 谁执行 | 本库如何接入 |
| --- | --- | --- |
| 外部 MCP 服务 | 独立服务 | 统一入口在打开会话的 SDK 请求中传 `mcp_servers`，避免在回调配置中重复填写。标准 ACP 按协商结果接入，Codex 支持 stdio 和 HTTP。会话打开成功不代表 `tools/list` 发现了工具，也不代表有权执行 `tools/call` |
| ACP 文件与终端服务 | 宿主 | 通过 [`ClientServices`](../src/adapters/stdio/services.rs) 显式提供并声明能力。更换客户端时重新注册和限制访问范围 |
| Claude Code、Pi 内置工具 | 各自的 CLI | [`NativeTools`](../src/adapters/runtime/tools.rs) 默认关闭，按名称开启。Claude 仅能审核 CLI 实际发来的 `can_use_tool`。当前 Pi 接入只支持工具清单。要求每次经宿主审批的操作不能仅靠这份清单放行 |

Claude 的[原生分支](runtimes.md#claude-分支)由宿主另开会话并重新指定工具权限。[文件恢复](runtimes.md#claude-文件检查点)单独授权，不能将会话历史回退请求转换成文件写入操作。

使用标准 ACP 的精确工具检查时，宿主从已认证的连接收集所有分页的 `tools/list` 结果，按连接登记 `discovered_tools`。收到列表变化通知时，先用 `replace_tools(&[])` 使旧清单失效，再用重新发现的完整结果替换。不能把不同连接的清单合并。工具清单在提交新提示前检查，已发出的调用仍需由服务端在执行时核对权限。

标准 ACP 的宿主需区分两类事件。普通断线只释放对应的 `McpConnection`，允许下一轮尝试恢复。凭据失效或整个授权范围被撤销时，宿主还要在服务端撤销令牌，并调用 `monitor.revoke()`。这会永久停止绑定到该会话的整组 MCP 服务，唤醒正在等待发现的调用，阻止后续恢复和提示。若提示已发出，客户端按原有取消流程等待确认，确认后返回 `McpUnavailable`，未确认则报告取消失败。撤权无法回滚已执行的工具。新授权需要重新打开会话并重新登记。

### Claude 和 Pi 的具体边界

[Claude Code CLI](https://code.claude.com/docs/en/cli-reference) 可按 ID 恢复会话。[Pi RPC](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/rpc-commands.md) 提供 `new_session` 和按文件切换的 `switch_session`。切换当前会话与同时路由多个会话的请求、通知和取消属于不同操作。

两个后端都按会话启动独立进程，支持新建、按完整 UUID 恢复、提问和取消。发送后取消会丢弃该进程，继续前需释放并严格恢复。统一入口尚未提供这两个后端的远端列表、历史加载或远端关闭。

**Claude** 保留 `--strict-mcp-config`。通过 stream-json 的 `mcp_set_servers` 传递 stdio 或 Streamable HTTP 服务，参数、请求头和服务环境变量不写入 Claude 启动参数。服务名只接受 ASCII 字母、数字、连字符和下划线，不能含双下划线。打开时检查 `added`、`errors` 和 `mcp_status`。已连接只表示服务可达。通过 `require_mcp_tool` 指定工具后，提示发送前再次检查目录。工具缺失时返回 `McpUnavailable`，本次轮次为 `NotSent`。恢复、分支时由宿主重新提供配置和权限。

```rust
let tools = NativeTools::default()
    .with_claude_mcp_servers(servers)?
    .with_claude_reviewer(review);
let mut chat = launch.open_native(cwd, OpenMode::New, tools).await?;
chat.require_mcp_tool("turnforge-memory", "memory_search").await?;
chat.ensure_mcp().await?;
```

`review` 要核对当前身份、会话、完整工具名和输入。Claude 的示例工具名是 `mcp__turnforge-memory__memory_search`。回调只接收 CLI 发来的请求，实际执行前仍由服务端鉴权。会话组用 `with_native_tools` 注册回调，服务描述只放在组的 SDK 请求里。

**Pi** 1.8.0 通过 `mcp.json` 加载服务，没有在 RPC 请求中配置单会话服务的入口。默认禁用 MCP。启用时由宿主提供受信任的 Pi 配置目录和完整工具名。配置目录应包含对应的模型、账户、会话以及服务配置。客户端只为该子进程指定 `PI_CODING_AGENT_DIR`，不写入或复制凭据。注意 Pi 还可能加载可信项目的 `.pi/mcp.json`。配置目录和工作区都必须属于当前授权范围。

```rust
let tools = NativeTools::default()
    .with_pi_mcp(profile, &["mcp__turnforge_memory__memory_search"])?;
let chat = launch.open_native(cwd, OpenMode::New, tools).await?;
```

Pi 的工具名使用下划线规范化。联测配置使用 `exposure: "direct"`、`autoEnableCodemode: false` 和 `protocol: "2026-07-28"`。工具选择只限制模型看到的目录，无法代替服务端授权。Pi 不支持宿主逐次审批、`require_mcp_tool` 或 `ensure_mcp`。传入非空 ACP 服务列表仍返回 `UnsupportedMcp`。能力快照的 `Mcp` 表示可配置接入，启用后缺少就绪证据时保持 Unknown。

## 替换客户端时的验收

- 验证新建、恢复原 ID、错误 ID 拒绝发送，以及两个会话交错输出时只取消其中一个。参见[统一入口测试](../tests/runtime_group.rs)。
- 验证工具发现、同名工具隔离、撤权后拒绝和断线后的清理。用应用自己的真实身份与服务配置复测，不能只看模拟测试。
- 对照[协议方法表](protocol-matrix.md)记录缺失能力。遇到无法映射的输入或审批要求时明确报告，避免静默丢弃字段或扩大权限。发布与实际应用迁移另见[后续验收](parity.md#下一批验收)。
