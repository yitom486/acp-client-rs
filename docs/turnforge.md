# TurnForge 接入与能力矩阵

TurnForge 直接依赖本 crate，用 `acp_client::adapters::runtime` 作为统一入口。ForgeDesk 持有 UI 状态，TurnForge 负责逻辑请求 ID、持久化、重试决策及观测，AgentPools 可选地管理进程与租约。库只负责协议和连接内的运行控制。CLI 的安装、登录、版本固定及自身依赖由宿主管理。

## 最小接入

建议新接入锁定 `c4cfe96a021d3ad5a9219d685331b5d7bde8b0dd`，包含原生事件推送、工具参数与结果、统一 MCP 检查、Claude 动态服务配置与 Pi 显式配置目录。详见[原生 CLI 实测](cli-validation.md)。相邻检出时使用路径依赖。路径本身不锁定源码版本，需要单独核对检出的提交。

```toml
[dependencies]
acp-client = { path = "../acp-client", default-features = false, features = ["runtimes"] }
tokio = { version = "1", features = ["rt", "macros", "sync", "time"] }
```

推荐提交在远端可达后，可把 `path` 换为 `git = "https://github.com/yitom486/acp-client-rs.git", rev = "c4cfe96a021d3ad5a9219d685331b5d7bde8b0dd"`。默认 feature 为空。只用底层协议可选 `stdio` 或 `codex`，统一运行时用 `runtimes`，需要 Codex JSON Schema 表单验证再加 `structured-forms`。不要引入 `test-agent` 到生产。没有新增 Node、Bun、网关或桥接进程依赖。

[可编译的双会话示例](../examples/turnforge.rs)展示了流式输出、延后提交 B、等待 A/B 各自的结果和清理。下面是一轮的核心调用，假设已在 Tokio 本地执行器中取得 `program: &Path` 和 `cwd: &Path`，两者均为可信绝对路径。

```rust
use acp_client::adapters::runtime::{lookup, Launch, NewSessionRequest, PromptRequest, Feature};

let mut group = Launch::new(lookup("codex-native").unwrap(), program).sessions(cwd)?;
group.on_update(|_note| { /* 按 note.session_id 分发。完整示例用 on_native_event 同时提取正文和工具状态 */ });
let id = group.new_session(NewSessionRequest::new(cwd)).await?.session_id;
let _image = group.capabilities(&id)?.get(Feature::Image);
let (handle, run) = group.start_turn(PromptRequest::new(id.clone(), vec!["你好".into()]))?;
// 在等待的同时可把 handle.clone() 交给该次请求的控制端。
let result = run.await;
let _evidence = handle.snapshot(); // 即使 result 为 Err 也要保存
let _state = group.session_state(&id);
let stopped = group.disconnect().await;
let _report = result?;
stopped?;
```

可先运行 `cargo check --locked --features runtimes --example turnforge`。实际运行示例会提交两次提示，可能产生费用。自定义原生 ACP 程序可声明 `static CUSTOM: Runtime = Runtime::standard_acp("my-agent", &["acp"]);` 后传入 `Launch::new(&CUSTOM, program)`。只选择 CLI 原生支持的启动参数。

## TurnForge 预览包

ForgeDesk 使用相邻 TurnForge 检出中的预览包时，可由 TurnForge 统一引入协议依赖。以下一行放入应用的 `[dependencies]`。

```toml
turnforge = { package = "turnforge-native", path = "../turnforge/bindings/native/preview" }
```

在 TurnForge 工作区已包含 `tracked` 模块和 `Harness::settle_turn` 的前提下，调用方可复用现有宿主存储或默认 SQLite。示例中的 profile 由宿主提供，需区分账号、原生存储、可执行文件、协议及配置。principal 与 Key 的第二项一致。不要将凭据写入这些标识。

```rust
use turnforge::tracked::{Restore, Submission, TrackedGroup};

// group 是已配置回调、尚未打开会话的 runtime::SessionGroup。
let mut jobs = TrackedGroup::new(group, harness, profile, principal, Restore::Resume, on_update)?;
match jobs.start(&key, "request-1", "检查构建结果", &[]).await? {
    Submission::Replay(saved) => show_saved(saved),
    Submission::Live { handle, run } => {
        // UI 只拿本次句柄。调用方还可继续 jobs.start(...) 提交其他会话。
        let result = run.await;
        let execution = handle.snapshot();
        show_result(execution, result);
    }
}
jobs.disconnect().await?;
```

这里的 show_saved 和 show_result 是应用回调。实际应用在所有退出路径都要清理连接。ACP 仅声明 load 且已有持久会话时选 `Restore::Load`，不会在严格恢复失败后回退到新建。长连接的直接执行入口只接受正文及按序提供的附件快照。显式领取已有持久队首仍走原入口，不能向两处重复提交。

- `start` 预留回执并取得路由。首次轮询时绑定原生 ID，随后才驱动提示。丢弃尚未轮询的 future 会尝试释放 opening 记录，已打开的路由可用 `release(&id)` 回收。绑定后丢失 future 时，存储可能仅保留 Sent。
- 回执通过 `settle_turn` 结算。使用 `jobs.turn_evidence(&key, request)` 或 `Harness::turn_evidence` 查询实现了该扩展的存储。旧记录或自定义存储没有证据时保留未知。原生关联 ID 由 `TurnHandle` / `TurnReport` 提供，默认不进入持久证据。
- `tracked::measurements` 按 Turn / Session / Snapshot / LastCall 输出可用字段。仅 Turn 可作为本轮用量入账。完整费用单位、推理计数、最近一次模型调用仍可从 `report.usage` 读取。重放只返回已存结果。

在 TurnForge 根目录运行 `python3 validation/forgedesk/migration.py --preview ../forge-desk ../acp-client` 可用临时副本验证历史回执。需先按该项目的预演说明准备本地测试程序及桌面构建依赖。重开阶段仍会测试桌面现有的直连路径，单依赖验证单独运行。

## 能力判断

✅ 已有接口，🟡 受协议、版本、配置或证据限制，🛠 已计划验证或补齐，⚪ 由上层负责，❌ 当前底层接入方式没有该操作。表中判断针对本库当前绑定，不推断所有 CLI 版本。具体版本和已测范围见[运行时记录](runtimes.md)。

[Feature 与快照](../src/adapters/runtime/capabilities.rs)按三个维度独立回答问题。

| 字段 | 解释 |
| --- | --- |
| `implemented: bool` | 客户端对该协议或方言是否有实现。包含协议专用入口。 |
| `declared: Support` | 对端握手、模型目录或命令目录给出的证据。原生 RPC 没有声明机制时保留 `Unknown`。 |
| `available: Support` | 本地路由、当前模型、宿主回调和会话状态可判断的可用性。明确缺少前提为 `No`，证据不足为 `Unknown`。即使为 `Yes`，仍受忙碌、鉴权、额度及远端策略限制。 |

启动前用 `Runtime::capabilities()`。如需在建会话前展示 ACP 声明，可用 [stdio::probe](runtimes.md#不发提示词的能力检查) 的结果调用 `runtime.negotiated_capabilities(&response.agent_capabilities)?`。探测会另启进程，已有会话时直接用 `Session::capabilities()` 或 `SessionGroup::capabilities(&id)?`，这两个方法不会主动发 RPC。ACP 的图片声明可能只精确到智能体，无法推出每个模型都支持。旧 `controls()` 用于快捷判断，`agent_capabilities()` 在原生协议上是局部映射。

用 `model_ids().await` 填充可用目录。快照的 `model_choices` 和 `commands` 为 `None` 表示没有可识别的目录，`Some(vec![])` 表示明确返回空列表。Codex 的统一 `select_model` 需要唯一模型标识和有效的默认推理强度。缺少默认值时，可在原生 `Conversation::select_model` 显式传入该模型支持的强度。

在配置、命令、Skills、账户、用量变化、切换模型、重连及轮次结束后重新取快照。组内运行中的路由返回开跑时的能力快照，实时进展从句柄和回调读取。没有覆盖每个字段的变更推送。

Codex 和 Pi 的空闲会话可显式调用 `session.refresh_model_ids().await` 或 `group.refresh_model_ids(&id).await`。Codex 也可用 `Conversation::refresh_models` 读取完整条目。目录首次取得、变化或失效时发布 `SessionEvent::ModelsChanged`，收到事件后读取快照即可。没有后台轮询。刷新失败时丢弃旧目录，不发布半页结果，也不切换当前模型。Codex 明确拒绝 model/list 时记为不可查询，普通读取复用该结论，显式刷新可重新探测。标准 ACP 使用配置推送，Claude 使用初始化目录，两者主动刷新返回 `MethodNotFound`。

## 会话、配置与高级操作

以下无前缀的方法默认属于 `Session`。组的同名模型、命令、账户和用量方法首参为 `&id`。协议专用操作可用 `acp_mut()` 后调用连接的 `run`，或 `codex_mut()`。组内通过 `run_acp(&id, async |chat| { … })`、`run_codex` 借用空闲路由。只在独立 Session 上提供的便捷方法无需在 TurnForge 重写。

| 能力 | 状态与调用 | 边界 |
| --- | --- | --- |
| 新建、恢复 | ✅ `Launch::open`、组 `new_session` / `resume_session` | 绑定租户、CLI、账号、配置、工作区、连接代次和原生 ID。恢复须有原记录及对应协议支持。 |
| 加载、列举 | 🟡 组 `load_session`、`list_sessions`、`Launch::list_sessions` | 显式 load 走 ACP，按握手决定。持久化分页列表限 ACP / Codex。`session_ids()` 只列本地绑定。 |
| 关闭、释放 | 🟡 `close`、组 `close_session`、`release`、`disconnect` | 远端关闭或取消订阅限对应协议。释放本地绑定、终止连接、归档、删除各自独立。 |
| Fork、指定位置 | 🟡 `fork`、`fork_at`、`fork_before`、`Launch::fork_claude` | ACP 按能力和实时游标。Codex 按持久轮次，at 包含目标，before 排除目标且不能早于首轮。Claude 在新进程分支，见[约束](runtimes.md#claude-分支)。 |
| Rewind、预览 | 🟡 `rewind_target(n)`、`rewind(id)` | Codex 预览只读，执行前复核，删除目标及之后的轮次。ACP 依赖活动游标。均不回滚外部副作用。 |
| 文件检查点 | 🟡 Claude `file_checkpoint`、`preview_file_rewind`、`rewind_files` | [显式启用](runtimes.md#claude-文件检查点)，先 dry run，再单独确认写入。 |
| 压缩 | 🟡 `compact`、`compact_with_instructions` | Pi / Codex 专用操作，Claude、OpenCode、Antigravity 依赖命令。自定义指令限 Pi 和有该命令的 Claude。 |
| 归档、取消归档、删除 | 🟡 `archive`、`Launch::unarchive_session`、`delete` | ACP / Codex 按支持执行，宿主授权，结果不明先查询。 |
| 原生历史与分页 | 🟡 Codex `Session::saved_turn`、`SessionGroup::saved_turn`、`Conversation::turns` / `items` | 可按 thread / turn 核对持久记录。旧版读取回退用分页读取器的 `with_legacy_fallback` 显式开启。ACP load 的重放范围由对端决定。 |
| 当前模型与切换 | ✅ 快照 `model` / `model_choices`，`model_ids`、`select_model` | Pi 用 provider/model，Codex 使用默认推理强度，ACP 需唯一模型配置项。 |
| 推理等级 | 🟡 `thinking` / `thinking_choices`、`set_thinking` | Claude 为十进制 token 预算，Pi 用等级，Codex 依模型目录，ACP 按 ThoughtLevel。没有目录时不编造候选。 |
| 模式、配置 | 🟡 快照 `mode` / `mode_choices` / `config`，`Session::set_mode`、`Session::set_config_option`，组方法首参为 `&id` | 仅空闲 ACP 会话。模式优先使用配置项，旧协议走 session/set_mode。其他协议返回 MethodNotFound，沙箱按原生配置。 |
| Slash Commands | 🟡 `command_names`、`Session::wait_for_command_names` | 等待首份目录仅用于 ACP。Claude 使用初始化目录和 `commands_changed`，Pi 主动查询。Codex Skills 不等于命令。 |
| 有序多模态 | 🟡 `PromptRequest::new(id, blocks)` | 原顺序校验。ACP 按声明接受图片、音频、嵌入资源和资源链接。Codex 图片、音频核实模型。Claude 文本与图片，Pi 要求非空文本在图片前。 |
| 任意本地文件路径 | ❌ `Feature::File` | 不自动读取、上传或重排文件。宿主授权后按模型能力构造资源或媒体块。 |
| MCP、发现及撤销 | 🟡 `Session` 和 `SessionGroup` 的 `require_mcp_tool`、`ensure_mcp`、`monitor_mcp` | 组方法首参传 `&SessionId`。Codex 和 Claude 可检查原生目录，标准 ACP 需要同一传输的发现证据。Pi 仅通过 `NativeTools::with_pi_mcp` 启用受信任配置。权限与服务管理见[绑定规范](bindings.md#mcp-管理边界)。 |
| Skills | 🟡 Codex `Conversation::skills(force_reload)`、`SessionEvent::SkillsChanged` | 当前工作区目录摘要，保留启用状态及错误数量。 |
| 公开的后台活动 | 🟡 `subscribe`、`children`、`tasks` | 子会话和 Claude 任务各自保留最近 256 个标识。没有通用后台任务控制、完整历史或自动接管。 |
| 原生 Code Mode、PTC | ❌ `Feature::CodeMode` / `Ptc` | 当前绑定没有可验证的调用入口。⚪ 可选 Code Mode 和调度由 TurnForge 负责。 |

## 动态并发与统一轮次

| 需求 | 状态与调用 | 约束 |
| --- | --- | --- |
| 动态增加 B、查询 C | ✅ [SessionGroup::start_turn](../src/adapters/runtime/dynamic.rs)、`session_state(&id)` | 返回 `(TurnHandle, TurnFuture<'static>)`，可继续使用组。状态为 Ready / Busy / Invalid / Missing，本地 Ready 不保证进程可达。 |
| 单会话、隔离 | ✅ `Session::start_turn` | 同样返回句柄，future 借用 Session 至结束。需要独立身份、沙箱、故障域或单独生命周期时优先使用。 |
| 取消 B、追加 A | ✅ [TurnHandle](../src/adapters/runtime/execution.rs) 的 `cancel()`、`steer` / `steer_blocks` | 每次调用独立通道，可克隆。取消返回值只表示本地发信。支持追加的旧句柄结束后报 SessionClosed，其他协议报 MethodNotFound。 |
| 释放与复用 | ✅ 组 `release(&id).await`，最后 `disconnect().await` | 同一 ID 忙时提交、修改或释放返回 SessionAlreadyOpen。先取消并等待该轮结束，再释放。不要丢弃运行中的 future 来表示取消。 |
| 批量取消 | ✅ 组 `active_turns()`、`cancel_active()` | 仅覆盖当前动态轮次，包含尚未轮询的 future。返回新增本地取消信号数。逐个等待已取得的 future，核对各自终态再断连，后续新轮次不受影响。 |
| 连接失效 | 🟡 `session_state`、`handle.snapshot()` | 共享 ACP / Codex 进程故障可能影响整组。保留失效绑定供查询和 `release`，断线后的本地释放无法证明远端已关闭。Claude / Pi 各会话独立进程。单轮失败仍应分别等待其他轮次。 |
| 固定批次及旧接口 | ✅ `prompt_many`、`prompt`、`prompt_until`、`prompt_blocks_until`、`prompt_steerable`、`prompt_acp` | 仍可使用。批次持有组的可变借用。按会话 ID 的旧 `cancellation()` 不携带轮次代次，不能用于迟到的 UI 请求。 |

**执行器约定**　`start_turn` 同步保留目标，调用方必须持续轮询 future 才会发送和推进协议。它是本地 future，适合 Tokio `LocalSet` + `spawn_local`、`join!` 或本地 `FuturesUnordered`。不要用要求 Send 的 `tokio::spawn` 直接启动。等待 steer 回执时仍要驱动原轮次。避免 `try_join!` 在第一项出错时丢弃其他请求。共享进程应限定在同一信任范围、工作区和握手配置内，不跨租户按字符串 ID 合并。相同原生 ID 在不同组用不同句柄和回调上下文。

**宿主已有连接**　可用 `Session::from(stdio_connection)` 或 `Session::from(codex_conversation)` 移交所有权，无需再次打开 CLI。若 UI 在建连前已调用 `codex::steering()`，将该次接收端传给 `Session::start_turn_with_steering(req, receiver)`，原发送端和新句柄控制同一轮。

**派发前检查**　用 `acp_client::prompt::validate(&blocks)` 检查内容与序列化预算。组的 `workspace()` 可核对绑定目录，`preflight(&request).await` 对空闲会话复用协议输入校验。Codex 媒体可能触发模型目录查询。预检不发送提示，也不预留路由或承诺引擎接受。预检后仍须处理实际发送时的错误。

## 忙碌时的处理

下表的结论针对相同会话。所有入口都拒绝在活动轮上再调用一次 `start_turn`。⚪ 需要独立下一轮时，TurnForge 等上一轮终态后再决定是否提交，结果未知时暂停。不同会话可以并行。

| 智能体 | 本轮追加 | 原生下一轮及客户端边界 |
| --- | --- | --- |
| Codex | ✅ `turn/steer`，多模态起始可组合追加，校验当前 turn。纯文本起始而将要追加媒体时先查 `input_modalities()` | 🟡 实验性待执行项查询和删除，未暴露新建排队请求。参见 [App Server](https://developers.openai.com/codex/app-server/)。 |
| Claude Code | ❌ | 🟡 [2.1.346 实测](runtimes.md#排队和轮中追加)可按 UUID 观察入队、开始、完成与撤回。多条消息可能合并成一个结果，未提供逐消息独立结算接口。 |
| Pi | ✅ 多模态起始与 `steer` 可组合，文本在图片之前 | 🟡 [原生命令](https://github.com/badlogic/pi-mono/blob/main/packages/coding-agent/docs/rpc-commands.md)区分 steer 和 follow_up，clear_queue 作用于队列。[生命周期事件](https://github.com/badlogic/pi-mono/blob/main/packages/coding-agent/docs/rpc.md)不足以按每条 follow_up 独立结算。普通 prompt 意外收到 queued 时记录证据并停止，禁止重发。 |
| OpenCode | ❌ | ⚪ 原生 ACP 入口未暴露独立队列，宿主排队 |
| Copilot | ❌ | ⚪ 原生 ACP 入口未暴露独立队列，宿主排队 |
| Cursor | ❌ | ⚪ 提问方言没有提供独立队列，宿主排队 |
| Antigravity | ❌ | ⚪ 走 CLI 原生 ACP，宿主排队 |
| DeepSeek | ❌ | ⚪ 原生 ACP 入口未暴露独立队列，宿主排队 |
| 自定义 ACP | ❌ | ⚪ 标准 v1 入口未绑定未知私有扩展，宿主排队 |

`Feature::NativeQueue` 要求独立追踪下一轮，目前所有绑定的 implemented 均为 false。Codex 0.178.0 实验 schema 有 add / list / update / reorder / delete / start。在隔离探测中 add 返回 ID，紧接着 list 为空、delete 为 false，不能证明已经执行或执行完毕。仅在建连前显式设置 `codex::Config::experimental_queue = true` 后，通过空闲 `Conversation::queue_page(cursor, limit)` 获取条目 ID 和可选 client_message_id，`cancel_queued(id)` 只在确认删除时返回 true。不能据此取消正在执行的轮次。🛠 后续验证重点是跨版本按 ID 关联入队、开始、撤回和终态的契约，未满足前不对外承诺独立队列。

## Durable 判断依据

使用 `TurnReport { response, execution, usage }`，最终停止原因取 `response.stop_reason`。在错误路径仍读取 `handle.snapshot()`。可用 `changed().await` 等待最新值，中间快照会合并。以下证据只涵盖初始提示，不涵盖打开会话、探测、工具和追加请求。

| 证据 | 应如何处理 |
| --- | --- |
| ✅ 同步 `start_turn` 返回错误，或终态 `Outcome::NotSent` | 本次提示未提交。例如请求验证不通过、发送前取消或尚未轮询就丢弃。运行中的 Delivery::NotSent 随时可能改变。 |
| 🟡 `Delivery::Attempted` / `Submitted` / `Written` | 分别是开始尝试写、已交 SDK 但看不到管道刷新、原生写入完成。都可能产生副作用，均不能单独证明引擎接受。 |
| 🟡 `accepted` / `queued` / `running` | 独立的正向证据，分别表示原生接受、明确入队、观察到执行活动。false 可能只是未观察到。 |
| ✅ `Outcome::Rejected` / `Failed` / `Completed` | 分别表示收到相关拒绝、明确失败、完成。拒绝仅用于能关联的初始请求拒绝。失败、完成和中断均可能已执行工具。 |
| ✅ `Error::Cancelled` / `Outcome::Cancelled` | 先排除发送前取消。[ACP 取消](https://agentclientprotocol.com/protocol/prompt-turn)等待最终 cancelled。原生中断需控制确认和对应停止事件。Claude / Pi 发送后中断需重新建连。 |
| 🟡 `Error::CancelUnconfirmed` | 不能证明取消成功。Codex 正常完成先到时可能同时保留 Outcome::Completed，以终态证据对账。旧 prompt_acp 会将明确取消转换为 StopReason::Cancelled。 |
| 🟡 `Outcome::Unknown` 或 `CancelUnconfirmed` | 写后失联、超时、协议异常、运行中丢弃等均可能留下副作用。冻结自动重试，核对历史或请用户决定。仅凭一个 Error 变体不能推断未发送。 |

`Execution` 暴露 session_id、可选 request_id、turn_id 和最近的 message_id。RPC ID 只在对应连接有效，不能充当幂等键。❌ 无通用按请求 ID 查询执行结果的接口。Codex 可按线程和轮次读历史，未找到记录也不能证明未执行。恢复原会话使用 `OpenMode::RestoreOnly(id)` 或明确指定组的 resume / load，校验原 ID 和工作区，失败即停。不要用 RestoreOrCreate 处理不确定轮次。恢复连接不续接已丢失的原请求，也不自动重新提交。

### Codex 断线后核对状态

在相同账号、配置、工作区和原生存储中，严格恢复原线程后再查询。下例的 `execution` 来自原轮次的 `handle.snapshot()`，`group` 已绑定恢复后的空闲线程。

```rust
let saved = match execution.turn_id.as_deref() {
    Some(turn_id) => group.saved_turn(&execution.session_id, turn_id).await?,
    None => None,
};
```

单会话用 `session.saved_turn(turn_id).await`。查询在 setup 时限内分页扫描原生轮次元数据，返回 `Option<codex::TurnSummary>`，保留原始 `id` 和 `status`。不读取消息正文，不自动回退到完整 thread/read，不改写原轮次的 `Outcome`。同一轮次 ID 可出现在不同线程。找不到记录、没有轮次 ID、状态无法识别或查询报错时，执行结果仍不确定。即使状态为 completed，也要另行核对需要的正文、工具结果及外部副作用。其他运行时返回 `MethodNotFound`。

Linux 实测 Codex 0.178.0 在第一条用户消息前尚未创建可读历史，查询返回 `Error::Rpc(-32600)`，见[隔离测试](../tests/codex_discovery.rs)。另用临时 HOME 和回环模拟 Responses 服务发送一轮后重启 App Server，严格恢复原线程。按原轮次 ID 查到 `completed`，查询不存在的 ID 得到 `Ok(None)`。模拟服务总共只收到一次模型请求。

⚪ TurnForge 在轮询前记下逻辑请求，分别持久化证据和最终结果。若宿主进程在写入和记账之间崩溃，仍按未知处理。

## 可靠交付和交互

| 数据 | 接口与可靠性 |
| --- | --- |
| ✅ 正文和结构化更新 | 提交前注册 `on_update`，在同步回调中按 SessionNotification.session_id 接收 AgentMessageChunk、可用的工具、计划和配置更新。不经过可丢失的广播。回调须快速接收并自行保存，断线后没有通用补发，最终结果不含完整正文。 |
| ✅ 原生事件推送 | `Session::on_native_event` 和 `SessionGroup::on_native_event` 直接接收正文、原生工具、活动、Codex 详情及可用的轮次结果。需要显式注册。 |
| ✅ 最终结果、错误、中断 | 等待每个 `TurnFuture`，配合 `TurnHandle::snapshot`。没有持久回执，丢弃 future 不保证远端中断。 |
| 🟡 工具与命令 | ACP `Conversation::on_tool_event`，Codex `Config::with_tool_events` 保留可用的 item / tool ID、线程、轮次、名称、状态、进度、输出和补丁计数。Claude `tool_progress` 与 Pi `tool_execution_update` 映射到 `on_update` 的 ToolCallUpdate 和广播 Tool，保留原 ID，省略工具参数与部分输出。失败看终态 status，退出码仅在收到对应 ShellExit 时可用。 |
| 🟡 逐工具文件变更 | 标准 ACP 可选 `ClientServices::on_tool_diffs`，Codex 可选 `Config::with_turn_details` 的 `Detail::FileChanges`。也可从原生事件回调读取。 |
| 🟡 思考摘要、原生 Diff、交互 ID | Codex `Config::with_turn_details` 只交付匹配的 thread / turn，`Detail::Summary` 是公开摘要增量，`Diff` 是整轮替换快照，`Interaction` 保留匹配的原始 RPC ID。不要将补丁、正文和交互内容写入通用日志。 |
| 🟡 进度、重试、子任务、配置、用量 | `subscribe()` 或组 `subscribe(&id)` 的 [SessionEvent](../src/adapters/events.rs) 广播容量为 64，慢读者可收到 Lagged。用 children、capabilities、usage_snapshot、账户和目录查询刷新当前状态。无法由快照重建全部增量、工具输出或重试顺序。 |
| ✅ 审批和输入 | 专用回调直接等待宿主决定。每个请求使用独立的一次性应答通道，绑定租约、连接代次、会话、轮次和可选原生交互 ID。UI 在应答接收端关闭后丢弃迟到结果，不能交给下一次请求。 |

在组首次打开前通过 `with_acp_services`、`with_codex_config`、`with_native_tools` 工厂为每个会话创建独立回调。工厂本身不接收远端 ID，可在创建时捕获独立的宿主标识，再关联打开结果。共享连接无法归属到会话的扩展不应跨会话路由，改用独立 Session。原生 ID 未提供时保持空缺。

### 原生事件推送

启用 `runtimes`，在提交前注册一次。参考[双会话示例](../examples/turnforge.rs)和[类型定义](../src/adapters/runtime/native_event.rs)。以下示例假设 `group` 已创建，`view` 是宿主的同步接收端。

```rust
use acp_client::adapters::runtime::NativePayload;

group.on_native_event(move |event| {
    let key = (event.session_id, event.turn_id);
    match event.payload {
        NativePayload::Update(update) => view.update(key, update),
        NativePayload::Tool(tool) => view.tool(key, tool),
        NativePayload::Activity(activity) => view.activity(key, activity),
        NativePayload::CodexDetail(detail) => view.detail(key, detail),
        NativePayload::Finished { execution, result } => view.finish(key, execution, result),
        _ => {}
    }
});
```

按宿主连接代次和逻辑请求隔离事件。不同连接可能使用相同的会话 ID，同一连接的不同会话也可能复用轮次或工具 ID。`event.protocol` 给出绑定协议，`turn_id` 在未提供时为 `None`。组回调在提交时绑定，替换回调只影响后续提交。不同会话可以交错，单轮按解析顺序同步交付。回调里只复制必要字段，避免阻塞、写盘或记录原始数据。没有后台读取、缓存或断线补发。

| 来源 | `NativePayload::Tool(tool)` 的 `tool.source` |
| --- | --- |
| 标准 ACP | `ToolPayload::Acp` 借用 SDK 原始 `ToolCall` 或 `ToolCallUpdate`，保留可用的 raw_input、raw_output、content、路径和 Diff。 |
| Codex | `Codex { event, item }` 提供对应的 `ToolEvent` 和可选启动或完成项，包括命令、MCP 参数与结果。协作工具仅交付类型化元数据。补丁替换、公开摘要和交互 ID 走 `CodexDetail`。 |
| Claude Code | `Claude { block, result, message_id, uuid }` 提供单个 tool_use 或 tool_result。只有能归属到该结果时才附带外层 tool_use_result。顶层进度为 `ClaudeProgress`。 |
| Pi | `Pi` 提供原生工具执行帧，按需读取 args、partialResult、result 和 isError。 |

`tool.id` 用于关联，`start` 表示启动帧。更新可能省略名称、类型或状态。工具参数、输出和文件内容不可信，可能包含敏感信息。审批仍走原有专用回调。TurnForge 负责决定可向哪个视图交付哪些字段。

- `Update` 与 `on_update` 共享非工具内容，工具单独通过 `Tool` 到达。两条回调同时使用时只从一个入口累计正文和工具次数。
- `Activity` 包含会话级任务、子智能体、退出码和重试等元数据，省略重复的字节计数和工具状态。连接级账户、额度和 URL 交互通知仍通过 `subscribe` 和专用查询读取。
- `start_turn` 和单会话 `start_turn_with_steering` 的 future 返回前交付一次 `Finished`。包含错误和实际执行证据，`Unknown` 不能自动重发。提交前校验失败或丢弃 future 没有该通知。旧的 `prompt` 和 `prompt_many` 以返回值为准。

### 文件变更的接收与替换

`Feature::ToolDiffs` 表示标准 ACP 或 Codex 会话是否安装了专用接收回调或原生事件回调。即使可用，智能体也可能不提供变更。Claude 和 Pi 的工具结果可能自带补丁，格式由工具决定。回调同步执行，数据只在本次调用期间借用。按连接、会话、轮次及工具 ID 保存，避免把不同会话的同名工具合并。

- 标准 ACP 的 `stdio::ToolDiffSnapshot` 提供 `session_id`、`tool_call_id` 和按原顺序排列的 SDK `Diff` 引用。新增文件可能没有 `old_text`。更新省略 content 时保持原展示，显式替换 content 时以本次差异列表为准，空列表表示清除。SDK 可能忽略无法解析的内容。
- Codex 的 `Detail::FileChanges` 保留 `item_id` 及每个文件的 `path`、`kind`、`diff`。更新操作可能带 `move_path`。任一项缺少必要字段或操作无法识别时跳过该份列表。单独的 `Detail::Diff` 仍代表整轮补丁。
- 文件变更可能在工具执行前出现。宿主需要核对工具终态，不能据此判断写盘成功、读取本地路径或自动应用补丁。路径、文件内容和 SDK 元数据都可能含有私密信息。

### Claude 任务和动态命令

通过 `SessionEvent::Task` 接收 `task_started`、`task_updated`、`task_progress` 和 `task_notification`。用 `session.tasks()` 或 `group.tasks(&id)?` 查询当前快照，组内忙碌时也能读取。按会话内的 `task_id` 关联，保留 CLI 实际给出的 `run_id`、`tool_use_id`、`parent_task_id`、任务类型、后台标记和状态。进度计数只反映收到的通知数。开始消息本身没有明确状态时保留空值。已有运行 ID 时忽略更早或没有运行 ID 的通知。旧版始终没有运行 ID 时无法可靠区分重启的任务。

`Feature::TaskActivity` 在首次观察前为 Unknown。组内执行中的能力快照保持轮次开始时的值，轮次结束后重新查询。快照可能落后于远端，库只在调用方驱动协议读取时处理通知。慢订阅者可以重新读取快照，无法恢复已经丢失的中间事件。任务 ID 不能用于恢复原生会话。任务描述、提示词、文件路径和摘要不进入广播。

Claude 的 `api_retry` 发布 `Notice::Retry`，不要因此重发输入。收到新的命令列表时更新 `commands` 与 `compact` 可用性，相同列表不会重复发布 `CommandsChanged`。空列表会撤下旧命令。

### 审批、授权和取消

| 入口 | 审批、授权和取消边界 |
| --- | --- |
| 🟡 ACP | `Permissions::with_reviewer` 和 `PermissionMode::Session` 在当前会话内按输入与选项记忆。空闲时 `set_permissions` 更换策略、清除记忆。可用 `FormHandler::new`，Cursor 有 `ClientServices::cursor_questions` / `cursor_plan`。 |
| 🟡 Codex | `Config::with_reviewer`、`with_user_input`、`with_mcp_form`、`with_openai_form`、`with_structured_form`、`with_mcp_url`。在 Config 设置 sandbox，空闲时用 `Conversation::set_approval_policy` 切换审批策略。serverRequest/resolved、轮次结束或取消会废弃未决应答。 |
| 🟡 Claude | `NativeTools::new` / `with_claude_reviewer` 只审 CLI 发来的 can_use_tool，不更改参数。control_cancel_request、终态或取消后不再发送迟到回答。CLI 可能自行决定工具是否放行。 |
| ❌ Pi 逐次审批 | 仅预先允许工具清单，无统一逐次审批、结构化提问或沙箱保证。 |
| ⚪ 跨连接授权与撤销 | 宿主持有授权记录，ACP / Codex 可用 `with_mcp_approval` 在调用时重查。对已授予远端的权限不能假定本地撤销能追溯生效，必要时撤销服务端凭据、断开并重建。 |

ACP 在每轮内按顺序处理宿主请求，等待审批时继续交付正文、配置和终态。轮次结束、取消或断线时释放未完成的回调，未开始的请求不会转交下一轮。对端已经收到的决定及已经执行的工具操作无法撤回。宿主回调必须异步让出执行权，等待用户期间暂停空闲计时，整轮超时仍生效。每轮最多缓冲 32 个待处理的宿主请求，溢出会终止该轮并使本地路由失效。

## 用量与额度

以 [Cargo.lock](../Cargo.lock) 中 SDK 5.9.0 和 schema 1.25.0 为准。核对 schema 的 `src/v1/agent.rs` 可见 `PromptResponse.usage` 的字段说明指本轮，`Usage` 的计数说明却指跨轮累计。`src/v1/client.rs` 的 UsageUpdate 描述上下文占用及累计费用。**禁止直接累加 PromptResponse.usage**。统一读取 `TurnReport.usage`、`Session::usage_snapshot()` 或空闲组的 `usage_snapshot(&id)?`。

| 来源 | 统计区间和限制 |
| --- | --- |
| 🟡 标准 ACP | 原始计数保留在 `unscoped`，不推算差额。UsageUpdate 的 used、size 映射为 `context`，`context_limit` 单列，`session_cost` 保留原金额和货币或 credits。 |
| 🟡 Codex | `session` 为累计量，`last_call` 为最近一次模型调用。`turn` 只在有可靠起点和完整单调计数时取差。恢复或回退后缺基线时保持 None。上下文窗口只填上限，不能把最近调用量当作实际占用。 |
| 🟡 Claude | 结果 usage 按轮读取。原始输入不含缓存读写，归一化输入将其计入一次。`total_cost_usd` 放入 `unscoped_cost`，不推断其区间。 |
| 🟡 Pi | 仅在各助手步骤计数完整且没有溢出时汇总本轮。没有可靠实付金额则留空。 |
| 🟡 账户 | `auth_status(AuthStatusRequest::new())`、`quota_status(QuotaStatusRequest::new())`，组按 id 查询。ACP 看握手，Codex 走原生映射。AccountChanged / RateLimitsChanged 后刷新。额度与限流不能当作调用成本。 |

使用 SDK 的 input_tokens、output_tokens、total_tokens、cached_read_tokens、cached_write_tokens、thought_tokens。Codex 的 reasoning_output_tokens 对应 thought_tokens。缓存和思考均为分项，不再加进总量。缺项不补估计值。⚪ TurnForge 只将有明确单轮口径的数据计入轮次，累计快照按同一会话覆盖，区间不明的快照单列。

## 回归入口

- [组并发和隔离](../tests/runtime_group.rs)覆盖动态插入、同名线程、忙碌拒绝、旧句柄、释放和失联。
- [运行时测试](../tests/runtimes.rs)、[严格恢复](../tests/session_contract.rs)、[Codex 交互](../tests/codex/interactions.rs)覆盖协议映射、取消、迟到回答及不可重放边界。
- [真实 Codex 发现测试](../tests/codex_discovery.rs)需显式指定 CODEX_TEST_CLI。常规回归主要用协议测试进程，不能证明所有本机账号、模型及版本均可用。
- 可用 `python3 scripts/check-downstream.py ../turnforge` 运行下游契约测试。不会自动把 TurnForge 的业务逻辑迁到新接口。
