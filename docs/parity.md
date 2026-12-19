# Rust 客户端与 TS 版能力对照

本次以 [TS v0.4.11 的公开入口](https://github.com/yitom486/acp-client/blob/af62a74/src/index.ts)、[客户端与会话方法](https://github.com/yitom486/acp-client/blob/af62a74/src/adapters/driving/sdk/acp-client.ts)和 [Codex 适配器](https://github.com/yitom486/acp-client/blob/af62a74/src/adapters/driven/transport/codex-app-server-transport.ts)为基线。按使用场景归并同一操作的不同入口。表中“待补”表示 Rust 客户端还没有对等的宿主接口，底层 SDK 可能已有原语。

## 迁移判断

Rust 宿主可以独立试用单会话对话、附件、审批与恢复。LexDistill 的网关还依赖运行时注册表、会话配置、用量通知和 MCP 连接健康状态。当前无法直接替换它使用的 TS 包。交付前需要决定由哪个进程持有连接，并用正式版本验证下游。

| TS 调用或职责 | Rust 当前覆盖 | 差异和验收重点 |
| --- | --- | --- |
| connect、createSession、disconnect | [会话策略](../src/application.rs)与两个适配器的 with_session | 单连接单会话。严格恢复和指定条件下允许新建已有对照。连接复用、多会话及创建失败的重试策略待验证 |
| listSessions、close、delete | 作用域结束时关闭连接。Codex 保留线程 | [线程内读取](../src/adapters/codex/history.rs)仅遍历当前线程。独立列出、关闭、删除或归档会话待补 |
| prompt、cancel | [标准 ACP](../src/adapters/stdio/turn.rs)及 [Codex](../src/adapters/codex/turn.rs)均有顺序输出、总时限、取消确认、输出限额 | TS 的独立空闲时限待补。断线后不自动重发 |
| images、blocks、audioFallbackText | [输入测试](../tests/prompts.rs)覆盖五类 ACP 内容及 Codex 图文音频 | 只接受一份有序输入。转写文本由宿主明确另行提交。能力未知或无法无损映射时拒绝该轮 |
| capabilities、setConfigOption、setMode | ACP 读取恢复和输入能力。Codex 打开时配置模型、推理强度和模式，按需读取当前模型的输入能力 | 待补标准会话选项、模型清单、动态切换及服务端回读，特别是切模型后更新可选推理强度 |
| subscribe、availableCommands、usage、quota | 文本流与 [Codex 工具事件](../src/adapters/codex/events.rs) | 待补标准工具活动、命令列表、上下文窗口、用量和配额。区分历史回放、单轮消耗、累计消耗与账户剩余额度 |
| 权限、信任规则、交互 | [ACP 策略](../src/adapters/stdio/permissions.rs)、[Codex 审批与表单](../src/adapters/codex/requests.rs) | 支持一次性工具审批、显式工具信任、标准表单和 Codex 提问。动态改授权策略、URL 与扩展表单待补 |
| MCP 注册、连接健康、会话恢复 | [服务配置](../src/adapters/mcp.rs)支持 ACP stdio、HTTP、SSE，Codex stdio、HTTP | 待补 tools/list 成功信号、连接关闭和重建后的绑定校验。服务注册本身不足以证明已发现工具 |
| steer、fork、rewind、compact | Codex 对支持分页的持久线程可指定轮次撤销 | 旧式历史、分支、运行中追加输入、主动压缩及完成事件待补。撤销历史不会撤销外部操作 |
| authenticate、logout、运行时查找、插件、厂商扩展 | 宿主指定可执行程序，外部 CLI 管理账号 | 待补运行时发现、登录状态、定制提供商、兼容性探测。其他运行时见[迁移清单](migration.md) |
| 文件与终端、应用资源、Code Mode、消息桥、sidecar | 默认不向 Agent 提供宿主文件和终端权限，可挂载外部 MCP 服务 | 未移植 TS 的宿主服务与分发入口。工具执行、资源管理和业务记忆分别由相应组件负责 |

## LexDistill 的实际调用

对照时本地工作树为 `1b7fba1`，锁定 TS 0.3.0。另查本机已有的 [origin/master 快照 39c1748](https://github.com/yitom486/lexdistill/tree/39c1748)，该快照锁定 0.4.11。两者不混作同一套交付证据。

- [会话适配器](https://github.com/yitom486/lexdistill/blob/39c1748/packages/agent-runtime/src/adapters/acp/acp-adapter.ts)在有录音时同时传入题干与含题干的 blocks。[TS 构造函数](https://github.com/yitom486/acp-client/blob/af62a74/src/domain/session/prompt-blocks.ts)会先写入非空首参，再追加 blocks。组合本地函数与两个版本的构造函数，单一题干加音频均得到两份文本和一份音频。Rust 调用方传一次完整列表，不对相同文本做启发式去重。现有 TS 调用点仍需在其所属项目修复。
- [原生 MCP 审批](https://github.com/yitom486/lexdistill/blob/39c1748/apps/gateway/src/infrastructure/acp/native-mcp.ts)依赖线程、活动轮次及服务和工具名称。Rust 的 with_mcp_approval 提供一次性决定入口。宿主仍须检查工具归属、实际发现记录与参数，不能用通用表单提交代替审批。
- [运行时客户端](https://github.com/yitom486/lexdistill/blob/39c1748/apps/gateway/src/infrastructure/acp/client.ts)依赖配置选项和提供商初始化。[会话工具桥](https://github.com/yitom486/lexdistill/blob/39c1748/apps/gateway/src/runtime/mcp/session-tool-bridge.ts)记录工具发现和断线。移植时要保留会话与工具授权之间的绑定。

## 下一批验收

1. 从真实会话读取模型和推理选项，切换后回读确认。缺失或未知的值不自动替换。
2. 按会话输出 ACP 工具活动与上下文占用，核对原生 Codex 的用量事件，恢复时不重复计数。
3. 验证 MCP 的发现、断线与恢复，确认旧会话不能继续使用失效绑定，重连不重放已执行的工具。
4. 由下游验证临时导入、持久主聊、专题会话各自的关闭行为，以及并发取消和干净安装。
