# ACP Client for Rust

一个独立的 Rust 客户端库，负责应用如何连接 Agent 和控制会话。当前可在 [ACP 官方 Rust SDK](https://github.com/agentclientprotocol/rust-sdk) 的 v1 连接上握手、新建和恢复会话。TS 版 [@yitom/acp-client 0.4.11](https://github.com/yitom486/acp-client/tree/v0.4.11) 继续供现有应用使用。

本仓库的 crate 为 `acp-client`，采用 [MIT 许可证](LICENSE-MIT)。启用 `stdio` 后可启动本地 ACP Agent，在同一个会话中进行多轮流式文本对话。可单独启用 `codex` 连接原生 Codex App Server。当前没有 Node 或 Python 绑定。架构与后续工作见[设计说明](docs/architecture.md)和[迁移清单](docs/migration.md)。

原生桌面应用 [ForgeDesk](https://github.com/yitom486/forge-desk) 已独立维护。它使用 [TurnForge](https://github.com/yitom486/turnforge) 管理会话和执行记录，通过本库连接 Codex App Server 和标准 ACP 智能体。桌面构建和下载见 [ForgeDesk Actions](https://github.com/yitom486/forge-desk/actions/workflows/forge-desk.yml)。

TurnForge 集成请先看[能力矩阵与执行契约](docs/turnforge.md)和[双会话示例](examples/turnforge.rs)。统一入口 `start_turn` 支持动态并发、按轮取消、查询发送证据及按区间读取用量。

## 接入与替换

本地使用相邻检出的源码时，在宿主的 `Cargo.toml` 中加入以下依赖。默认不启用任何 CLI 适配器。

```toml
[dependencies]
acp-client = { path = "../acp-client", default-features = false, features = ["runtimes"] }
```

维护者可按[Cargo 构建与发布](docs/release.md)验证本地包、运行跨平台演练并发布指定版本。

[宿主、客户端与工具的绑定规范](docs/bindings.md)说明哪些接口属于 ACP 或 MCP，哪些直接依赖本库，以及换客户端时如何核对会话归属和工具授权。AgentPools 和 TurnForge 的核心可以使用其他客户端。ForgeDesk 的接入代码依赖本库，需单独升级。当前统一入口已覆盖八个 CLI 的基础会话操作，实际业务迁移和发布验收见[能力对照](docs/parity.md#下一批验收)。

## 按智能体启动

`acp-client` 在一个 crate 内管理 8 个 CLI 直连入口。启用 `runtimes` 后，五个入口使用 CLI 自带的 ACP，Codex、Claude Code 和 Pi 分别使用 App Server、stream-json 和 JSONL RPC。统一入口可新建或恢复会话、发送内容块、订阅更新、选择模型并查询会话操作。`Session::prompt_acp` 和 `Session::on_update` 使用官方 SDK 的 v1 类型。各版本实测范围和限制见[运行时支持矩阵](docs/runtimes.md)。

```sh
# 仅列出候选路径，不启动智能体
cargo run --locked --features runtimes --example runtime
# 指定已安装且可信的程序，发送提问可能产生费用
printf '请介绍当前项目\n' | cargo run --locked --features runtimes --example runtime -- opencode /absolute/path/to/opencode
```

宿主指定已安装的 CLI 绝对路径，客户端直接启动该程序。`agy` 调用官方 `agy acp`，`claude` 直连 Claude Code。单独使用 ACP 或 Codex 可以继续只启用 `stdio` 或 `codex`。

### 官方 SDK 的范围

这里锁定 [agent-client-protocol 5.9.0](https://docs.rs/agent-client-protocol/5.9.0/agent_client_protocol/)，使用 ACP v1。SDK 负责消息类型、编解码、连接和请求路由。客户端实现[能力协商](https://agentclientprotocol.com/protocol/v1/initialization)、审批决策、错误处理及[厂商扩展](https://agentclientprotocol.com/protocol/v1/extensibility)。启用 Rust 功能开关只会提供相应类型和协议方法，仍需核对服务端声明、会话配置和当前游标。

[统一调用示例](examples/runtime.rs)直接使用 `PromptRequest`、`SessionNotification` 和 `PromptResponse`。三个原生协议都在进程内映射。已有的 `prompt`、`prompt_until` 和专用接口可继续使用。详见[映射与限制](docs/runtimes.md)、[逐方法核对表](docs/protocol-matrix.md)和[TS 功能对照](docs/parity.md)。

## 运行

使用 Rust 2024 工具链。首次运行由 Cargo 下载锁定依赖。示例在进程内连接两个官方 SDK 端点，不需要 Bun、模型密钥、外部 Agent 或本机凭据。

```sh
cargo run --locked --example in_process
```

预期输出为 `New -> Load (demo)`。示例 Agent 只声明了 load 能力。完整调用见 [examples/in_process.rs](examples/in_process.rs)。

## 会话管理

用 `stdio::list_sessions(agent, cwd, false, cursor, limits)` 或 `codex::list_sessions(&config, cwd, false, cursor)` 异步读取当前工作目录的一页会话，无需先新建或恢复会话。把 `false` 改为 `true` 可只查归档。首次传 `None`，后续在同一查询下传 `page.next_cursor.as_deref()`，没有游标就结束。每项仅含 ID 和可选标题。宿主仍需核对用户和会话归属。

- 标准 ACP 可读 `chat.session_capabilities()`。分支与归档使用官方 SDK 5.9.0 的实验功能，未声明的操作返回 `MethodNotFound`。即便声明支持，Agent 也可能拒绝某个请求。
- 标准 ACP 用 `chat.fork().await?`，Codex 用 `chat.fork(None).await?` 从末尾分支。Codex 也可用 `chat.fork(Some(turn_id)).await?` 保留指定轮及之前的历史。父会话仍是当前会话。用返回的新 ID 在另一连接上按 `OpenMode::RestoreOnly(&id)` 恢复分支，需要 Agent 支持恢复。
- `chat.close()` 请求释放会话，Codex 取消当前订阅。`chat.archive()` 请求归档。**`chat.delete()` 明确请求删除，可能不可恢复。** 三者均需 await，成功后当前句柄不能再发送消息。正常退出不会自动归档或删除。超时后先核对实际状态，避免重复操作。

### 跨调用复用一个会话

单个作用域内调用 `with_session` 即可连续提问。工作线程需要在多次任务之间保留进程时，使用以下入口。

| 适配器 | 打开 | 在同一连接上继续提问 |
| --- | --- | --- |
| 标准 ACP | `stdio::Connection::open(agent, cwd, mode, options).await?` | `connection.run(async \|chat\| chat.prompt(input, emit).await).await` |
| Codex App Server | `codex::Conversation::open(config, cwd, mode).await?` | `chat.prompt(input, emit).await` |

在同一个 Tokio 运行时上串行使用。标准 ACP 的 `run` 同时驱动 SDK 和宿主操作，空闲时不轮询。释放工作线程前，成功和失败路径都要等待 `disconnect().await` 完成。若要先发送协议层关闭请求，调用 `chat.close().await`。即便该请求失败也需清理传输。

[AgentPools 与 TurnForge 联测](scripts/downstream.rs)展示了会话归属检查。工作区、用户、频道、专题和已绑定远端 ID 都一致时才复用，切换身份或配置时关闭旧连接。断线后只能按已保存 ID 严格恢复。取消未确认时保留未决记录，等待宿主核实执行结果，禁止自动重发。

### 用同一套 ACP 类型管理多个会话

八个入口都可以从 `Launch::new(runtime, program).sessions(cwd)?` 开始。使用官方 SDK 的 `NewSessionRequest`、`SessionId`、`PromptRequest`、`SessionNotification` 和 `CloseSessionRequest`。上层可以通过 `agent_capabilities()` 判断远端是否支持关闭。详见[统一调用与能力边界](docs/runtimes.md)和[双会话示例](examples/sessions.rs)。

标准 ACP 和 Codex 分别复用一个 ACP 连接和一个 App Server。Claude Code 和 Pi 各会话使用独立原生进程。组内固定工作区和登录身份。使用跨会话操作前需要确认对应 CLI 版本允许并发提问。已有的 `stdio::SessionGroup` 和 `codex::ThreadGroup` 入口仍然可用。

### Codex 运行中追加内容与压缩

在 `with_session` 内同时驱动对话和追加请求。每轮新建一对句柄，追加不会自动转为下一轮提问。

```rust
let (handle, receiver) = codex::steering();
let (turn, accepted) = tokio::join!(
    chat.prompt_steerable("比较两个方案", receiver, std::future::pending(), |_| {}),
    handle.steer("只比较内存占用")
);
let turn_id = turn?;
accepted?;
```

需要在轮中追加图片或音频时，先在启动该轮前调用 `chat.input_modalities().await?` 查询模型能力，再用 `handle.steer_blocks(blocks)` 传入有序的 ACP 内容块。能力未知时返回 `UnconfirmedBlock`，不发送部分内容。Pi 可用同一追加接口发送文本和图片，文本必须位于图片前。

`accepted` 只确认服务器接受追加指令。已经发出的指令无法通过丢弃 future 撤回。两轮之间可调用 `chat.compact().await?`，等到请求获确认、同一线程和轮次的压缩项完成、该轮成功结束后返回轮次 ID。超时会使连接失效，服务端可能仍在执行。标准 ACP 适配器未提供追加或压缩接口。

## 运行时发现、认证与用量限制

`adapters::runtime::find_program("codex")` 仅查找 PATH 中绝对目录下的指定程序，不执行命令。宿主确认路径和启动参数后再调用探测接口。探测会启动本地进程，不会创建会话。

- 标准 ACP 使用 `stdio::probe(agent, limits).await?` 校验 v1 握手。读取返回的 `agent_info`、`agent_capabilities` 和 `auth_methods`。版本和认证方法由 Agent 自报，后者无法证明当前已经登录。`stdio::auth_status`、`quota_status`、`list_providers` 和 `session_options` 可按声明读取快照。`Connection::open_authenticated` 允许在同一连接上完成认证再开会话。`authenticate`、`logout` 和 `unarchive` 仅在宿主明确调用时执行。`logout` 可能影响共用该账户的其他进程。连接收到主动推送后，`chat.auth_snapshot()` 和 `chat.quota_snapshot()` 可分别读取该连接的最新状态。
- Codex 使用 `codex::probe(&config, cwd).await?` 取得服务器身份字符串与默认账户状态。打开会话后也能用 `chat.account().await?` 查询默认账户。客户端不请求刷新凭据，也不保留邮箱、用户 ID 或工作区名称。没有账户时结合 `requires_openai_auth` 判断当前提供商是否要求 OpenAI 凭据。探测成功只说明已用的方法可用。
- Codex 的 `chat.rate_limits().await?` 按当前线程的提供商显式查询账户用量窗口，可能访问提供商。优先按 `rate_limits_by_limit_id` 分组展示，避免把兼容视图 `rate_limits` 重复累加。缺失窗口表示未知。不要用会话 Token 用量推算账户余额。

## 命令与事件订阅

标准 ACP 通过会话通知发布完整的斜杠命令列表。首次提问前可用 `chat.wait_for_commands(Duration::from_secs(2)).await` 等待第一份列表。等待超时不会提交问题或关闭会话。用 `chat.available_commands()` 查看最近处理的快照，`None` 表示尚未公布，空切片表示已公布且没有命令。恢复后重新等待。

两种适配器都支持 `let mut events = chat.subscribe();`，每次调用返回一个独立接收器。通过 `events.recv().await` 观察文本字节数、工具 ID 与状态、上下文占用及协议特有的变更通知。完整文本与工具详情使用已有回调。Codex 的账户或配额变更是重新查询的提示，收到稀疏通知时不要清空原有额度。

订阅只在客户端处理协议消息时推进，没有独立后台读取任务。用 `tokio::join!` 或宿主任务并发消费。缓冲区保留最近 64 个事件，落后的接收器会收到 `RecvError::Lagged`。释放接收器即可退订。

## 空闲超时和取消

两种适配器的 `Limits.idle` 默认关闭，`Some(Duration::ZERO)` 也表示关闭。设置正时长后，已提交的提问在收到当前轮进展后重新计时。等待宿主审批或填表时暂停空闲计时，整轮 `turn` 时限继续生效。该设置不控制初始化和压缩操作。

- `IdleTimedOut` 表示因静默超时而取消，已收到停止确认。可以继续提问。
- `TimedOut` 表示触及操作或整轮时限。已发送的提问须按协议完成取消确认。
- `CancelUnconfirmed` 表示无法确认停止。退出当前连接并核对原会话状态，不要盲目重发可能已执行的输入。

## 模型选择、用量与工具状态

**标准 ACP** 在打开会话后调用 `chat.config_options()` 取得当前选项。按类别和实际 ID 找到模型，再调用 `chat.set_config_option(id, value).await?`。支持普通或分组选择器和布尔值。每次成功都会替换整个选项集，切换模型后需要重新读取推理强度列表。未公布的值在本地拒绝。修改请求发出后如果响应与请求不符或超时，连接失效，宿主应重新连接并核对设置。

用 `chat.set_mode(id).await?` 在两轮之间切换模式。优先使用唯一的 `Mode` 类配置项。旧式 Agent 可从 `chat.session_modes()` 读取目录，客户端只对已声明的模式调用 `session/set_mode`。请求失败后不会再试另一种协议。模式切换与宿主授权策略相互独立。

**Codex** 可在开始会话前调用 `codex::list_models(&config, cwd).await?`，只查询默认提供商的分页目录，不创建线程。打开会话后可通过 `chat.models().await?` 读取当前提供商的完整目录，包含隐藏模型。使用返回的 `model` 和该模型的 `efforts` 调用 `chat.select_model(model, effort).await?`。新选项从下一轮起生效。该调用只改变本连接的选择。成功完成下一轮后，调用 `chat.verify_selection().await?` 核对线程记录。验证失败时不能据此重发已经执行的提问。目录和线程查询遵循 [App Server 协议](https://developers.openai.com/codex/app-server/)。

| 读取方法 | 标准 ACP | Codex |
| --- | --- | --- |
| `context_usage()` | 最近一次实时 usage_update 的已用量和容量 | 最近一次模型调用的总 Token 与容量，仅用于估计当前占用 |
| `token_usage()` | 本轮响应中的可选 usage。stdio 单独启用官方 SDK 的 unstable_end_turn_token_usage | 当前轮次最新的 last 和 total 快照。一次工具调用可能引起多次模型请求 |
| `turn_usage()` | 使用 Agent 自报的 token_usage | 用相邻轮次的累计值计算差额。恢复或撤销后首轮、基线缺失或计数回退时返回 None |
| 工具事件 | `chat.on_tool_event` 提供 ID、名称、类别和状态。按 ID 合并稀疏更新 | `Config::with_tool_events` 订阅原生事件 |

工具回调必须快速返回。缺失用量不应记为零，缓存命中和推理用量不应再次加到总数中。用量快照无法说明账户剩余额度。

### 按需启用 MCP 就绪检查

- 标准 ACP 由掌握传输生命周期的宿主调用 `chat.monitor_mcp(server)?`。每条实际连接成功完成 tools/list 后，保存 `monitor.discovered()` 返回的对象，直到该连接断开再释放。已有连接也须按真实发现记录登记。不同会话的监视器不可混用。会话关闭、退出作用域或恢复中断后，旧监视器的 is_ready() 返回 false，迟到的发现信号无法恢复该会话。首次等待不会触发恢复。全部已发现的连接断开后，下一轮严格恢复原会话，重新校验已选配置并等待工具重新发现。宿主无法观察工具连接时，请勿登记虚假的成功信号。
- 标准 ACP 需要精确校验工具时，用 `chat.require_mcp_tool("math", "add")?` 登记要求。将完整的发现结果传给 `monitor.discovered_tools(&names)?`，保存返回的连接句柄。清单变更时用 `connection.replace_tools(&names)?` 整体替换，普通断线时释放对应句柄。服务凭据被撤销时调用 `monitor.revoke()`，该会话会停止等待发现、取消正在进行的提示，并拒绝自动恢复。单个连接必须同时提供该服务的全部必需工具。仅报告 `discovered()` 无法证明具体工具存在。缺项返回 `McpUnavailable`，清单补齐后可继续提问。工具可用性与调用授权分别校验。
- Codex 调用 `chat.require_mcp_tool(server, tool)?` 后，每轮按当前线程检查指定服务和精确工具名。曾经就绪后掉线，客户端至多重建一次原生连接、恢复同 ID 线程并重新检查。认证失败、线程冲突和工具缺失不会被当成就绪。
- 两种检查都需要显式配置相应服务。可在提问前单独调用 `chat.ensure_mcp().await?`。检查受 setup 时限约束，提问内的检查同时受本轮时限和取消信号约束。恢复不授予权限，也不会自动重放已提交的输入。恢复中断导致连接失效时，宿主须使用原 ID 重连。

## 发送图片、音频和资源

两个适配器都可用 `prompt_blocks` 发送一轮完整输入，或用 `prompt_blocks_until` 增加取消信号。只发文本仍可调用 `prompt`。以下片段位于 `with_session` 回调内，两个附件变量均为宿主提供的标准 Base64 字符串。

```rust
use acp_client::prompt::{AudioContent, ContentBlock, ImageContent};

let blocks = vec![
    "请根据录音和图片解释这一题。".to_owned().into(),
    ContentBlock::Image(ImageContent::new(png_base64, "image/png")),
    ContentBlock::Audio(AudioContent::new(wav_base64, "audio/wav")),
];
chat.prompt_blocks(blocks, |text| print!("{text}")).await?;
```

- [标准 ACP](https://agentclientprotocol.com/protocol/v1/content) 支持文本和资源链接。`chat.prompt_capabilities()` 返回握手声明的图片、音频、内嵌资源能力。客户端不会自行下载链接。
- [Codex App Server](https://developers.openai.com/codex/app-server/) 使用文本和媒体数据 URL。图片、音频要求当前模型明确支持。首次发送媒体时自动查询并缓存本连接的模型能力，也可先调用 `chat.input_modalities().await?`。未列出的自定义模型、缺少能力字段或不支持查询时返回未知。原生适配器不接受资源块、带额外元数据的块或带参数的媒体类型。
- `UnconfirmedBlock` 表示模型能力未知，`UnsupportedBlock` 表示能力或映射不支持，`InvalidBlock` 表示字段或编码不合规。上述情况均不发起这一轮，也不会自动删除附件或改用转写。Base64 检查无法确认文件内容能否被模型解码。
- 内容数组序列化后最多 8 MiB，原生请求含封装也最多 8 MiB。超限返回 `InputLimit`。本地拒绝后仍可提交新问题。若取消发生在等候模型目录响应期间，未完成的 RPC 会使该连接关闭，需恢复原线程。

## Codex App Server

启用 `codex` 会直接运行 `codex app-server --listen stdio://`。需要宿主提供已配置的 Codex CLI。默认使用只读工作区和按需审批，无审核回调时拒绝命令与文件变更请求。以下命令会使用当前账户或配置的模型服务，可能产生费用。输入每行一轮，输出的线程和轮次 ID 在标准错误中。

```sh
printf '请简述当前项目的用途\n给出一句话总结\n' | cargo run --locked --features codex --example codex
printf '延续上次讨论\n' | CODEX_THREAD_ID="<上次的线程 ID>" cargo run --locked --features codex --example codex
```

[示例](examples/codex.rs)也接受一个可执行文件绝对路径。宿主通过 [codex::with_session](src/adapters/codex/mod.rs) 传入 `Config`、已批准的绝对工作目录和 `OpenMode`。保存 `chat.opened().id` 供后续恢复。`chat.prompt` 返回完成的轮次 ID。`chat.revert_before(id)` 会明确删除该轮及之后的持久化对话历史，文件变化保留。示例不会执行撤销。

[配置](src/adapters/codex/config.rs)可指定模型、推理强度、工作区权限、命令与文件变更审批回调以及 stdio 或 HTTP MCP 服务。`ApprovalPolicy::Never` 关闭询问，需要额外批准的操作可能被拒绝。若仅希望特定 MCP 工具免询问，先配置对应服务，再调用 `config.trust_tool("math", "add")`。该规则按原生工具名设置，影响该工具的每次调用。详见[官方 MCP 配置](https://developers.openai.com/codex/mcp/)。

### 接收提问、工具事件与历史

[原生交互](src/adapters/codex/requests.rs)通过 `Config` 的回调交给宿主。命令和文件审批、用户答案、MCP 表单分别处理。现有 `codex` 批处理示例仍只处理文本。

| 需要的能力 | 接入方法 |
| --- | --- |
| 回答 Codex 提问 | `with_user_input` 接收一组问题，按题目 ID 返回 `Answers`。空映射表示不回答。选项用标签原文，标记为 `is_secret` 的答案应由宿主遮挡并避免记录 |
| 打开计划模式 | 显式设置 `config.collaboration_mode = Some(CollaborationMode::Plan)`。仅设置模式时开启实验 API，指定 `Default` 可切回普通模式。未设置时服从服务端配置 |
| 逐次审批 MCP 工具 | `with_mcp_approval` 仅在 `OnRequest` 下处理显式配置的服务。回调收到活动线程、轮次、服务名、工具名和可选参数，返回 true 只同意本次请求。需要逐次审批的工具不要同时设为固定信任 |
| 处理标准 MCP 表单 | `with_mcp_form` 接收服务名、问题和字段定义，返回 `FormAnswer` |
| 处理 Codex 扩展表单 | `with_openai_form` 单独接收能完整映射到 ACP 字段的 `openaiForm`。无法完整映射时取消 |
| 处理嵌套对象和数组 | 启用 `structured-forms` 特性并注册 `with_structured_form`，接收 `McpForm<serde_json::Value>`，返回 `StructuredAnswer`。与 `with_openai_form` 二选一 |
| 确认外部链接 | `with_mcp_url` 仅对已配置服务启用，宿主向用户确认后返回 `UrlDecision` |
| 在两轮之间调整审批 | `chat.set_approval_policy(ApprovalPolicy::OnRequest)?` 从下一次 `turn/start` 生效。沙箱和固定 MCP 授权保持不变，修改这些配置需重新打开连接 |
| 显示工具活动 | `with_tool_events` 接收开始、进度、命令或文件操作输出、补丁变更数量和结束事件。按线程、轮次与条目 ID 关联，勿阻塞回调或直接记录原始输出 |
| 读持久化历史 | `chat.turns(20)?` 按新到旧分页。`chat.items(None, 50)?` 按旧到新分页，也可传 `Some(turn_id)` 限定一轮。调用 `next_page().await?` 直到返回 `None`。旧线程可选 `chat.items(None, 50)?.with_legacy_fallback()`，首次拒绝分页时会一次读取完整历史，`turns` 也支持此选项 |

在 Linux 的 Codex CLI 0.178.0 实测中，默认模式拒绝 `request_user_input`，Plan 模式可交互。`ApprovalPolicy::Never` 会让 Codex 直接拒绝测试 MCP 表单。需要免询问调用指定工具并保留用户填表能力时，使用 `OnRequest` 并仅对指定工具调用 `trust_tool`。未经宿主处理的命令或文件变更请求仍然拒绝。

## 运行本地 ACP Agent

通常只需启用 `stdio`。用 [with_session](src/adapters/stdio/mod.rs) 指定受信任的可执行程序、绝对工作目录、打开方式和时限。回调中先保存 `conversation.opened().id`，随后调用 `prompt`，或传入取消信号并等待 `prompt_until` 返回。回调结束时 SDK 关闭连接并回收进程。不要在文本回调里执行阻塞操作。

下面的例子用仓库自带的测试进程，在 POSIX shell 中演示新建、连续提问和跨进程恢复。`test-agent` 仅用于测试。安装依赖后，运行测试进程无需模型服务或凭据。

```sh
cargo build --locked --features test-agent --bin acp-test-agent --example stdio
state=$(mktemp -d)
agent="$PWD/target/debug/acp-test-agent"
printf '第一轮\n第二轮\n' | target/debug/examples/stdio "$agent" "$state" normal
printf '第三轮\n' | ACP_RESTORE_ID=fixture-1 target/debug/examples/stdio "$agent" "$state" normal
```

[stdio 示例](examples/stdio.rs)把每行输入作为一轮，只将助手文本写到标准输出。打开方式、会话 ID 和停止原因写到标准错误。接入真实 Agent 时，程序会继承宿主环境，可自行联网、读取本地文件或产生模型费用。ACP 工作目录不提供系统隔离。默认取消无人处理的权限请求。

## 标准 ACP 的 MCP 与授权

`with_session` 的第四个参数可以传 `Limits` 或 `SessionOptions`。后者支持官方 ACP 的 stdio、HTTP、SSE 描述。每次新建、恢复或加载会话都会携带本次配置，Agent 负责启动或连接服务。只传递允许该 Agent 使用的命令、环境变量和请求头。

```rust
use acp_client::adapters::{
    mcp::{McpServer, McpServerStdio},
    stdio::{Permissions, SessionOptions},
};

let options = SessionOptions {
    mcp_servers: vec![McpServer::Stdio(McpServerStdio::new("math", "/opt/tools/calculator"))],
    permissions: Permissions::default().trust_tool("math", "add"),
    ..SessionOptions::default()
};
```

| 宿主配置 | 当前会话的行为 |
| --- | --- |
| `Permissions::default()` | 手动模式。未匹配显式信任规则时咨询 `with_reviewer` 回调，未配置则取消 |
| `Permissions::new(PermissionMode::Session)` | 重复请求的工具、输入、选项等完全相同，可复用本次连接上已明确批准的一次性选择。重连清空 |
| `Permissions::new(PermissionMode::Auto)` | 对普通授权请求选择唯一的 `allow_once`。兼容 toolCall.sessionUpdate 为 tool_call 的嵌入式工具调用，其他未识别扩展或安全提示仍交给宿主审核。范围包含非 MCP 工具，例如 Agent 的命令执行。只应对可信 Agent 和工作区启用 |

`trust_tool` 接受已配置的服务名与精确工具名，适合仅放行指定工具。自动决策遇到风险提示、未知扩展、交互提问或缺少唯一一次性选项时会交给宿主。全自动模式不会代答用户表单。两轮之间可用 `chat.set_permissions(Permissions::default())?` 替换当前宿主策略。成功后清除旧会话授权，规则无效时保留原策略。

### 使用 TurnForge 保存工具授权

[双协议联测](scripts/approvals.rs)展示了如何通过标准 ACP 的 `Permissions::with_mcp_approval` 和原生 Codex 的 `Config::with_mcp_approval` 接入同一份授权记录。TurnForge 由宿主引入，客户端无需访问数据库。

- 宿主确认工作区、用户、频道和专题后，用 `set_tool_access` 明确授权或撤销指定服务的指定工具。每次收到审批请求都查询 `tool_allowed`，查询失败则拒绝。不要根据一次性批准自动写入持久规则。
- 标准 ACP 仅对可唯一分解的已登记 MCP 工具名调用该回调。回调优先于 Auto、静态信任和会话记忆，仅选择本次唯一的 `allow_once`。其他普通工具仍遵循原有策略。
- Codex 采用 `OnRequest`，需要动态撤权的工具不要同时配置 `trust_tool`，否则服务端可能不发起询问。两种协议都只能处理收到的请求。执行工具的宿主仍须核实实际来源、参数和执行当时的权限。

### 表单与外部链接

标准 ACP 通过 `SessionOptions.forms` 注册 `FormHandler::new(handle_form)`。只处理链接时用 `FormHandler::default().with_url(handle_url)`，两者都需要时用 `FormHandler::new(handle_form).with_url(handle_url)`。只声明已注册的能力。

可选的 [Codex 嵌套表单](src/adapters/codex/structured.rs)仅处理已配置服务的 `openaiForm`。支持带类型的对象、数组、字符串、布尔值和数字。使用本地 JSON Schema 校验，拒绝外部引用、未支持的关键字及未声明字段。根对象计为第一层，最多 8 层、128 个模式节点，表单定义和答案分别限制在 64 KiB。仅启用 `codex` 或 `stdio` 时不会引入该校验库。

两种适配器共用[字段校验](src/adapters/forms.rs)。提交时检查字段名、必填项、类型、Unicode 字符数、选项、数值范围、多选项数和 Rust 正则。格式提示和业务规则仍由宿主检查。

[URL 交互](https://modelcontextprotocol.io/specification/2025-11-25/client/elicitation)默认取消。启用后仅接收无内嵌用户名或密码的 HTTPS 链接。宿主应展示来源与实际目标，取得用户明确同意后再打开，避免记录敏感链接。客户端不会访问链接。`adapters::elicitation::UrlDecision::Accept` 只表示用户同意。标准 ACP 的 `SessionEvent::ElicitationComplete` 仅表明交互结束，登录结果仍需查询。详见[宿主交互设计](docs/architecture.md)。

命令行示例可在 Agent 路径之前重复传入 `--mcp-stdio 名称 可执行路径`。另加 `--auto` 才启用全自动。示例只处理文本批次，不提供交互审批界面。

## 使用已有连接

1. 宿主通过官方 SDK 的 `Client.v1().connect_with` 建立连接，设定整个操作的时限。
2. 在回调中用 `AcpV1::initialize(cx)` 取得该连接的能力快照。
3. 将适配器、宿主批准的绝对工作目录和 `OpenMode` 传给 `open_session`。返回值包含会话 ID 和实际成功的操作。

| 调用意图 | 行为 |
| --- | --- |
| `New` | 只调用一次 `session/new` |
| `RestoreOnly(id)` | 按能力依次尝试 resume、load，无法恢复则返回错误 |
| `RestoreOrCreate(id)` | 只有没有可用恢复方法、方法缺失或资源不存在时，才允许改为新建 |

鉴权失败、请求取消、会话 ID 不符或结果不确定时立即停止。宿主须妥善处理超时后结果未知的创建请求。

## 验证

```sh
cargo fmt --all --check
cargo test --locked --no-default-features
cargo clippy --all-targets --all-features --locked -- -D warnings
cargo test --all-targets --all-features --locked
cargo doc --no-deps --all-features --locked
```

[并发测试](tests/concurrent.rs)随全功能测试运行。每个会话使用独立连接。即使两个 Agent 报告相同 ID，也要分别持有会话、权限策略和发现记录。连接池与并发配额由宿主管理。

[本机网络测试](tests/mcp_transport.rs)需单独运行，使用 Node 和官方 MCP SDK 的测试进程。把 `MCP_TEST_SDK` 指向已安装并含依赖的 `@modelcontextprotocol/sdk` 1.32.0 包目录。该目录下应有 `package.json` 和 `dist/esm`。Linux 上已用 Node 26.13.1 验证。测试只监听回环地址，使用临时凭据，不调用模型。Rust 库运行时不依赖这个测试进程。

```sh
MCP_TEST_SDK="$PWD/node_modules/@modelcontextprotocol/sdk" \
  cargo test --locked --features stdio --test mcp_transport -- --ignored
```

Rust 测试直接读取[已提交的 TS 行为样本](tests/fixtures/session-open.json)。需要重新对照时，向[参考脚本](scripts/reference.mjs)传入已安装依赖的 TS v0.4.11 仓库路径。命令仅输出样本，便于先检查差异。

```sh
bun scripts/reference.mjs "$ACP_TS_ROOT" | diff -u tests/fixtures/session-open.json -
bun scripts/reference.mjs "$ACP_TS_ROOT" --prompts | diff -u tests/fixtures/prompts.json -
```
