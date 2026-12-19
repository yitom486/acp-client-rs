# ACP v1 方法与通知核对表

核对基线为 [官方 v1 协议](https://agentclientprotocol.com/protocol/v1/schema)、[Rust SDK 5.9.0](https://docs.rs/agent-client-protocol/5.9.0/agent_client_protocol/)、仓库锁定的 schema 1.25.0 及 [TS 0.4.11 的 SDK 接口](https://github.com/yitom486/acp-client/blob/af62a74/src/adapters/driving/sdk/acp-client.ts)。范围是当前 Cargo 功能组合导出的 v1 方法名，包含实验项。未开启 v2 和 MCP-over-ACP。

下表前 25 项由智能体接收，其余 13 项由客户端接收。TS 栏的“通用”指可通过 requestAgent 发起请求，未核实存在同名专用封装。Rust 栏给出对应的标准 ACP 入口。每个 CLI 实际支持的操作还受握手、会话状态、用户权限和版本限制。[自动核对](../tests/protocol_matrix.rs)只验证方法名覆盖，行为证据见文末。

| SDK 方法名 | 用途 | TS 入口或相近功能 | Rust 入口 | 条件与限制 |
| --- | --- | --- | --- | --- |
| `initialize` | 连接 | connect | probe / Connection::open | 核验协议版本和能力 |
| `authenticate` | 认证 | authenticate | authenticate / open_authenticated | 只接受已公布的代理管理式认证，终端登录交给宿主 |
| `logout` | 退出 | logout | logout | 按 auth.logout 声明显式调用 |
| `auth/status` | 账户查询 | 通用 | auth_status | ACP 要求 auth.status，支持独立连接或当前连接。Codex 映射 account/read |
| `quota/status` | 配额查询 | getQuota，来源各异 | quota_status | ACP 要求 quota，支持独立连接或当前连接。Codex 按线程读取额度 |
| `providers/list` | 提供商查询 | 通用 | list_providers | 要求 providers |
| `providers/set` | 设置提供商 | 通用 | ClientServices::with_provider | 开会话前校验 ID、协议和请求头 |
| `providers/disable` | 停用提供商 | 通用 | ClientServices::disable_provider | 拒绝停用必需项 |
| `session/new` | 新建 | createSession | SessionGroup::new_session / OpenMode::New | 先校验工作区与 MCP 配置 |
| `session/load` | 加载 | createSession | SessionGroup::load_session / OpenMode::RestoreOnly | 需要 loadSession，避免把回放当成本轮输出 |
| `session/resume` | 恢复 | createSession | SessionGroup::resume_session / OpenMode::RestoreOnly | 统一接口严格使用 resume，OpenMode 支持按能力回退 |
| `session/list` | 会话列表 | listSessions | list_sessions | 工作区与分页游标校验 |
| `session/options` | 会话前配置 | 通用 | session_options | 需要 options |
| `session/status` | 会话状态 | 通用 | status | 需要 status |
| `session/set_title` | 修改标题 | 通用或厂商方法 | set_title | 需要 title，返回实际存储的标题 |
| `session/set_mode` | 切换模式 | setSessionMode | set_mode | 优先使用配置项，兼容旧模式列表 |
| `session/set_config_option` | 修改设置 | setSessionConfigOption | set_config_option | 校验选项和回复，支持布尔及分组选项 |
| `session/prompt` | 提交输入 | promptSession | SessionGroup::prompt / prompt_acp | 校验内容和能力，统一请求暂不接收请求级 _meta |
| `session/cancel` | 取消通知 | cancelSession | Cancellation::cancel / prompt_until | 确认停止后才能复用连接 |
| `session/fork` | 分支 | forkSession | fork / fork_at | 按末尾或已授权的游标分支 |
| `session/rewind` | 回退 | rewindSession | rewind | 只接受活动轮次已公布且可回退的游标，要求通知和回执 |
| `session/archive` | 归档 | 原生协议另有映射 | archive | 按 archive 声明，结束本地会话 |
| `session/unarchive` | 取消归档 | 通用 | Launch::unarchive_session / stdio::unarchive | 统一入口检查工作区归档列表，Codex 使用 thread/unarchive |
| `session/close` | 关闭 | closeSession | SessionGroup::close_session / close | 释放远端会话，不自动删除历史 |
| `session/delete` | 删除 | deleteSession | delete | 需要 delete，不能以归档代替 |
| `session/update` | 会话更新通知 | subscribeSession | on_update / subscribe | 按下文说明过滤和映射 |
| `session/request_permission` | 工具授权 | 权限协调器 | Permissions / Review | 只允许明确的一次性自动批准，提问与风险提示交给宿主 |
| `elicitation/create` | 请求交互 | 交互协调器 | FormHandler | 会话内的表单与 HTTPS URL 分开处理 |
| `elicitation/complete` | URL 完成通知 | 完成回调 | SessionEvent::ElicitationComplete | 只发布在当前连接已接受且尚未完成的 ID |
| `auth/status_update` | 账户变化通知 | 未见专用接口 | auth_snapshot / AccountChanged | 整份替换，账户详情留在连接内 |
| `quota/status_update` | 配额变化通知 | 配额缓存，来源各异 | quota_snapshot / RateLimitsChanged | 整份替换，空列表会清空之前的配额 |
| `fs/read_text_file` | 读文件 | 宿主回调 | read_text_file | 按需注册，宿主授权 |
| `fs/write_text_file` | 写文件 | 宿主回调 | write_text_file | 按需注册，宿主授权 |
| `terminal/create` | 创建终端 | 宿主回调 | create_terminal | 五项终端回调须一起注册 |
| `terminal/output` | 获取输出 | 宿主回调 | terminal_output | 由宿主限制输出 |
| `terminal/wait_for_exit` | 等待退出 | 宿主回调 | wait_for_terminal_exit | 校验会话，终端归属由宿主校验 |
| `terminal/kill` | 终止进程 | 宿主回调 | kill_terminal | 只转交明确注册的处理器 |
| `terminal/release` | 释放终端 | 宿主回调 | release_terminal | 断线时宿主仍需清理资源 |

## 会话事件

- `agent_message_chunk` 保留消息 ID，文本通过输出限额检查再交付。不会把用户消息、历史回放、思考片段或子会话正文拼到助手回答。
- 工具创建和补丁保留 ID、名称、类别和状态。原始参数、命令和结果不会进入统一事件。上下文用量保留智能体给出的费用和单位。广播只传用量数字。
- 计划、配置、模式、可用命令、会话信息、压缩状态与摘要、建议、游标和回退通知通过类型化回调交付。未实现标准子会话的完整受限会话语义，未声明 subagents。OpenCode 和 Antigravity 的子会话扩展只交付状态或活动提示。
- `session/steer` 和 `session/compact` 在 TS 中有统一调用入口，不属于当前 Rust SDK v1 的方法常量。可用的原生操作与命令路径见[运行时矩阵](runtimes.md)。

## 行为验证

[基础会话](../tests/stdio.rs)、[会话管理](../tests/lifecycle.rs)、[配置和用量](../tests/controls.rs)、[权限与 URL](../tests/stdio/permissions.rs)、[跨协议与方言](../tests/runtimes.rs)分别检查调用时序、回执、拒绝路径和数据隔离。认证、注销、提供商配置与终端操作使用受控进程。可选协议、专用 CLI 和真实账户的差异另见 [TS 对照](parity.md)。
