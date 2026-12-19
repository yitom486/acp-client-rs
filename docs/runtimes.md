# 按运行时 ID 接入智能体

所有智能体由同一个 `acp-client` crate 管理。[内置目录](../src/adapters/runtime/catalog.rs)只收录 CLI 自带的协议。客户端直接启动指定版本的可执行文件，经标准输入输出通信，不启动额外的转换进程，也不安装软件。各版本的恢复、并发、取消、图片顺序和用量结果见[原生 CLI 实测](cli-validation.md)。

## 选择和启动

`stdio` 或 `codex` 可用时，`adapters::runtime::lookup` 可查询 ID 和别名，`BUILTINS` 可枚举内置项。`discover()` 只在 PATH 的绝对目录中查找候选程序。请核对名为 `agent` 的程序是否来自 Cursor。宿主需要检查来源、版本、工作区和继承的环境变量。

用 `runtimes` 同时启用 CLI 自带的 ACP、Codex App Server、Claude Code 和 Pi RPC。下面第一条命令只列出 ID、协议和候选路径。其他命令使用宿主已经安装和批准的程序，可能访问外部模型并产生费用。

```sh
cargo run --locked --features runtimes --example runtime
printf '第一轮\n第二轮\n' | cargo run --locked --features runtimes --example runtime -- pi-native /absolute/path/to/pi
printf '继续\n' | ACP_RESTORE_ID="<上次的 ID>" cargo run --locked --features runtimes --example runtime -- pi-native /absolute/path/to/pi
printf '你好\n' | cargo run --locked --features runtimes --example runtime -- agy /absolute/path/to/agy
```

[示例](../examples/runtime.rs)每行一次提问，在标准错误中给出会话 ID。指定运行时但没有输入时仍会创建或恢复会话。只需探测 ACP 握手时可用 `stdio::probe(runtime.acp_config(program)?, limits)`。

```rust
use acp_client::{Error, OpenMode, adapters::runtime::{Launch, lookup}};
use std::path::Path;

async fn ask(id: &str, program: &Path, cwd: &Path) -> Result<String, Error> {
    let runtime = lookup(id).ok_or(Error::Configuration)?;
    let mut session = Launch::new(runtime, program).open(cwd, OpenMode::New).await?;
    let saved = session.opened().id.clone();
    let result = session.prompt("请介绍一下当前项目", |text| print!("{text}")).await;
    let closed = session.disconnect().await;
    result?;
    closed?;
    Ok(saved)
}
```

所有入口都要求绝对程序路径和绝对工作目录，未知 ID 会返回 `None`。自定义 ACP 仍用 `stdio::AcpAgentConfig`。使用 `Launch::open_acp` 或 `open_codex` 可传入专用配置，其中的时限优先。需要宿主服务时用 `open_acp_with_services`。直接使用 `stdio::Connection` 时可在握手前通过 `ClientServices::dialect` 指定方言。

## Antigravity 的登录与额度

使用同一个操作系统账户、HOME 和经过核准的 `agy` 可执行文件。默认入口是 `agy acp`，由 CLI 复用本地登录状态。客户端不读取或搬运凭据，不切换 IDE 配置，也不在启动参数里指定认证目录。[官方 CLI 参考](https://antigravity.google/docs/cli/reference/)列出的默认配置文件是 `~/.gemini/antigravity-cli/settings.json`，它与登录凭据的存储机制分开。

- 在实际运行宿主的环境执行 `agy login --status`，退出码 0 表示已登录。需要登录时由用户执行 `agy login`，无浏览器环境可使用 `agy acp --login`。程序不会自动打开浏览器或重置登录。
- ACP 返回 `-32000` 时检查运行账户、HOME、凭据访问权限和握手中公布的认证方式。更换 HOME 的隔离测试可能需要重新认证。详见[官方 ACP 认证说明](https://antigravity.google/docs/ide/extensions/acp/)。
- 用 `agy usage --json` 查询各分组和时间窗口的额度。某一窗口为零不代表所有分组耗尽。成功建立会话只验证了启动与会话创建，无法证明特定模型可用。不要在日志中保存完整账户信息。

## 统一的多会话接口

桌面应用可用 `SessionGroup::start_turn` 动态启动不同会话，保留每次调用的 `TurnHandle`，并在本地执行器持续驱动对应 future。单会话有同名接口。先查阅[能力矩阵与执行契约](turnforge.md)和[双会话示例](../examples/turnforge.rs)。

新调用方使用 [runtime::SessionGroup](../src/adapters/runtime/group.rs)。启用 `runtimes` 后，可直接从 `adapters::runtime` 导入 [ACP v1 SDK 类型](https://docs.rs/agent-client-protocol/5.9.0/agent_client_protocol/v1/schema/)。一个组绑定同一个 CLI、账户和工作区。`Launch::sessions` 只校验路径和创建句柄，首次打开会话时才启动常驻进程。运行[双会话示例](../examples/sessions.rs)可验证新建和释放，不会提交模型提示。

```rust
use acp_client::{Error, adapters::runtime::*};
use std::path::Path;

async fn compare(agent: &'static Runtime, exe: &Path, cwd: &Path) -> Result<(), Error> {
    let mut group = Launch::new(agent, exe).sessions(cwd)?;
    group.on_update(|note| {
        // 按 note.session_id 分发 note.update，回调不要阻塞。
        let _ = (note.session_id, note.update);
    });
    let result = async {
        let a = group.new_session(NewSessionRequest::new(cwd)).await?.session_id;
        let b = group.new_session(NewSessionRequest::new(cwd)).await?.session_id;
        let [left, right] = group.prompt_many([
            PromptRequest::new(a, vec!["检查已有测试".into()]),
            PromptRequest::new(b, vec!["列出模块职责".into()]),
        ]).await?;
        println!("{:?} {:?}", left?.stop_reason, right?.stop_reason);
        Ok::<_, Error>(())
    }.await;
    let closed = group.disconnect().await;
    result.and(closed)
}
```

| 操作 | 标准 ACP | Codex App Server | Claude Code 和 Pi |
| --- | --- | --- | --- |
| `new_session` | `session/new` | `thread/start` | 每个会话启动一个原生进程 |
| `resume_session` | 仅调用已声明的 `session/resume` | `thread/resume` | 通过原生参数指定会话 UUID |
| `load_session` | 仅调用已声明的 `session/load` | 不支持 | 不支持 |
| `list_sessions` | 保留 SDK 结果和元数据 | 将 `thread/list` 转为 `SessionInfo` | 不支持 |
| `prompt` | `session/prompt` | `turn/start` | stream-json 或 JSONL RPC |
| `close_session` | 需要 `sessionCapabilities.close` | `thread/unsubscribe` | 不支持远端关闭 |
| `release` | 移除本地订阅 | 取消有效线程订阅 | 停止单个进程 |

- `agent_capabilities()` 对 ACP 返回原始握手能力，首次握手前返回 `None`。原生协议只映射可确认的能力。具体模型仍可能限制输入类型。选择恢复方式时分别检查 `session_capabilities.resume` 和 `load_session`。两种恢复都不会自行替换成新会话。
- `Launch::unarchive_session(cwd, UnarchiveSessionRequest::new(id))` 在独立连接上分页查找指定工作区内的归档记录，匹配后才取消归档，不新建或恢复会话。标准 ACP 需要声明列表和归档能力，保留请求和响应的 `_meta`。Codex 拒绝请求元数据，校验返回的线程 ID 和工作目录。超时、断线或回执不符时先重新查询实际结果。显式授权仍由宿主负责。
- `session_ids()` 列出本地绑定的会话。`list_sessions(ListSessionsRequest::new())` 分页查询工作区内持久化会话。已打开组会复用连接，首次打开前使用临时连接。Codex 支持分别列出活跃或已归档的记录。
- `prompt_many` 适合固定批次。每个元素仍是一次独立的 `session/prompt`，不增加协议方法。传入固定长度数组，结果按输入顺序返回。重复 ID、未知目标或请求格式错误会在发送前拒绝。连接故障可能影响整组，单轮错误保留在相应结果中。
- 对于旧的 prompt 和 prompt_many，先取得 `let cancel = group.cancellation();`，在另一个任务或通知回调中调用 `cancel.cancel(CancelNotification::new(id))?`。返回 `true` 表示信号已送达，仍需等待对应的 `PromptResponse`。没有正在运行的轮次时返回 `false`。Claude 和 Pi 中断后要释放原进程再严格恢复。
- `on_update` 统一接收 SDK 流式通知。`subscribe(&id)` 只观察单个会话的活动，`children(&id)` 查询已观察到的子智能体。共享组通过 `disconnect` 统一清理，不自动归档、删除或重发。
- 单会话和组都可显式注册 [`on_native_event`](turnforge.md#原生事件推送)，同步接收原生工具参数和结果、正文、任务状态以及 `start_turn` 终态。原生内容可能含敏感信息，按视图权限挑选字段。
- 需要审批和工具配置时，在首次打开前使用 `with_acp_services`、`with_codex_config` 或 `with_native_tools` 创建每个会话自己的回调。标准 ACP、Codex 和 Claude 的 MCP 描述只通过组的 SDK 请求传入，Pi 通过 `NativeTools::with_pi_mcp` 指定受信任配置。见[原生 MCP 接入](bindings.md#claude-和-pi-的具体边界)。额外目录、系统提示与初始配置项依赖 ACP 握手。原生协议拒绝无法映射的字段。
- ACP 的打开、列表、关闭和正常提问响应保留可用的 `_meta`。当前 SDK 的有序提问入口只接收内容块。提问和取消的请求级 `_meta` 会返回配置错误。原生协议也拒绝无法传递的请求元数据。

[统一入口测试](../tests/runtime_group.rs)在八个受控入口验证同一套 SDK 请求。更底层的接口见下文。

## 单个 ACP 进程管理多个会话

用 `Launch::connect_acp` 取得标准连接，保存首个 `opened().id` 后调用 `into_sessions()`。组内 `open` 复用工作区与握手，另行传入每个会话的权限、时限、MCP 描述和表单处理器。启用了宿主服务时，用 `open_with_services` 传入能力与握手相同的回调。认证与提供商配置只能在初始连接时指定。

[双会话示例](../examples/sessions.rs)创建两个真实会话，不发送模型提示。对端声明支持 `session/close` 时逐个关闭两者，随后等待进程退出。CLI 仍可能保存空会话记录。

```sh
cargo run --locked --features runtimes --example sessions -- agy /absolute/path/to/agy
cargo run --locked --features runtimes --example sessions -- opencode /absolute/path/to/opencode
```

已有两个远端 ID 时可以并发执行以下操作。每个会话同一时间只允许一轮，宿主应确保该版本 CLI 支持并发提问。实机验证范围见下表。

```rust
group.run_many([&first.id, &second.id], async |[a, b]| {
    let (left, right) = tokio::join!(
        a.prompt("分析现有测试", |_| {}),
        b.prompt("列出模块职责", |_| {}),
    );
    Ok((left?, right?))
}).await?;
```

同组共享账户、额度和进程权限，只适用于同一信任范围。需要不同身份、工作区或依赖无会话 ID 的厂商交互时，使用独立连接。单个会话用 `run(id, ...)`。调用 `release(id)` 仅移除本地订阅，远端关闭需先在 `run` 内调用 `chat.close()`。成功和失败路径都应等待 `group.disconnect().await`。

## Codex 原生多线程与子智能体

`Launch::connect_codex` 或 `codex::Conversation::open` 打开首个线程。记下 `opened().id`，再通过 `into_threads()?` 复用已完成初始化的 [App Server](https://developers.openai.com/codex/app-server/)。同组的工作区、用户身份、可执行程序和实验能力由首次连接决定。每个新线程都要提供自己的 `codex::Config`，包括相同的程序路径。模型、工具要求、审核回调和轮次时限按线程维护。

```sh
cargo run --locked --features runtimes --example sessions -- codex /absolute/path/to/codex
```

[示例](../examples/sessions.rs)只创建两个线程并取消订阅，无模型提示。用 `group.open(config, OpenMode::RestoreOnly(id))` 严格恢复，用 `run_many` 并发提交不同线程的操作。用 `group.release(id).await` 取消正常线程的订阅并移除本地记录，历史仍由 Codex 保存。结束时始终等待 `group.disconnect().await`。

收到取消信号时使用 `prompt_until` 并等待中断确认。直接丢弃进行中的提问会使该线程失效，无法确认远端是否停止。释放失效的线程只清理本地状态，其 ID 无法在同一个进程上重新绑定。共享模式下 MCP 检查失败会返回错误，宿主可在独立连接上严格恢复。客户端不会为了恢复一个线程而重启其他线程所在的进程。

`runtime::Session::children()` 与两种 `Conversation::children()` 返回当前父会话最近活动的至多 256 个子会话，按最后活动时间从早到晚排列。快照包含 ID、最后已知状态及无状态更新次数。订阅 `SessionEvent::Child` 可接收后续变化。OpenCode、Antigravity 使用根会话 ID 关联。Codex 仅在发起线程匹配且 `spawnAgent` 报告了接收线程时建立关系，后续等待或消息操作只更新已知子线程。子智能体的提示和回答不会进入父会话正文，状态不授予控制权。当前没有自动接管、完整子会话历史或跨重启的子会话索引。

## 使用 ACP 类型调用

以下片段在持有 `runtime::Session` 的异步函数中使用。[可执行示例](../examples/runtime.rs)另支持通过 `ACP_EXAMPLE_MODEL` 显式选择模型。

```rust
use acp_client::{adapters::runtime::{PromptRequest, SessionUpdate}, prompt::ContentBlock};

session.on_update(|notification| {
    if let SessionUpdate::AgentMessageChunk(chunk) = notification.update
        && let ContentBlock::Text(text) = chunk.content
    {
        print!("{}", text.text);
    }
});
let request = PromptRequest::new(session.opened().id.clone(), vec!["你好".into()]);
let reply = session.prompt_acp(request, std::future::pending()).await?;
println!("{:?}", reply.stop_reason);
```

- `prompt_acp` 校验会话 ID。请求级 `_meta` 暂不支持。使用 `on_update` 接收正文、工具进度及可用的计划、命令、配置和上下文更新。工具事件保留关联 ID、名称、类别和状态，省略原始参数与结果。该回调同步执行，可能包含敏感信息。只关心进度时使用 `subscribe()`，慢订阅者可检测丢失的事件。
- `Session::usage_snapshot()` 区分单轮、会话累计、区间未知、最近一次模型调用、上下文和费用。锁定的 schema 1.25.0 v1 将 `PromptResponse.usage` 注释为单轮，但 `Usage` 字段写跨轮累计。保留原响应，标准 ACP 只填 `unscoped`，不做加法。ACP `usage_update` 返回上下文和累计费用（包含原始单位）。Codex 在已知基线上取差额，恢复后的首次观测只能作为基线。改用 `SessionEvent::TokenUsageChanged` 提示刷新，不再把最近模型调用量发布为 ACP 上下文。Claude 读取结果 usage，费用 `total_cost_usd` 单列为区间未确认。Pi 只汇总用量完整的助手步骤。缓存及推理是分项，禁止重复相加。账户配额单独查询。
- `controls()` 显示当前可调用的操作。原生 CLI 仍可能拒绝。用 `model_ids()`、`model()`、`select_model()` 和 `set_thinking()` 管理模型。Pi 使用 `provider/model`，Claude 的思考预算用十进制 token 数，Codex 切换模型使用对端公布的默认强度。命令名通过 `command_names()` 获取。`wait_for_command_names(duration)` 可等待标准 ACP 的首份快照，不发送提示。超时返回 `None`，明确的空列表返回 `Some(vec![])`。等待中保留配置、模式和上下文用量，过滤历史文本。原生入口沿用 `command_names()` 及各自的控制请求时限。
- 统一入口保留 `acp_mut()` 和 `codex_mut()` 供高级操作使用。`Launch::list_sessions`、`fork`、`fork_at`、`rewind`、`archive`、`delete` 和 `close` 适用于支持相应操作的 ACP 与 Codex。ACP 使用实时游标，Codex 使用轮次 ID。回退只改变会话历史，外部操作仍然有效。回退后会清空本地 ACP 游标，等对端重新公布。
- Codex 的 `rewind_target(n)` 只读预览最近 `n` 轮中最早的轮次 ID，包含失败和中断的持久化轮次。`n` 从 1 开始，超出历史长度返回 `ResourceNotFound`。确认后调用 `rewind(&id)` 删除该轮及之后的历史。预览不会锁住历史，若其他客户端仍在写入，请先重新核对。
- Codex 的 `fork_at(id)` 包含指定轮次，`fork_before(id)` 排除该轮。后者按时间倒序分页查找上一轮，用 `lastTurnId` 创建分支。找不到目标时返回 `ResourceNotFound`，目标为首轮时返回 `MethodNotFound`。两种情况均不创建分支。

| 直连协议 | 一轮消息的完成条件 | 专用操作与限制 |
| --- | --- | --- |
| ACP v1 | `session/prompt` 回执 | 能力由握手与后续更新共同决定。可选功能包括配额、提供商、会话选项、游标和回退。部分功能仍处于官方实验阶段 |
| Codex App Server | 当前线程和轮次对应的 `turn/completed` | `turn/plan/updated` 转成 ACP 计划，默认优先级为中。支持轮中追加、压缩和历史查询。原生轮次 ID 见 `start_turn` 的 `execution.turn_id` 或旧 `prompt` 结果 |
| Claude Code | 当前会话的顶层 `result` | 优先采用流式文本，缺少增量时使用完整消息。限长、拒答和达到轮次上限分别映射。忽略子任务正文 |
| Pi RPC | `prompt` 被接受且收到 `agent_settled`，或命令已由 CLI 处理 | `agent_end` 可能早于重试。支持 `steer`、`compact` 和思考等级，按请求 ID 关联回执 |

`prompt_steerable` 在 Codex 和 Pi 上复用 `codex::steering()` 创建的单轮通道。压缩在 Pi 和 Codex 上走专用方法。Pi 和已声明 `compact` 命令的 Claude 可用 `compact_with_instructions("保留尚未通过的测试")` 指定摘要重点。Claude 通过 `/compact` 提交指令，其他不支持自定义指令的入口返回 `MethodNotFound`。Pi 的手动压缩通过 `on_update` 发送同一 ID 的 ACP `CompactionUpdate`，先报告进行中，再报告完成或失败。成功时只在返回非空且未超出文本限额的摘要时填入 `summary`。摘要可能含对话内容，请按会话权限展示。超时或断线无法确认远端结果，不自动重试。OpenCode、Antigravity 和 Claude 仅当命令目录包含 `compact` 时提交 `/compact`，命令正常结束无法证明压缩质量。

## 当前连接的认证和额度

用 `Session::auth_status(AuthStatusRequest::new())` 和 `Session::quota_status(QuotaStatusRequest::new())` 主动查询。共享会话组在请求前传入已绑定的 `&SessionId`，例如 `group.quota_status(&id, QuotaStatusRequest::new()).await?`。两种入口都复用当前连接，不自动登录。配额查询可能访问提供商。

- 标准 ACP 要求握手声明相应能力，保留官方结构及 `_meta`。查询结果与最近一次推送分开保存。响应可能包含账户隐私。
- Codex 将 `account/read` 的账户存在性映射为认证状态，不刷新凭据，不返回邮箱。没有账户且不要求 OpenAI 登录时，其他提供商的认证状态为 `Unknown`。不接受请求级 `_meta`。
- Codex 查询所选线程的 `account/rateLimits/read`。优先读取按 ID 列出的配额池，缺失时使用兼容视图，避免重复计入。主次窗口分别保留已用百分比、ISO 8601 时长和 RFC 3339 重置时间，未报告的数值保持未知。达到消费控制上限时标记不可用。单个窗口的百分比不决定整个账户的可用性。
- Claude 和 Pi 暂无这两个统一查询，返回 `MethodNotFound`。上述映射用受控进程测试，未访问付费账户。

## 方言与宿主能力

- [协议核对表](protocol-matrix.md)列出当前 SDK 的请求与通知。`ClientServices::on_notice` 显式声明标准会话提示能力，在活动轮次交付非阻塞回调。提示不会进入助手正文。
- `Conversation::auth_snapshot()` 和 `quota_snapshot()` 读取本连接收到的最新整份推送，尚未收到时返回 `None`。`AccountChanged` 和 `RateLimitsChanged` 只提示变化。重复快照不重复通知，空配额快照会替换旧值。只有驱动连接时才能接收新消息。已接受的 URL 交互完成后可通过 `SessionEvent::ElicitationComplete` 取得 ID。

- OpenCode 握手请求子会话通知，解析重试、压缩和命令退出码。实时的 `opencode/compaction` 标记同时产生 `SessionEvent::Notice` 和标准 `CompactionUpdate`。同一轮内开始与完成或失败共用本地生成的 ID，后续压缩另用新 ID。不会把进度文本、私有错误或未确认的摘要混入回复。Antigravity 支持配额、认证、子会话状态和交互警告。子会话只发布状态或活动提示，正文不并入主会话。
- Cursor 的 `cursor/ask_question` 交给 `ClientServices::cursor_questions` 处理。`cursor/create_plan` 使用独立的 `ClientServices::cursor_plan` 审批回调，即使启用自动工具权限也要求宿主明确同意。校验问题和选项的唯一性、多选限制及答案归属。缺少回调时取消。Cursor 和 Antigravity 包装成权限请求的提问也不会自动批准。Copilot 解析 `shell_exit`，DeepSeek 区分常见的认证错误。
- `ClientServices` 默认关闭文件与终端服务。可分别注册读写回调。终端的创建、输出、终止、等待和释放必须一起提供。宿主负责验证路径、终端归属、授权、输出限额和断开清理。回调仅在活动轮次运行。测试使用内存数据。
- `with_provider` 和 `disable_provider` 代表一次明确的提供商操作，在同一连接打开会话前校验目录和协议。后一次设置覆盖前一次。禁用必需提供商会被拒绝。提供商请求可能含敏感请求头，宿主应审核目标并避免记录。

## 不发提示词的能力检查

[capabilities 示例](../examples/capabilities.rs)接收运行时 ID 和可信 CLI 的绝对路径。默认只对标准 ACP 执行 `stdio::probe`，把 initialize 的结果交给 `Runtime::negotiated_capabilities`，随后结束探测连接。握手声明支持某项功能时，`declared` 为 Yes，当前会话的 `available` 仍为 Unknown。不要把一次探测的结果用于其他用户、版本或连接。

```sh
cargo run --locked --features runtimes --example capabilities -- opencode /absolute/path/to/opencode
cargo run --locked --features runtimes --example capabilities -- codex-native /absolute/path/to/codex --open
```

`--open` 在当前目录创建新会话，读取可用目录，然后断连。Codex、Claude 和 Pi 需要此参数。CLI 可能写入会话记录、读取本地配置或访问提供商。示例只打印目录数量和能力状态。目录请求失败会单独报告，不能只靠退出码判断每个功能可用。

这次 Linux 检查的结果如下。除 Antigravity 沿用当前用户的 HOME 外，各 CLI 使用临时 HOME。所有检查都使用临时工作目录，未发起登录、额度查询或模型提问。

| 入口 | 实测范围 |
| --- | --- |
| Codex 0.178.0、Claude Code 2.1.346、Pi 1.8.0 | 建会话、读取目录并断连。分别返回 15、5、0 个模型。Claude 和 Pi 分别返回 44、0 个命令。数量仅反映测试时的配置。 |
| OpenCode 2.5.1、Copilot 1.0.114、Antigravity 1.6.1 | 仅握手。三者都声明支持 load 和图片，未验证登录、具体模型或额度。 |
| Cursor、DeepSeek | 当前环境未找到 `agent` 和 `dsh`，仅运行仓库内的受控测试。 |

## 支持矩阵

“受控测试”使用仓库内的脚本化进程验证启动配置、消息往返和恢复。“新建”表示在 Linux 上启动实际程序并打开了会话。“多轮恢复”还用本地模拟模型检查了前两轮输出及重启后的第三轮历史。本轮联调使用临时 HOME、临时工作目录和隔离配置。需要认证表示建会话未完成。未验证真实付费账户、厂商配额或所有版本。

| ID | CLI 命令 | 本次验证 |
| --- | --- | --- |
| `codex-native` | `codex app-server --listen stdio://` | 0.178.0 同一进程新建两个线程，连接本地模拟 Responses 服务并发提问，核对各自回复后确认取消订阅，既有多轮记录见[迁移清单](migration.md) |
| `claude-native` | `claude` 的双向 stream-json | 真实 CLI 连接本地模拟模型，重启后第三轮保留前两轮历史 |
| `copilot` | [`copilot --acp --stdio`](https://docs.github.com/en/copilot/reference/copilot-cli-reference/acp-server) | 本机 1.0.114 返回需要认证，另有受控测试 |
| `opencode` | `opencode acp` | 2.5.1 同一连接新建两个会话并确认关闭，既有多轮记录见[迁移清单](migration.md) |
| `cursor-cli` | [`agent acp`](https://forum.cursor.com/t/cursor-is-now-available-in-jetbrains-ides/153584) | 受控测试，本机未找到独立 CLI |
| `deepseek` | `dsh --profile acp` | 新建，0.2.2-rc.5，占位密钥 |
| `antigravity-cli` | `agy acp` | 1.6.1 当前用户登录有效，同一连接新建两个会话并确认关闭。空白 HOME 需要认证 |
| `pi-native` | `pi --mode rpc` | 真实 CLI 1.8.0 连接本地模拟模型，重启后第三轮保留前两轮历史 |

短名 `codex`、`claude`、`pi`、`agy`、`cursor` 分别指向 `codex-native`、`claude-native`、`pi-native`、`antigravity-cli`、`cursor-cli`。`codex-app-server` 和 `claude-stream-json` 也可用。`agy` 始终使用官方 `agy acp`。从旧版迁移时，请同时更换 `claude`、`agy` 的可执行路径，重新核对会话归属，避免将旧协议的 ID 传给新入口。

OpenCode V1 和 V2 共用 `opencode`。旧配置中的 `opencode-v2` 请改为 `opencode`，保留原可执行文件路径。实际版本由路径决定，功能以 ACP 握手和会话响应为准。跨大版本切换前参见[官方迁移说明](https://opencode.ai/docs/migrate-v1/)。

## Claude 分支

用 `Launch::fork_claude(cwd, parent_id, tools)` 从宿主已核准的父会话完整 UUID 启动独立子会话。它直接调用 [Claude Code 的分支参数](https://code.claude.com/docs/en/cli-reference) `--resume <parent> --fork-session --session-id <new>`。工具权限由宿主重新指定。分支返回正在运行的 `Session`，首轮成功前不要把新 ID 当作可恢复的持久记录。原会话无需切换，`Session::fork()` 仍只适用于能立即返回持久分支 ID 的入口。

```sh
printf '在分支里继续\n' | ACP_FORK_FROM_ID="<父会话 UUID>" cargo run --locked --features runtimes --example runtime -- claude /absolute/path/to/claude
```

`ACP_FORK_FROM_ID` 与 `ACP_RESTORE_ID` 只用于示例且互斥。Claude Code 2.1.346 在隔离目录和本地模拟模型下验证了父历史继承、分支与父会话分别恢复，以及子会话新增内容不进入父会话。该版本拒绝 TS 使用的 `fork_session` 控制请求，未发送提示就退出的子会话没有保存。

### 排队和轮中追加

Claude Code 2.1.346 在首轮执行中又收到一条带 UUID 的 `user` 时，会先发出 `queued`，首轮结束后执行下一轮。这次得到两个独立结果。多条消息同时排队时，行为有区别。

[队列实测](cli-validation.md)在 A 执行时依次发送 B、C、D。三条都收到 `command_lifecycle` 的 `queued`，由 `command_uuid` 关联。用 `cancel_async_message` 指定 C 的 `message_uuid`，收到 `cancelled: true` 及 C 的 `cancelled` 事件。A 完成后，B、D 各自有 `started` 和 `completed`，但只触发一次合并推理，唯一的后续 `result.user_message_uuid` 指向 D。C 没有进入模型请求。

这是原生协议测试。客户端保持 `controls().steer` 关闭，`prompt_steerable` 在发送前返回 `MethodNotFound`。如需逐消息结算，由宿主保存待发输入，等待当前轮结束后逐条发起。

## Claude 文件检查点

在 `Launch::open_native` 或 `Launch::fork_claude` 中传入 `NativeTools::default().with_claude_file_checkpointing()` 可为该子进程启用[文件检查点](https://code.claude.com/docs/en/agent-sdk/file-checkpointing)。此开关本身不授予工具权限。启用后 CLI 可能在本地存储文件备份。只有经宿主明确授权的工作区才应启用。

1. 提问成功后用 `session.file_checkpoint()` 保存这一轮的句柄。它代表用户发出消息前的文件状态，需在下一轮前取出。缺少匹配的用户消息 UUID 时返回 `None`。服务端能否恢复还需查询。
2. `session.preview_file_rewind(&checkpoint).await?` 只做预览。检查 `can_rewind`、`files_changed` 和增删行数。路径应视为敏感信息。宿主需要核对工作区、账户和会话归属。
3. 经明确批准后才调用 `session.rewind_files(&checkpoint).await?`。操作可能覆盖或删除文件，检查 `can_rewind` 和 `skipped_links` 后再报告结果。超时或断线时先核查磁盘状态。此操作保留会话历史，无法保证撤销终端命令或其他外部副作用。通用 `rewind` 不触发文件恢复。

Claude Code 2.1.346 在临时目录和回环模型下通过 Rust 客户端调用 `Write` 创建一个文件。预览列出该文件且保留其内容，执行恢复后该文件消失。回归用例覆盖最终响应之后的 `command_lifecycle` 通知、消息 ID 不符和跨会话拒绝。

## 会话与限制

本文的支持范围以当前适配器为准。Claude 和 Pi 的原生能力、进程选择与工具授权边界见[绑定规范](bindings.md#claude-和-pi-的具体边界)。

- 持久化 ID 时绑定用户、工作目录、运行时和配置。恢复时选 `OpenMode::RestoreOnly`。Claude 和 Pi 只接受完整 UUID。Claude CLI 用 `--session-id` / `--resume` 指定 ID，初始化回复可能不带 ID，后续校验消息和最终结果。Pi 通过 `get_state` 检查实际 ID。
- Claude 和 Pi 支持串行文本与 Base64 图片，模型需支持图片。Pi 要求非空文本在所有图片之前。音频、资源链接和内嵌资源在这两个协议上会明确报错。默认关闭工具，Claude 限制 MCP，Pi 禁用扩展、MCP 和项目本地授权。通过 `Launch::open_native` 和 `NativeTools::new` 显式列出允许 CLI 使用的内置工具。Claude 的 `with_claude_reviewer` 只处理 CLI 实际发来的 `can_use_tool`，不修改原始参数。CLI 自身策略可能直接放行。Pi 只能配置工具清单，不能逐次审批。此配置不提供操作系统级隔离。Pi 需要支持 `prompt` 的 `disposition` 和 `agent_settled`，避免把自动重试前的 `agent_end` 当作最终完成。
- Claude 和 Pi 发送前取消返回 `Cancelled`。写入完整请求后，Claude 发 `interrupt`，Pi 发 `abort`。控制回执和最终停止事件均确认时返回 `Cancelled`，否则返回 `CancelUnconfirmed`。发送后取消均丢弃该进程。`prompt_acp` 将明确取消转成 `StopReason::Cancelled`。超时、超限、断线和协议错误都会丢弃进程，调用方应核对远端结果，不能自动重发。标准 ACP 和 Codex 保留原先的协作取消行为。
- CLI 的安装、版本选择和登录由宿主负责。切换 CLI 版本时，请使用指定版本的绝对路径。

## 离线回归

```sh
cargo test --locked --all-features --test runtimes
```
