# Rust 客户端与 TS 版能力对照

本次以 [TS v0.4.11 的公开入口](https://github.com/yitom486/acp-client/blob/af62a74/src/index.ts)、[客户端与会话方法](https://github.com/yitom486/acp-client/blob/af62a74/src/adapters/driving/sdk/acp-client.ts)和 [Codex 适配器](https://github.com/yitom486/acp-client/blob/af62a74/src/adapters/driven/transport/codex-app-server-transport.ts)为基线。按使用场景归并同一操作的不同入口。表中“待补”表示 Rust 客户端还没有对等的宿主接口，底层 SDK 可能已有原语。

## 迁移判断

Rust 宿主可用独立连接并发运行会话，并试用附件、审批与恢复。LexDistill 的网关仍需接入新的配置、用量和工具发现接口，并依赖 TS 的运行时注册表。当前无法直接替换它使用的 TS 包。交付前需要决定由哪个进程持有连接，并用正式版本验证下游。

| TS 调用或职责 | Rust 当前覆盖 | 差异和验收重点 |
| --- | --- | --- |
| connect、createSession、disconnect | [会话策略](../src/application.rs)与两个适配器的 with_session | 单连接单会话。严格恢复和指定条件下允许新建已有对照。[多连接并发](../tests/concurrent.rs)已覆盖取消、授权和追加输入隔离。已支持同一会话跨任务复用连接。单连接多会话及创建失败的重试策略仍未覆盖 |
| listSessions、close、delete | [标准 ACP](../src/adapters/stdio/lifecycle.rs) 与 [Codex](../src/adapters/codex/lifecycle.rs) 均支持按工作目录分页列出、关闭、归档和删除 | 标准 ACP 依赖声明的能力。TS 0.4.11 的 Codex 删除实际调用归档，迁移时应对应 Rust archive。Rust delete 调用 thread/delete。取消归档待补 |
| prompt、cancel | [标准 ACP](../src/adapters/stdio/turn.rs)及 [Codex](../src/adapters/codex/turn.rs)均有顺序输出、总时限、取消确认、输出限额 | [可选空闲时限](../tests/idle.rs)在宿主审批期间暂停，整轮时限继续生效。断线后不自动重发 |
| images、blocks、audioFallbackText | [输入测试](../tests/prompts.rs)覆盖五类 ACP 内容及 Codex 图文音频 | 只接受一份有序输入。转写文本由宿主明确另行提交。能力未知或无法无损映射时拒绝该轮 |
| capabilities、setConfigOption、setMode | [标准 ACP 配置和回读](../src/adapters/stdio/state.rs)、[Codex 模型和推理强度选择](../src/adapters/codex/models.rs) | 标准配置按实际 ID，Codex 由下一轮应用并可单独回读。[模式切换](../src/adapters/stdio/modes.rs)支持 Mode 配置和旧式 session/set_mode，厂商私有扩展仍需单独验证 |
| subscribe、availableCommands、usage、quota | 两个适配器支持实时工具活动、上下文占用和用量快照。[Codex 单轮差额](../src/adapters/codex/usage.rs)仅在基线已知时提供 | [统一订阅](../src/adapters/events.rs)只传活动元数据。标准 ACP 接收命令快照，Codex 可显式读账户配额与接收变更提示。尚无跨厂商统一账户接口 |
| 权限、信任规则、交互 | [ACP 策略](../src/adapters/stdio/permissions.rs)、[Codex 审批与表单](../src/adapters/codex/requests.rs) | 支持逐次审批、精确工具授权、轮间切换策略、标准表单、HTTPS 确认、Codex 提问、基础及可选嵌套 openaiForm。双协议可逐次查询宿主持久授权。尚未跟踪 URL 完成通知或支持任意 JSON Schema |
| MCP 注册、连接健康、会话恢复 | [服务配置](../src/adapters/mcp.rs)支持 ACP stdio、HTTP、SSE，Codex stdio、HTTP | [标准宿主发现信号](../src/adapters/stdio/recovery.rs)与 [Codex 线程工具检查](../src/adapters/codex/recovery.rs)可触发严格恢复。[回环测试](../tests/mcp_transport.rs)覆盖 HTTP 和 SSE 断线与 HTTP 授权撤销。宿主仍负责实际 MCP 传输和作用域绑定 |
| steer、fork、rewind、compact | 标准 ACP 可从末尾分支。Codex 可指定包含的最后一轮，支持[当前轮追加文本](../src/adapters/codex/steer.rs)、确认压缩完成和分页持久线程撤销 | 标准 ACP 适配器尚未接入厂商的追加、撤销、压缩扩展。Codex 尚未支持追加媒体、指定轮之前分支和旧式历史。撤销不会撤销外部操作 |
| authenticate、logout、运行时查找、插件、厂商扩展 | [按名查找路径](../src/adapters/runtime.rs)、标准 ACP v1 握手和认证方式发现、[Codex 身份与账户查询](../src/adapters/codex/account.rs) | 登录、退出仍由 CLI 负责。握手未覆盖所有厂商扩展，尚无统一版本兼容表。其他运行时见[迁移清单](migration.md) |
| 文件与终端、应用资源、Code Mode、消息桥、sidecar | 默认不向 Agent 提供宿主文件和终端权限，可挂载外部 MCP 服务 | 未移植 TS 的宿主服务与分发入口。工具执行、资源管理和业务记忆分别由相应组件负责 |

## LexDistill 的实际调用

对照时本地工作树为 `1b7fba1`，锁定 TS 0.3.0。另查本机已有的 [origin/master 快照 39c1748](https://github.com/yitom486/lexdistill/tree/39c1748)，该快照锁定 0.4.11。两者不混作同一套交付证据。

- [会话适配器](https://github.com/yitom486/lexdistill/blob/39c1748/packages/agent-runtime/src/adapters/acp/acp-adapter.ts)在有录音时同时传入题干与含题干的 blocks。[TS 构造函数](https://github.com/yitom486/acp-client/blob/af62a74/src/domain/session/prompt-blocks.ts)会先写入非空首参，再追加 blocks。组合本地函数与两个版本的构造函数，单一题干加音频均得到两份文本和一份音频。Rust 调用方传一次完整列表，不对相同文本做启发式去重。现有 TS 调用点仍需在其所属项目修复。
- [原生 MCP 审批](https://github.com/yitom486/lexdistill/blob/39c1748/apps/gateway/src/infrastructure/acp/native-mcp.ts)依赖线程、活动轮次及服务和工具名称。Rust 的 with_mcp_approval 提供一次性决定入口。宿主仍须检查工具归属、实际发现记录与参数，不能用通用表单提交代替审批。
- [运行时客户端](https://github.com/yitom486/lexdistill/blob/39c1748/apps/gateway/src/infrastructure/acp/client.ts)依赖配置选项和提供商初始化。[会话工具桥](https://github.com/yitom486/lexdistill/blob/39c1748/apps/gateway/src/runtime/mcp/session-tool-bridge.ts)记录工具发现和断线。移植时要保留会话与工具授权之间的绑定。

## 下一批验收

1. 在 LexDistill 的实际工具桥上绑定经确认的会话、凭据与工具发现。用真实业务调用验证断线、撤权、跨会话隔离和中途取消。
2. [下游联测](../scripts/downstream.rs)已覆盖双租约、独立取消、主聊与专题隔离、严格恢复及幂等重放。队列饱和、进程复用和取消未确认后的重复提交也已验证。真实应用的临时导入范围与工具桥仍待验证。
3. 验证已登录账户的真实配额窗口、各种运行时的登录流程及所需扩展。按下游需求接入，再用正式版本做干净安装测试。
