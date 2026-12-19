# TS → Rust 迁移清单

TS 基线为 [v0.4.11 · af62a74](https://github.com/yitom486/acp-client/tree/af62a744c69640f4ab2e997483eee4898bcba584)。TS 正常维护，Rust 侧不链接任何开发机私有路径。这里的状态只代表 Rust 新库。

## 现有证据

- [会话行为对照](../tests/session_contract.rs)使用 [TS 会话函数](https://github.com/yitom486/acp-client/blob/v0.4.11/src/application/session-open.ts)和受控请求生成的 10 组样本，逐项核对调用顺序、成功或失败、最终 ID 和方法。失败分类另按 Rust 规则断言。TS 端未启动真实 Agent。
- [SDK 互通](../tests/acp_v1.rs)让官方 v1 Client 和受控 Agent 完成握手、新建、恢复、方法缺失后加载、认证失败与取消。该组测试完全在进程内执行。
- [stdio 集成测试](../tests/stdio.rs)启动[脚本化 Rust 子进程](../tests/fixtures/agent.rs)，核对协议顺序、回放隔离、权限拒绝、取消确认、超时、进程崩溃与重连。子进程持有文件锁，测试在连接结束后确认锁已释放。
- Linux 本机互通已用 AgentPools 的独立测试 Agent 完成两轮。另用 OpenCode 2.5.1 的 `opencode acp` 连接本地模拟模型，完成新建、两轮输出、进程退出、同 ID 恢复和第三轮输出。第三次提问发给模拟模型的请求仍含前两轮提问，宿主只收到新回答。没有验证真实模型、账号、计费或工具执行。Windows 只做过交叉编译检查，Android 只检查默认库配置。
- 有意收紧的行为包括拒绝空白恢复 ID，未知错误或 ID 不符时停止，禁用隐式重试。TS 还支持瞬时失败重试、MCP 和厂商扩展。这些能力需要单独对照，不能从当前样本推断完整等价。

## 交付顺序

| 阶段 | 状态 | 验收条件 |
| --- | --- | --- |
| 1. 核心会话 | 单会话完成 | 新建、严格恢复、显式允许新建、历史隔离和连接关闭已覆盖。多会话并发由宿主另行验证 |
| 2. 标准 ACP 对话 | 文本链路已验证 | 受控进程验证多轮流式文本、取消、超时、断线后不重发和进程回收。仍需各平台原生实测与非文本事件支持 |
| 3. 宿主能力与 MCP | 待实现 | 审批、用户提问和自动模式分开处理。验证工作区约束、工具归属、断线后重新发现，以及工具缺失时不静默降级 |
| 4. 原生适配器 | 待实现 | 对照 Codex App Server 的持久线程、模型配置、恢复与撤销。独立对照 Claude CLI 的双向 stream-json。按可验证能力开放功能 |
| 5. 下游接入 | 待实现 | AgentPools 先验证长短会话和取消回收，TurnForge 验证恢复与审批，LexDistill 验证主聊、专题和导入隔离 |
| 6. 分发与替换 | 待决策 | 分平台实测干净安装、新进程启动、内存、首个事件、吞吐和包大小。按真实需要提供 Node 或 Python 绑定。下游用正式版本逐个切换，保留回退路径 |

## 运行时取舍

| TS 入口 | 初步安排 |
| --- | --- |
| `codex-native` | 第一优先的原生接入。先核对已有 AgentPools 实现的能力和会话清理语义 |
| `claude-native` | 保留 CLI 方向，独立验证权限、恢复和版本兼容 |
| `opencode`、`opencode-v2`、`deepseek`、`gemini`、`copilot`、`cursor-cli`、`antigravity-cli`、自定义运行时 | 逐项验证实际启动命令、登录方式、传输协议和能力，不凭名称宣称兼容 |
| `pi-native` | 单独评估原生协议和控制能力 |
| `codex-acp`、`claude`、`agy`、`claude-sdk` | 首版不内置旧桥或可选 JS SDK。当前 TS 调用方与默认值不变，迁移前核对 DawnSight 等项目的回退路径 |

宿主显式指定外部工具链和输入内容。客户端不会自动选择供应商或下载 CLI。外部 Agent 如何调用模型由其自身配置决定。
