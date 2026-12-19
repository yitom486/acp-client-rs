# TS → Rust 迁移清单

TS 基线为 [v0.4.11 · af62a74](https://github.com/yitom486/acp-client/tree/af62a744c69640f4ab2e997483eee4898bcba584)。TS 正常维护，Rust 侧不链接任何开发机私有路径。这里的状态只代表 Rust 新库。

[逐项能力对照](parity.md)列出 TS 客户端、Rust 适配器和 LexDistill 实际调用之间的差距。

## 现有证据

- [统一协议测试](../tests/runtimes.rs)覆盖四条协议的类型化流式输出、模型配置、原生工具、取消确认、Pi 追加、Claude 图片、Cursor 无会话 ID 提问、OpenCode 子会话，以及标准 ACP 的认证、提供商、文件、终端和游标回退。认证、注销与提供商配置仅使用模拟端点。

- [会话行为对照](../tests/session_contract.rs)使用 [TS 会话函数](https://github.com/yitom486/acp-client/blob/v0.4.11/src/application/session-open.ts)和受控请求生成的 10 组样本，逐项核对调用顺序、成功或失败、最终 ID 和方法。失败分类另按 Rust 规则断言。TS 端未启动真实 Agent。
- [SDK 互通](../tests/acp_v1.rs)让官方 v1 Client 和受控 Agent 完成握手、新建、恢复、方法缺失后加载、认证失败与取消。该组测试完全在进程内执行。
- [stdio 集成测试](../tests/stdio.rs)启动[脚本化 Rust 子进程](../tests/fixtures/agent.rs)，核对协议顺序、回放隔离、权限拒绝、取消确认、超时、进程崩溃与重连。子进程持有文件锁，测试在连接结束后确认锁已释放。
- Linux 本机互通已用 AgentPools 的独立测试 Agent 完成两轮。另用 OpenCode 2.5.1 的 `opencode acp` 连接本地模拟模型，完成新建、两轮输出、进程退出、同 ID 恢复和第三轮输出。第三次提问发给模拟模型的请求仍含前两轮提问，宿主只收到新回答。未使用真实模型或账号。Windows 只做过交叉编译检查，Android 只检查默认库配置。
- [权限测试](../tests/stdio/permissions.rs)覆盖权限模式、精确工具名、跨连接隔离、扩展字段、表单与审批中断。官方 SDK 端点验证 stdio、HTTP 和 SSE 描述在 new、resume、load 中完整传递。
- Linux 本机另测了 OpenCode 2.5.1 和 AgentPools 的 Rust `agentpools-mcp-add` 服务。由本地模拟模型通过 OpenCode 的 Code Mode 调用真实加法工具。新会话返回 17，重启后原 ID 恢复返回 23，服务端两个不同 PID 各记录一次调用。此项为本机互通记录，不属于默认 CI，也不代表所有 Agent 已兼容。
- [Codex 线程复用测试](../tests/codex/group.rs)覆盖反序响应、独立审批、重复请求 ID、父子活动、局部中断和进程退出。另用隔离的 `CODEX_HOME` 和 CLI 0.178.0 连接本机模拟 Responses 服务。服务等待收到两个请求后才返回各自的文本，同一 App Server 的两个线程均收到对应回答，随后取消订阅。子智能体协作事件使用受控进程验证。
- [Codex 原生测试](../tests/codex.rs)覆盖持久线程、恢复 ID 不一致、配置差异、事件乱序、授权、取消和进程回收。Linux 本机另用 Codex CLI 0.178.0、隔离的 `CODEX_HOME` 与本地模拟 Responses 服务验证了两轮对话后重启续聊。另一条测试先撤销第二轮再重启，第三轮的请求只包含第一、第三轮提问。中断流式输出后还能再提问。使用 `never` 和精确的 `calculator.add` 授权，AgentPools 的 Rust MCP 服务在重启前后分别返回 17、23。未使用真实模型或收费账户。
- [原生交互测试](../tests/codex/interactions.rs)覆盖多题、无效答案、回调撤回、表单、工具事件及历史分页。另用 Linux 本机 Codex CLI 0.178.0 和本地模拟 Responses 服务验证 Plan 模式的 `message_user.request_user_input`、标准 MCP 表单以及重启后每页一项的历史读取。隔离的 rmcp 3.16.0 测试服务按协商版本用 `InputRequiredResult` 发起表单。`OnRequest` 配合指定工具授权后收到测试答案，`Never` 下服务端直接返回拒绝。真实工具的开始、结束事件与计算结果均已核对。这些本机互通测试未接入收费模型。
- [多模态对照](../tests/prompts.rs)使用 TS 0.4.11 生成的[有序输入](../tests/fixtures/prompts.json)。标准 ACP 子进程逐块回显，Codex 子进程验证分页模型目录、未知能力、请求大小和取消。Linux 本机另用 Codex CLI 0.178.0、隔离的模型目录与本地模拟 Responses 服务验证。未列入目录的模型曾把音频替换为提示文本仍报告成功。加入能力检查后，服务只收到下一轮文本。对声明支持图像和音频的测试模型，服务收到一次题干及逐字节一致的 PNG 和 WAV。该测试验证传输，未验证实际模型的识图和听力质量。
- [按次 MCP 审批](../tests/codex/interactions.rs)覆盖普通表单误接收、错误轮次、未配置服务和连续两次决策。Linux 使用 Codex CLI 0.178.0 和真实 AgentPools 加法服务，未配置固定授权，重启恢复前后分别触发回调并得到 17 与 23。模型由本地服务模拟。
- [生命周期测试](../tests/lifecycle.rs)覆盖两种协议的列表、能力检查、分支、关闭、归档与删除，以及 Codex 追加指令、取消竞争、延迟回执、错误轮次、压缩确认及超时。
- Linux 隔离实测使用本地模拟模型。OpenCode 2.5.1 拒绝给空会话分支后，原连接可继续对话并成功分支，列表中能看到两条会话。Codex CLI 0.178.0 在流式输出期间接受追加文本，分支恢复后模型请求含原问题、追加指令和新问题。另核对了压缩完成事件、取消订阅、归档列表、拒绝删除仍被引用的父线程后正常关闭，以及独立测试线程删除后从活动和归档列表中消失。未访问用户会话，未评估真实模型的压缩质量。
- [并发测试](../tests/concurrent.rs)让三个独立 ACP 子进程使用相同会话 ID 和工具名称，验证取消一个会话时其余两个仍按各自授权策略执行。两个原生协议测试进程使用相同线程和轮次 ID，分别执行中断和追加指令。另在[监视器回归测试](../tests/controls.rs)覆盖显式关闭、作用域退出和取消恢复后的迟到发现。
- 可选的 [MCP 回环测试](../tests/mcp_transport.rs)使用[受控 ACP 端点](../tests/fixtures/mcp-loopback.mjs)和官方 MCP SDK 1.32.0 的客户端与服务端。两个会话共用工作目录、会话 ID 和服务名，各自使用独立测试令牌。分别关闭 Streamable HTTP 逻辑会话及 SSE 流，按相同 ID 重新加载并完成发现。撤销 HTTP 令牌后，服务端拒绝一次初始化，受控 Agent 映射为 ACP 认证错误。SSE 仍可用，最终工具调用 HTTP 三次、SSE 四次。该测试需要手动启用，未接入下游网关。
- Linux 本机另用隔离的 Codex CLI 0.178.0 和本地模拟 Responses 服务验证原生 HTTP 工具。配置 require_mcp_tool 并对 shared.echo 单独授权，第一轮后由服务端关闭 MCP 会话。两轮同线程，服务端记录两次 HTTP 初始化、一次 tools/list、两次 tools/call，模型端收到不同的回显内容。此处证明 Codex 能重新建立工具连接，无法据此推断客户端重启了 App Server。工具执行次数按服务端记录核对。
- [空闲时限测试](../tests/idle.rs)覆盖静默取消、持续输出、无关轮次消息、等待审批、整轮时限与取消未确认。超时取消后只在收到确认时允许复用。
- [发现与订阅测试](../tests/discovery.rs)覆盖无会话探测、命令替换、等待超时、独立订阅、查询回执之前的通知、未知额度与错误数据。Linux 本机用临时 HOME 验证 Codex CLI 0.178.0 返回无账户且需要 OpenAI 认证，OpenCode 2.5.1 在第一轮前公布 18 条命令，包含专门配置的测试命令。未发送模型请求，未读取真实登录账户。已登录配额只验证了受控响应。
- [配置、用量与断线测试](../tests/controls.rs)覆盖模型目录、分组选项、回复校验、跨轮次事件过滤、重复快照、恢复后未知基线、初次发现超时、工具缺失、连接并存、取消和恢复后设置偏移。
- Linux 本机 OpenCode 2.5.1 读到 model、effort、mode，成功从本地测试配置 local/small 切换到 local/big，再选择 high 并核对回复。Codex CLI 0.178.0 在隔离模型目录切换到允许媒体的模型，模拟 Responses 服务收到目标模型、high、图片和录音，thread/read 回读一致。调用加法工具的一轮包含两次模型请求，最后一次 20 Token，累计 40。另让每个测试 MCP 进程只完成一次加法就退出，同线程两轮分别得到 17、23，调用日志共两条。该实测验证了继续调用的结果。客户端主动重启和严格恢复分支另由受控进程断言。未使用真实付费模型。
- 有意收紧的行为包括拒绝空白恢复 ID，未知错误或 ID 不符时停止，禁用隐式重试。TS 还支持瞬时失败重试、跨会话恢复调度和厂商扩展。这些能力需要单独对照，不能从当前样本推断完整等价。

## LexDistill 业务工具联测

[可选测试](../tests/lexdistill.rs)在回环地址加载本地工作树 `1b7fba1` 的 `SessionToolBridge`、`ToolRegistry` 和 `MistakesListTool`。需要 Node、Bun 和已安装网关依赖的可信 LexDistill 工作树，包含 MCP SDK 1.32.0。测试会执行该目录中的代码，无需启动生产网关。Rust 库本身不依赖这些程序或 TS 包。

```sh
LEXDISTILL_ROOT=/path/to/lexdistill cargo test --offline --locked --all-features --test lexdistill -- --ignored
```

[测试宿主](../tests/fixtures/lexdistill.mjs)使用内存样本，按凭据分别读取实际 `tools/list` 响应。两个受控 ACP 端点共用工作目录、会话 ID 和工具名。主会话与临时会话分别调用 `mistakes.list`，核对用户、业务会话、语言过滤、条数上限和调用记录。临时会话的工具返回后、提示结束前撤销其令牌，核对 HTTP 404、取消回执和禁止重试。主会话可继续查询。关闭连接并更换凭据后，以原 ID 严格恢复，重新发现才可调用。最终主会话共三次查询，临时会话一次。测试没有使用真实学习记录，也未覆盖完整导入流程、真实智能体或执行中的数据库事务取消。

## 交互与下游联测

- 在 Linux 本机用 Codex CLI 0.178.0 接本地模拟 Responses 服务。同一线程先用 `Never` 再用 `OnRequest`，两轮均得到预期文本。关闭 App Server 后用新进程按原 ID 严格恢复，返回的线程 ID 一致。实际策略字段、审批回调、HTTPS 确认和 `openaiForm` 子集由[受控测试](../tests/codex/interactions.rs)验证。两轮文本探测没有触发真实的工具审批。
- 在隔离环境下启动 `agy acp`，Antigravity ACP Server 1.6.0 完成 v1 握手并报告三种认证方式。Pi 通过原生 RPC 接入。各入口的验证范围见[运行时矩阵](runtimes.md)。
- 有可信的 TurnForge 0.1.4 源码（本次为 `1051d50`）、Node 和已缓存的 Cargo 依赖时，运行 `python3 scripts/check-downstream.py /path/to/turnforge`。脚本离线创建临时测试清单，使用 AgentPools 0.2.0、TurnForge SQLite 和该仓库的 Node 测试 Agent。客户端不引入本地路径依赖。
- [下游测试](../scripts/downstream.rs)与[持久授权联测](../scripts/approvals.rs)共五项用例连续三轮通过。两个租约分别运行主聊与专题。断开后严格恢复专题，取消主聊后可继续提问。重复提交已完成的专题请求不产生新 RPC。核对 SQLite 历史、取消次数和工作线程退出。同一专题连续两轮只启动一个进程，重置后重新加载，切换主聊另开连接。单工作线程和单等待位占满后额外租约请求返回 QueueFull。取消后收到迟到的正常结束时，保留未决记录，原请求重试返回 Pending，工作线程仍能服务另一专题。尚未接入生产应用。
- 用受控 ACP、Codex 进程和 TurnForge SQLite 验证指定工具授权。ACP 覆盖重启恢复、用户和专题隔离、工具名差异，两个适配器均在原连接上验证撤销。实际工具执行前的资源鉴权仍由宿主负责。
- 本机 OpenCode 2.5.1 通过 Mode 类配置切换到 `plan`，重启后按同一会话 ID 严格恢复，回读仍为 `plan`。没有提交提示词。旧式 `session/set_mode`、双协议同时存在时的选择、恢复后模式不符以及嵌套表单只在受控进程中验证。
- 本机 Linux 热缓存下，release 版 `stdio` 示例连接 AgentPools debug 模拟进程。预热一次后独立启动 40 次，单轮含两个进程启停的耗时中位数 2.59 ms，P95 为 5.78 ms。另测三批，每批同一连接连续 1,000 轮，总耗时分别为 76.01、79.67、80.46 ms。核对 3,041 次回复和请求计数。该数据只描述本地协议与进程开销，未测真实模型、网络和应用界面。

## 交付顺序

| 阶段 | 状态 | 验收条件 |
| --- | --- | --- |
| 1. 核心会话 | 已覆盖独立连接和共享 ACP 连接 | 新建、严格恢复、显式允许新建、历史隔离和连接关闭已覆盖。独立连接并发隔离已覆盖，已验证双租约调度和同一会话的进程复用。OpenCode 和 Antigravity 已用[双会话示例](../examples/sessions.rs)验证同一连接新建与关闭 |
| 2. 标准 ACP 对话 | 输入与文本输出已验证 | 受控进程验证五类输入、多轮流式文本、取消、超时、断线后不重发和进程回收。配置、工具事件与用量快照已覆盖，仍需各平台原生实测与非文本内容输出支持 |
| 3. 宿主能力与 MCP | 标准链路已验证 | 权限策略、会话表单、MCP 配置及 OpenCode 重启后调用已覆盖。支持宿主报告发现和 Codex 按线程检查，已验证本机 HTTP 和 SSE 恢复，已验证 LexDistill 会话服务的独立令牌和撤权，仍需验证各厂商工作区约束 |
| 4. 原生适配器 | Codex 核心与交互链路通过 | 支持图文音频输入、原生提问、标准 MCP 表单、按次工具审批、分页、工具事件、运行中追加文本和已确认支持的媒体、分支、压缩及会话管理。支持轮间切换审批、HTTPS 确认与可选嵌套 openaiForm。旧式历史读取可显式启用 `with_legacy_fallback()`。Claude CLI 的双向 stream-json 单独验证 |
| 5. 下游接入 | 测试适配器通过 | AgentPools 和 TurnForge 已联测恢复、取消与幂等。已验证持久工具授权与 LexDistill 错题查询，实际导入任务和完整网关生命周期仍待验证 |
| 6. 分发与替换 | 待决策 | 分平台实测干净安装、新进程启动、内存、首个事件、吞吐和包大小。按真实需要提供 Node 或 Python 绑定。下游用正式版本逐个切换，保留回退路径 |

## 运行时取舍

[运行时目录](runtimes.md)只保留 CLI 自带协议的 8 个入口。所有适配器位于同一个 crate。启用 `runtimes` 后可用 `Session::prompt_acp`、`on_update` 和 `controls` 统一发起请求、接收更新和查询控制能力。`claude` 和 `agy` 分别指向 Claude Code 和 Antigravity 官方 CLI。Claude 和 Pi 支持显式指定内置工具。Claude 的 `can_use_tool` 可由宿主逐次处理。Pi 缺少同类审核入口。

Linux 本机使用隔离 HOME、临时工作目录、占位密钥和回环模拟模型。在 Claude Code 和 Pi 上各连续发送两轮，接收每轮回复，再用保存的原 ID 重启续聊。第三轮在模拟模型侧确认包含前两轮提问。这两个入口另用不存在的 UUID 测试，均在发送模型请求前失败。

宿主显式指定外部工具链和输入内容。客户端不会自动选择供应商或下载 CLI。外部 Agent 如何调用模型由其自身配置决定。
