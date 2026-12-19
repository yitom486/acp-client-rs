# 架构决策 001 · 谁负责打开会话

同一份会话策略可用于宿主管理的连接，也可用于由官方 SDK 启动的本地 Agent。

## 边界选择

比较过两条路径。直接围绕 AgentPools 的 worker 实现客户端可复用现成的进程和租约，但普通对话也会依赖池的生命周期。特别是现有 `agentpools-codex` 的默认临时会话会在关闭时删除线程，长期会话需要独立策略。

当前选择一个独立 crate，按六边形架构在模块间划分职责。宿主可直接使用客户端，也可在接入模块中同时依赖 AgentPools、TurnForge 与选定的客户端。这两个项目的核心无需依赖本库。本库也不依赖它们。具体替换位置和会话归属见[绑定规范](bindings.md)。只有出现独立发布需求时才拆 crate。

```mermaid
flowchart TD
    H["Rust 宿主或宿主提供的 AgentPools 适配器"] --> U["open_session"]
    H --> C["stdio · with_session"]
    C --> U
    C --> A
    U --> D["OpenMode · Capabilities · Error"]
    U --> P["SessionBackend"]
    P --> D
    A["AcpV1"] -. 实现 .-> P
    A --> S["官方 Rust SDK v1"]
    H --> N["codex · with_session"]
    N --> U
    N --> B["Codex Backend"]
    B -. 实现 .-> P
    B --> W["Codex App Server · stdio"]
```

图中箭头表示代码依赖。运行时由宿主注入适配器。

| 模块 | 唯一职责 | 依赖约束 |
| --- | --- | --- |
| [domain](../src/domain.rs) | 意图、能力、结果与错误 | 与具体协议和宿主无关 |
| [application](../src/application.rs) | 输入校验、按能力选择操作、停止条件 | 仅依赖领域和端口 |
| [ports](../src/ports.rs) | 一次调用对应一次请求，返回有效会话 ID | 端口不承担重试和调度 |
| [adapters](../src/adapters/acp_v1.rs) | 将官方协议请求、能力和错误映射到端口 | SDK 类型留在适配器边界 |
| [stdio](../src/adapters/stdio/mod.rs) | 装配进程连接与会话，设置握手和对话期限 | 仅启用 `stdio` 时编译 |
| [turn](../src/adapters/stdio/turn.rs) | 按顺序处理一轮消息和取消确认 | 同一会话一次只允许一轮 |
| [装配示例](../examples/in_process.rs) | 选择连接、设置期限、结束连接 | 只使用公开入口 |

## 状态归属

- 宿主持有连接作用域、工作区授权和操作期限。绝对路径校验只检查形式，宿主仍需检查真实路径和访问权限。示例为整个交互设定五秒期限，核心库没有自行启动常驻任务。
- 每个 `AcpV1` 持有一个已握手的连接句柄及其恢复能力。重连需要重新握手。没有全局当前会话或全局可变运行时注册表。
- 单次 `open_session` 借用一个可变后端。已有 ID 只能通过明确选择的恢复策略使用。官方 ACP v1 的恢复响应不携带新 ID，成功时沿用请求 ID。会显式返回 ID 的其他适配器必须回传实际值供应用层核对。
- Agent 持有原生会话与上下文。AgentPools 管理并发、租约、工作进程复用。TurnForge 管理持久化进度、记忆范围和审批决策。客户端在当前连接内执行宿主配置的权限策略。应用继续持有业务数据。

### 上层统一的会话组

[统一入口](../src/adapters/runtime/group.rs)使用官方 SDK 的请求、响应、通知与能力结构。标准 ACP 保留协商结果。Codex、Claude 和 Pi 在 crate 内将各自的协议转换为相同的类型。组绑定一个可执行程序和工作区，标准 ACP 和 Codex 复用现有传输，Claude 和 Pi 由组持有独立进程。

[动态运行](../src/adapters/runtime/dynamic.rs)用 `SessionGroup::start_turn` 临时移出一个会话，归还时由下一次可变访问收回。每轮有独立的控制通道和执行快照。调用者驱动本地 future，组内同一 ACP 或 Codex 进程共用连接驱动器。若运行时丢弃 future，已尝试发送且无终态的请求保留为未知，连接也可能失效。详见[执行契约](turnforge.md)。

[固定批次并发提问](../src/adapters/runtime/group_turns.rs)先校验目标，再按会话分别构造提问和取消信号。不同 ID 可以并发执行，输出携带真实会话 ID，结果按输入顺序返回。取消句柄只在本组当前轮次内有效，轮次结束或任务被丢弃后清理登记。批量调度、进程回收与子智能体快照属于本地接口。

### 共享 ACP 进程

[SessionGroup](../src/adapters/stdio/group.rs) 由已握手的 `Connection` 显式转换而来。它保留原会话和同一个 SDK 驱动。新会话共享连接与握手结果，分别持有流、配置快照、权限记忆、工具监视器、回调与时限。使用 `run_many` 同时借用不同会话，按参数顺序交给宿主。共享进程没有提供操作系统级隔离。

- 账户和额度按连接保存，只广播变化信号。URL 交互在询问前预留 ID，确认回复后才接受完成通知，只向发起会话投递。组内禁用无法定位会话的厂商审批请求，子会话扩展按根 ID 分发。
- 已绑定 ID 不重复恢复。对端返回重复 ID、打开超时或宿主中途放弃打开操作时，整组停止复用，应调用 `disconnect`。明确的恢复拒绝不会影响其他会话。创建请求和提示均不自动重发。
- 已确认的取消只影响对应轮次。中途放弃提问后，该路由失效，释放后仍禁止在原连接上重新绑定该 ID。协议关闭成功后可释放本地订阅并严格恢复。共享进程退出时所有路由同时失效。

[多会话回归](../tests/stdio/group.rs)覆盖权限隔离、交错输出、子会话事件、退出和释放。[实机示例](../examples/sessions.rs)只新建和关闭会话。

### 跨任务持有连接

标准 ACP 的 [Connection](../src/adapters/stdio/connection.rs) 保存单个会话及 SDK 连接任务。握手、`run` 和断开时由调用者推进，闲置期间不会额外启动轮询线程。需要持续消费事件时，宿主应在 `run` 中驱动会话。原生 Codex 的 `Conversation::open` 直接持有 App Server 管道。两种适配器的 `with_session` 共用各自的打开与断开实现。

宿主独占句柄，按会话归属和远端 ID 决定是否复用。切换认证身份、工作区或连接配置时要等待断开再开启新连接。标准 ACP 收到终止确认后才能继续下一轮，断线、取消未确认或中途丢弃提问会使当前路由失效。SDK 在 EOF 时可能为未决请求合成内部错误，客户端结合输入是否已关闭来区分断线和活跃连接返回的 RPC 错误。

## 失败与扩展

恢复只对已声明的能力发请求，顺序为 resume、load。任何步骤遇到认证、取消、未知错误立即结束，避免将连接异常误判为会话丢失。无可用恢复方法且调用者明确允许时，才执行一次 new。错误对外只返回分类或数字码，避免泄露远端原始消息。

## 架构决策 002 · 标准 ACP 文本对话

`with_session` 让官方 SDK 的 `AcpAgent` 管理子进程和管道。宿主拿到临时可变借用，在一个连接上串行提交多轮。正常返回时 SDK 关闭标准输入，等待退出，必要时终止进程。直接丢弃连接时 SDK 触发强制终止。Unix 按进程组处理，Windows 只依赖直接子进程清理。宿主负责选择可信命令和隔离环境。

1. `AcpV1` 通过 SDK 注册会话路由，再等待打开结果。`session/load` 响应之前排队的历史在发送新提问前被消费。每轮按 SDK 的事件顺序只输出当前会话的助手文本。其他通知不向文本回调转发。历史回放和取消收尾时的权限请求回复 `Cancelled`，只有活跃提问可以调用宿主策略。
2. `Limits` 默认给握手和打开会话共 30 秒，每轮 300 秒，累计助手文本上限 4 MiB，按 UTF-8 字节计。超出预算的整个文本块不交付。此限制不涵盖 SDK 内部消息队列、历史大小或进程内存。宿主回调自身的总时长由宿主控制。
3. 发送前取消或过期时不发提问。发送后取消、超时或输出超限时发送一次 `session/cancel`，最多再等 2 秒，期间丢弃迟到文本。收到 `cancelled` 停止原因或请求取消错误后才复用。未能确认时返回 `CancelUnconfirmed`，应立即退出连接作用域。直接丢弃未完成的提问只尝试发送取消，不能确认停止，因此禁止继续使用该会话。
4. 宿主需保存 `opened().id`。断线后显式建立新连接并使用 `RestoreOnly`。已输出的部分文本可能对应一次未完成的操作，客户端不会自动重发提问，也不保证远端副作用只发生一次。

标准 ACP 使用[官方 SDK](https://agentclientprotocol.com/libraries/rust)。宿主审批策略、MCP 接入和原生厂商协议分开实现。现有 `acp-engine` 是 TS 项目的宿主协议，与标准 ACP v1 的线协议分开验证。

## 架构决策 003 · MCP 与宿主交互

- [MCP 配置](../src/adapters/mcp.rs)复用官方 SDK 描述。每次握手核对 HTTP 和 SSE 能力，再校验服务名、命令、环境变量、地址和请求头。不支持的传输返回 `UnsupportedMcp`，无效配置返回 `InvalidMcp`。宿主负责批准执行路径、工作区和远程目标。标准 ACP 的会话打开成功不能证明某个工具可用。依赖具体工具的任务仍需由宿主或 Agent 确认工具发现和调用结果。
- [授权策略](../src/adapters/stdio/permissions.rs)只在 SDK 路由到本会话时运行。针对指定 MCP 工具的信任规则只匹配结构化 `toolCall.name`，识别 `mcp_服务_工具` 和 `mcp__服务__工具`。有多个可能的服务名时不按规则放行。工具名由 Agent 报告，不能独立证明调用来源。启用 Auto 会放行其他符合条件的工具，白名单无法限制 Auto。
- [逐次工具授权](../scripts/approvals.rs)由宿主按自己的身份绑定查询。TurnForge 在 SQLite 中按会话和精确工具保存明确设置的规则。标准 ACP 在解析出唯一服务与工具后，先询问该回调，结果不写入会话记忆。Codex 仍需服务端发起审批。客户端不根据工具名推断用户或授予新的长期权限。
- 自动批准必须有唯一的一次性允许选项。出现风险提示、未知扩展或字段丢失时交给宿主。选项 ID 缺失或重复时取消。人工选择只接受本次选项中的 ID。会话记忆键为去掉 `toolCallId` 后的请求，要求工具名和输入均存在。单键上限 4096 字节，最多 128 条。请求内容可能敏感，记忆只保存在当前连接中。
- [宿主回调](../src/adapters/stdio/host.rs)异步等待人工决定，受本轮期限和取消信号约束。两轮之间调用 `set_permissions` 时，先用当前服务清单验证新规则，再整体替换策略和授权记忆。外部 CLI 自己的沙箱、认证和审批设置仍然有效。
- 会话级 `elicitation/create` 的表单和 URL 回调独立声明。认证阶段不处理。两个适配器都先检查原始请求，混合 URL 和表单的请求直接取消。[URL 回调](../src/adapters/elicitation.rs)只交付经解析的 HTTPS 地址和来源信息，ACP 不提供服务名。客户端不打开地址。标准 ACP 只跟踪通过宿主同意且已成功回复的请求。每个连接最多同时保留 128 个待完成 ID，单个 ID 最长 1024 字节。重复、未授权或未登记的完成通知不会触发事件。

## 架构决策 004 · 原生 Codex App Server

[Codex 适配器](../src/adapters/codex/mod.rs)使用[官方 App Server 协议](https://developers.openai.com/codex/app-server/)。协议字段对照 Codex CLI 0.178.0 的 `codex app-server generate-json-schema` 输出。共享 `open_session`、`Limits` 和 MCP 配置校验。原生请求、审批和事件仅在适配器中处理。调用方只需一个 Codex 可执行程序。

1. 连接通过 `initialize` 和 `initialized` 握手。新建显式发送 `ephemeral=false`，恢复按指定 ID 调用 `thread/resume` 并设置 `excludeTurns=true`。会话打开时检查实际 ID、模型、审批策略和沙箱类型。未知 RPC 错误不会触发重建或重发。宿主负责授权目录、可信程序和 CLI 配置。
2. [传输层](../src/adapters/codex/wire.rs)使用 Tokio 和 process-wrap 管理进程、管道和退出期限。Unix 使用独立进程组，Windows 使用 Job Object。每条消息上限 8 MiB。正常关闭输入后最多等两秒，超时终止并再等两秒。独占连接直接丢弃进行中的提问会终止进程，原生线程保留。错误分类只携带状态或 RPC 数字码。
3. [轮次处理](../src/adapters/codex/turn.rs)只接受匹配线程与轮次的消息。`turn/start` 响应之前可暂存最多 256 条相关通知，合计不超过 8 MiB。助手文本按 item 合并增量和完整消息，过滤推理内容与其他轮次。超时、取消、输出超限时等待 `turn/interrupt` 回执和对应 `turn/completed` 的 `interrupted` 终态。无法确认时连接失效。
4. 命令和文件变更由宿主逐次决定。额外权限请求只返回空授权，用户提问和 MCP 表单不会自动生成答案。免询问、工作区权限和 MCP 精确授权分别配置。标准 ACP 会话的授权记忆不会传入原生 Codex。MCP 服务注册不代表实际工具调用成功。
5. `thread/revert` 只接受宿主明确给出的轮次 ID，要求持久化分页线程。原生撤销会改变会话历史，不能撤销工具产生的文件或外部副作用。客户端退出不会自动调用撤销、归档或删除。

### 同一 App Server 的线程隔离

[ThreadGroup](../src/adapters/codex/group.rs) 为每个线程分配一个有界收件队列，复用一条标准输入输出管道。连接级请求 ID 由所有线程共享一个递增序列。客户端响应按未决请求 ID 关联，服务端请求和通知按 `threadId` 分发，再由轮次处理器检查 `turnId`。账户变化信号只向各监听者投递一次。未知线程的审批默认拒绝。重复的未决服务端请求 ID、无法匹配的响应或管道断开会使共享连接失效。

每个线程独立维护模型目录、权限回调、用量、MCP 要求和子智能体快照。单个线程不能自行替换共享进程。宿主只在操作期间驱动传输，断开时统一清理。相关测试见[线程回归](../tests/codex/group.rs)。

## 架构决策 005 · Codex 的用户输入、工具事件和历史分页

[服务端请求](../src/adapters/codex/requests.rs)与文本、工具通知共用同一轮读取循环。等待用户的 Future 在循环内轮询，同时仍可接收其他请求和通知。单轮最多同时保留 32 个请求，重复的活动请求 ID 会终止连接。收到本线程的 `serverRequest/resolved` 后立即释放对应回调。取消、超时或本轮结束会清空其余回调。等待输入计入本轮时限，宿主需要支持回调中途被取消。

提问必须匹配当前线程和轮次。校验题目 ID、选项标签及回传答案，未知 ID 或无效选项导致整组答案被丢弃。MCP 交互需要匹配当前线程，若提供轮次 ID 也必须匹配。URL 请求还要求服务在配置清单中。基础 `openaiForm` 只接受能无损映射的对象结构。可选 [structured-forms](../src/adapters/codex/structured.rs) 使用禁用文件与网络解析的 jsonschema 校验明确支持的嵌套结构，要求服务已登记。宿主只能为 `openaiForm` 注册一种处理方式，防止回调被静默覆盖。每轮 `turn/start` 携带当前 `approvalPolicy`，`set_approval_policy` 同时更新本地审批逻辑。

[共享表单校验](../src/adapters/forms.rs)检查必填项、字段名、类型、Unicode 标量数、枚举、单选、数值上下界、多选项值和数量。字符串模式使用 Rust regex，编译大小限制为 1 MiB。模式无效或超限时取消提交。格式提示和业务约束由宿主执行。命令审批策略不会生成答案。协作模式覆盖仅在宿主指定时启用，并带上当前模型和配置的推理强度。

[工具事件](../src/adapters/codex/events.rs)只传递当前轮次的活动。工具快照不包含原始命令、参数、结果或文件补丁。进度与输出增量可能包含敏感信息，宿主显式订阅后应控制展示和保存范围。

[历史读取器](../src/adapters/codex/history.rs)使用 `thread/turns/list` 与 `thread/items/list`。每次请求一页，沿用建立连接的单次时限。读取器借用当前会话，避免游标跨线程或与撤销操作交错。重复游标、异常响应和归属冲突会终止读取。默认遇到不支持分页的旧线程直接报告错误。显式调用 `with_legacy_fallback()` 后，只有第一页返回方法不存在或明确的旧线程分页限制时，才会用一次 `thread/read` 加 `includeTurns: true` 读取完整快照。单帧上限仍然有效，页大小只限制本地切片。兼容嵌套 `thread.turns` 和顶层 `turns`，后者若没有线程标识，只能依赖请求关联。后续页失败、普通参数错误、超时和取消均不会重读。此选项不改变分支和撤销行为。历史只返回用户文本、助手回答和工具元数据。经过过滤的页面可能为空，只有 `None` 表示遍历完成。调用方完成读取后释放读取器，再开始新一轮。

## 架构决策 006 · 在单个 crate 中直连 CLI

新增智能体时，优先复用 CLI 自带的 ACP。如果 CLI 只提供厂商协议，则在本 crate 内实现协议适配。没有可直接调用的接口时，暂不收录。禁止通过额外的代理程序或 SDK 辅助进程做协议转换。

[目录](../src/adapters/runtime/catalog.rs)同时登记 ID、别名、可执行程序提示、ACP 参数和方言。[Launch](../src/adapters/runtime/session.rs) 接收宿主核准的路径，按协议装配连接。同一个 crate 管理所有协议。五个 CLI 内置 ACP 入口复用 stdio，Codex 保留 App Server 和轮次 ID。Claude 和 Pi 实现同一个会话打开端口，共用 `open_session` 的输入校验与恢复策略。协议选择留在适配器内，领域层不依赖厂商。

[原生传输](../src/adapters/jsonl.rs)只负责受监督的进程、逐行 JSON 和帧大小限制。Codex 独立校验 RPC 关联，Claude 校验会话并合并流式消息，Pi 校验请求 ID 和运行结束事件。通用入口保留不同协议的完成结果。选择 `prompt_acp` 时将三种原生协议映射成 SDK 的 `PromptResponse`，通过 `on_update` 交付 `SessionNotification`。详细协议规则见[运行时矩阵](runtimes.md)。

[客户端服务](../src/adapters/stdio/services.rs)在握手前绑定到单个连接。文件与终端由调用方显式注册，库内没有默认读写文件或执行命令的宿主实现。[扩展路由](../src/adapters/stdio/extensions.rs)仅在独占连接上将无会话 ID 的 Cursor 提问绑定到当前活动轮次，并按根会话 ID 筛选子会话消息。轮次结束后接收端销毁。恢复历史和取消收尾不触发人工回调。

### 方言放在哪里

[内置目录](../src/adapters/runtime/catalog.rs)在注册时为每个原生 ACP 入口选定方言。新 CLI 完全遵循标准时可选 `Dialect::Standard`，没有额外规则就无需新文件。Codex、Claude 和 Pi 走各自的原生协议，目录中的 `dialect` 为 `None`。

[方言规则](../src/adapters/stdio/dialect.rs)负责识别厂商特有的方法名、握手元数据、提示和退出码。[扩展路由](../src/adapters/stdio/extensions.rs)负责将请求交给当前会话并校验宿主答案。两处复用同一套方法名判断。标准通知单独由[连接通知处理器](../src/adapters/stdio/notifications.rs)维护。这样同一段普通正文不会因为另一家 CLI 使用它表示计费提示而被误过滤。只有某家 CLI 的规则复杂到需要独立维护时，才考虑在 stdio 内按厂商拆文件。
