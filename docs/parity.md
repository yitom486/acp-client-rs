# Rust 客户端与 TS 版能力对照

本次以 [TS v0.4.11 的公开入口](https://github.com/yitom486/acp-client/blob/af62a74/src/index.ts)、[客户端与会话方法](https://github.com/yitom486/acp-client/blob/af62a74/src/adapters/driving/sdk/acp-client.ts)和 [Codex 适配器](https://github.com/yitom486/acp-client/blob/af62a74/src/adapters/driven/transport/codex-app-server-transport.ts)为基线。按使用场景归并同一操作的不同入口。表中“待补”表示 Rust 客户端还没有对等的宿主接口，底层 SDK 可能已有原语。

[逐方法核对表](protocol-matrix.md)按官方 SDK 已启用的 v1 方法列出 TS 入口、Rust 入口及限制，另列出仅在部分厂商可用的操作。

## 迁移判断

Rust 宿主可用独立连接并发运行会话，并试用附件、审批与恢复。[统一启动入口](runtimes.md)仅收录可直连的 CLI，对上提供官方 ACP v1 类型的请求、更新与结果。下表按操作标明协议覆盖范围。LexDistill 的网关仍需对接配置、用量、工具发现和动态插件，当前无法直接替换它使用的 TS 包。

| TS 调用或职责 | Rust 当前覆盖 | 差异和验收重点 |
| --- | --- | --- |
| connect、createSession、disconnect | [会话策略](../src/application.rs)与两个适配器的 with_session | 上层统一使用 [runtime::SessionGroup](../src/adapters/runtime/group.rs)。底层仍可显式使用标准 ACP [SessionGroup](../src/adapters/stdio/group.rs) 或原生 Codex [ThreadGroup](../src/adapters/codex/group.rs)。严格恢复和指定条件下允许新建已有对照。[多连接并发](../tests/concurrent.rs)已覆盖取消、授权和追加输入隔离。已支持同一会话跨任务复用连接。[共享连接测试](../tests/stdio/group.rs)覆盖交错权限请求、子会话事件、取消、恢复、连接退出与错误隔离。创建结果不明时禁止自动重试 |
| listSessions、close、delete | [标准 ACP](../src/adapters/stdio/lifecycle.rs) 与 [Codex](../src/adapters/codex/lifecycle.rs) 均支持按工作目录分页列出、关闭、归档和删除 | 标准 ACP 依赖声明的能力。TS 0.4.11 的 Codex 删除实际调用归档，迁移时应对应 Rust archive。Rust delete 调用 thread/delete。标准 ACP 和 Codex 均可通过 `Launch::unarchive_session` 在核对已归档会话后取消归档 |
| prompt、cancel | [标准 ACP](../src/adapters/stdio/turn.rs)及 [Codex](../src/adapters/codex/turn.rs)及 [Claude 与 Pi](../src/adapters/runtime/native.rs) 均有顺序输出、总时限、取消确认、输出限额 | [可选空闲时限](../tests/idle.rs)在宿主审批期间暂停，整轮时限继续生效。断线后不自动重发 |
| images、blocks、audioFallbackText | [输入测试](../tests/prompts.rs)覆盖五类 ACP 内容及 Codex 图文音频。[原生映射测试](../tests/runtimes.rs)覆盖 Claude 与 Pi 图片格式和顺序约束 | 只接受一份有序输入。转写文本由宿主明确另行提交。能力未知或无法无损映射时拒绝该轮 |
| capabilities、setConfigOption、setMode | [标准 ACP 配置和回读](../src/adapters/stdio/state.rs)、[Codex 模型和推理强度选择](../src/adapters/codex/models.rs)、[跨协议模型、命令与思考设置](../src/adapters/runtime/controls.rs) | 标准配置按实际 ID，Codex 由下一轮应用并可单独回读。[模式切换](../src/adapters/stdio/modes.rs)支持 Mode 配置和旧式 session/set_mode，厂商私有扩展仍需单独验证 |
| subscribe、availableCommands、usage、quota | 四条协议均可交付工具活动和已知的用量。标准 ACP 和 Codex 还支持上下文占用。[Codex 单轮差额](../src/adapters/codex/usage.rs)仅在基线已知时提供 | [统一订阅](../src/adapters/events.rs)只传活动元数据。标准 ACP 接收命令快照、认证和配额推送，并按声明支持主动查询，Codex 可显式读账户配额与接收变更提示。[当前连接上的统一查询](runtimes.md#当前连接的认证和额度)已覆盖标准 ACP 和 Codex，Claude 与 Pi 尚未提供 |
| 权限、信任规则、交互 | [ACP 策略](../src/adapters/stdio/permissions.rs)、[Codex 审批与表单](../src/adapters/codex/requests.rs) | 支持逐次审批、精确工具授权、轮间切换策略、标准表单、HTTPS 确认、Codex 提问、基础及可选嵌套 openaiForm。双协议可逐次查询宿主持久授权。标准 ACP 跟踪已接受的 URL 完成通知。Codex 仍缺少对应的完成跟踪，任意 JSON Schema 暂不支持 |
| MCP 注册、连接健康、会话恢复 | [服务配置](../src/adapters/mcp.rs)支持 ACP stdio、HTTP、SSE，Codex stdio、HTTP | [标准宿主发现信号](../src/adapters/stdio/recovery.rs)与 [Codex 线程工具检查](../src/adapters/codex/recovery.rs)可触发严格恢复。标准 ACP 支持按连接更新完整工具列表，缺项阻止发出新提示。[回环测试](../tests/mcp_transport.rs)覆盖 HTTP 和 SSE 断线与 HTTP 授权撤销。宿主仍负责实际 MCP 传输和作用域绑定 |
| steer、fork、rewind、compact | 标准 ACP 支持末尾分支和[实时游标分支与回退](../src/adapters/stdio/cursor.rs)。Pi 支持追加图文消息、自定义压缩指令和 ACP 摘要通知。Codex 可按包含或排除指定轮次的方式分支，支持[当前轮追加文本、图片和音频](../src/adapters/codex/steer.rs)、确认压缩完成，以及按轮数只读预览回退目标后显式撤销 | OpenCode、Antigravity、Claude 按命令目录执行压缩，Claude 还可附带自定义指令，并用 `Launch::fork_claude` 打开独立分支。标准 ACP 暂未支持轮中追加，Claude 支持[文件检查点预览与恢复](runtimes.md#claude-文件检查点)，轮中追加与对话历史回退仍未接入。Codex 追加媒体前要确认模型能力，[旧式历史](architecture.md)支持显式只读回退，撤销仍要求分页线程。撤销不会撤销外部操作 |
| authenticate、logout、运行时查找、插件、厂商扩展 | [按名查找路径](../src/adapters/runtime.rs)、标准 ACP v1 握手和认证方式发现、[Codex 身份与账户查询](../src/adapters/codex/account.rs) | 已接入 [ACP 账户和提供商查询](../src/adapters/stdio/account.rs)、同连接认证、退出、提供商设置与停用。终端登录由宿主负责。握手未覆盖所有厂商扩展，尚无统一版本兼容表。其他运行时见[迁移清单](migration.md) |
| 文件与终端、应用资源、Code Mode、消息桥、sidecar | [ClientServices](../src/adapters/stdio/services.rs) 支持按需注册文件读写和五个终端回调。默认关闭，可挂载外部 MCP 服务 | TS 的应用资源和动态插件分发尚未移植。工具执行、资源管理和业务记忆分别由相应组件负责 |

## 官方协议和直连范围

- [运行时支持矩阵](runtimes.md)区分本机 CLI、回环模型和受控进程。协议层只启用 v1。可选的状态、提供商、配额、分支、归档、游标、回退、提示建议及用量等依赖锁定版本的实验功能。提示建议和计划会经类型化回调交付。
- [方言识别](../src/adapters/stdio/dialect.rs)和[扩展路由](../src/adapters/stdio/extensions.rs)覆盖 Cursor 计划审批、多选提问和账单提示、OpenCode 重试与压缩、Antigravity 风险提醒和配额、子会话状态、Copilot 退出码及 DeepSeek 提问阶段的认证错误。Codex、OpenCode 和 Antigravity 支持按父会话查询子智能体状态。完整子会话转录、厂商私有模型变体和跨厂商账户额度仍有差距。
- 标准 ACP 的会话配置、终端、文件、认证和额度接口不保证每个程序都实现。Claude 只可审核 CLI 交给宿主的工具调用。Pi 按工具名授权，缺少逐次审批。Claude 与 Pi 暂无与 Codex 等价的历史分页、会话删除和 MCP 恢复检查。
- 遵循直连范围，排除依赖转换进程的入口、自动下载安装和已去掉的智能体。OpenCode 两代共用一项。取消未确认或请求已在途时不自动重放。

## LexDistill 的实际调用

对照时本地工作树为 `1b7fba1`，锁定 TS 0.3.0。另查本机已有的 [origin/master 快照 39c1748](https://github.com/yitom486/lexdistill/tree/39c1748)，该快照锁定 0.4.11。两者不混作同一套交付证据。

- [会话适配器](https://github.com/yitom486/lexdistill/blob/39c1748/packages/agent-runtime/src/adapters/acp/acp-adapter.ts)在有录音时同时传入题干与含题干的 blocks。[TS 构造函数](https://github.com/yitom486/acp-client/blob/af62a74/src/domain/session/prompt-blocks.ts)会先写入非空首参，再追加 blocks。组合本地函数与两个版本的构造函数，单一题干加音频均得到两份文本和一份音频。Rust 调用方传一次完整列表，不对相同文本做启发式去重。现有 TS 调用点仍需在其所属项目修复。
- [原生 MCP 审批](https://github.com/yitom486/lexdistill/blob/39c1748/apps/gateway/src/infrastructure/acp/native-mcp.ts)依赖线程、活动轮次及服务和工具名称。Rust 的 with_mcp_approval 提供一次性决定入口。宿主仍须检查工具归属、实际发现记录与参数，不能用通用表单提交代替审批。
- [运行时客户端](https://github.com/yitom486/lexdistill/blob/39c1748/apps/gateway/src/infrastructure/acp/client.ts)依赖配置选项和提供商初始化。[会话工具桥](https://github.com/yitom486/lexdistill/blob/39c1748/apps/gateway/src/runtime/mcp/session-tool-bridge.ts)记录工具发现和断线。移植时要保留会话与工具授权之间的绑定。

[本地业务工具联测](migration.md#lexdistill-业务工具联测)在 `1b7fba1` 的会话服务和工具注册表上运行错题查询，已覆盖按凭据发现、会话隔离、撤权时取消提示及更换凭据后的严格恢复。测试用受控 ACP 端点和内存样本。

## 下一批验收

1. 在 LexDistill 完整网关中验证真实 CLI 断线后的凭据轮换、执行中工具的取消和持久化结果。
2. [下游联测](../scripts/downstream.rs)已覆盖双租约、独立取消、主聊与专题隔离、严格恢复及幂等重放。队列饱和、进程复用和取消未确认后的重复提交也已验证。仍需用实际导入任务核对临时工具授权的范围与释放时机。
3. 验证已登录账户的真实配额窗口、各种运行时的登录流程及所需扩展。按下游需求接入，再用正式版本做干净安装测试。
