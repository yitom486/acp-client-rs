# ACP Client for Rust

一个独立的 Rust 客户端库，负责应用如何连接 Agent 和控制会话。当前可在 [ACP 官方 Rust SDK](https://github.com/agentclientprotocol/rust-sdk) 的 v1 连接上握手、新建和恢复会话。TS 版 [@yitom/acp-client 0.4.11](https://github.com/yitom486/acp-client/tree/v0.4.11) 继续供现有应用使用。

本地开发版本为 `0.1.0`，尚未发布。当前没有模型调用、CLI 进程管理、Node 或 Python 绑定。架构与后续工作见[设计说明](docs/architecture.md)和[迁移清单](docs/migration.md)。

## 运行

使用 Rust 2024 工具链。首次运行由 Cargo 下载锁定依赖。示例在进程内连接两个官方 SDK 端点，不需要 Bun、模型密钥、外部 Agent 或本机凭据。

```sh
cargo run --locked --example in_process
```

预期输出为 `New -> Load (demo)`。示例 Agent 只声明了 load 能力。完整调用见 [examples/in_process.rs](examples/in_process.rs)。

## 使用方式

1. 宿主通过官方 SDK 的 `Client.v1().connect_with` 建立连接，设定整个操作的时限。
2. 在回调中用 `AcpV1::initialize(cx)` 取得该连接的能力快照。
3. 将适配器、宿主批准的绝对工作目录和 `OpenMode` 传给 `open_session`。返回值包含会话 ID 和实际成功的操作。

| 调用意图 | 行为 |
| --- | --- |
| `New` | 只调用一次 `session/new` |
| `RestoreOnly(id)` | 按能力依次尝试 resume、load，无法恢复则返回错误 |
| `RestoreOrCreate(id)` | 只有没有可用恢复方法、方法缺失或资源不存在时，才允许改为新建 |

鉴权失败、请求取消、会话 ID 不符或结果不确定时立即停止。宿主须妥善处理超时后结果未知的创建请求。

## 验证

```sh
cargo fmt --all --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --all-targets --locked
cargo doc --no-deps --locked
```

Rust 测试直接读取[已提交的 TS 行为样本](tests/fixtures/session-open.json)。需要重新对照时，向[参考脚本](scripts/reference.mjs)传入已安装依赖的 TS v0.4.11 仓库路径。命令仅输出样本，便于先检查差异。

```sh
bun scripts/reference.mjs "$ACP_TS_ROOT" | diff -u tests/fixtures/session-open.json -
```
