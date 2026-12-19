# 架构决策 001 · 谁负责打开会话

同一份会话策略可用于宿主管理的连接，也可用于由官方 SDK 启动的本地 Agent。

## 边界选择

比较过两条路径。直接围绕 AgentPools 的 worker 实现客户端可复用现成的进程和租约，但普通对话也会依赖池的生命周期。特别是现有 `agentpools-codex` 的默认临时会话会在关闭时删除线程，长期会话需要独立策略。

当前选择一个独立 crate，按六边形架构在模块间划分职责。宿主可以直接使用客户端，或由 AgentPools 调用它。未来共用协议能力时，依赖方向保持为 AgentPools → ACP Client，避免循环依赖。只有出现独立发布需求时才拆 crate。

```mermaid
flowchart TD
    H["Rust 宿主或未来的 AgentPools 适配器"] --> U["open_session"]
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
- 自动批准必须有唯一的一次性允许选项。出现风险提示、未知扩展或字段丢失时交给宿主。选项 ID 缺失或重复时取消。人工选择只接受本次选项中的 ID。会话记忆键为去掉 `toolCallId` 后的请求，要求工具名和输入均存在。单键上限 4096 字节，最多 128 条。请求内容可能敏感，记忆只保存在当前连接中。
- [宿主回调](../src/adapters/stdio/host.rs)异步等待人工决定，受本轮期限和取消信号约束。`elicitation/create` 中的会话表单单独处理。仅向 Agent 交付用户提交的字段，检查必填项、字段名和基本类型。枚举、正则和数值范围由宿主校验。当前不声明 URL 和认证阶段的表单处理能力。外部 CLI 自己的沙箱、认证和审批设置仍然有效。

## 架构决策 004 · 原生 Codex App Server

[Codex 适配器](../src/adapters/codex/mod.rs)使用[官方 App Server 协议](https://developers.openai.com/codex/app-server/)。协议字段对照 Codex CLI 0.178.0 的 `codex app-server generate-json-schema` 输出。共享 `open_session`、`Limits` 和 MCP 配置校验。原生请求、审批和事件仅在适配器中处理。调用方只需一个 Codex 可执行程序。

1. 连接通过 `initialize` 和 `initialized` 握手。新建显式发送 `ephemeral=false`，恢复按指定 ID 调用 `thread/resume` 并设置 `excludeTurns=true`。会话打开时检查实际 ID、模型、审批策略和沙箱类型。未知 RPC 错误不会触发重建或重发。宿主负责授权目录、可信程序和 CLI 配置。
2. [传输层](../src/adapters/codex/wire.rs)使用 Tokio 和 process-wrap 管理进程、管道和退出期限。Unix 使用独立进程组，Windows 使用 Job Object。每条消息上限 8 MiB。正常关闭输入后最多等两秒，超时终止并再等两秒。直接丢弃进行中的操作会终止进程，原生线程保留。错误分类只携带状态或 RPC 数字码。
3. [轮次处理](../src/adapters/codex/turn.rs)只接受匹配线程与轮次的消息。`turn/start` 响应之前可暂存最多 256 条相关通知，合计不超过 8 MiB。助手文本按 item 合并增量和完整消息，过滤推理内容与其他轮次。超时、取消、输出超限时等待 `turn/interrupt` 回执和对应 `turn/completed` 的 `interrupted` 终态。无法确认时连接失效。
4. 命令和文件变更由宿主逐次决定。额外权限请求只返回空授权，用户提问和 MCP 表单不会自动生成答案。免询问、工作区权限和 MCP 精确授权分别配置。标准 ACP 会话的授权记忆不会传入原生 Codex。MCP 服务注册不代表实际工具调用成功。
5. `thread/revert` 只接受宿主明确给出的轮次 ID，要求持久化分页线程。原生撤销会改变会话历史，不能撤销工具产生的文件或外部副作用。客户端退出不会自动调用撤销、归档或删除。
