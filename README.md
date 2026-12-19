# ACP Client for Rust

一个独立的 Rust 客户端库，负责应用如何连接 Agent 和控制会话。当前可在 [ACP 官方 Rust SDK](https://github.com/agentclientprotocol/rust-sdk) 的 v1 连接上握手、新建和恢复会话。TS 版 [@yitom/acp-client 0.4.11](https://github.com/yitom486/acp-client/tree/v0.4.11) 继续供现有应用使用。

本地开发版本为 `0.1.0`，尚未发布。启用 `stdio` 后可启动本地 ACP Agent，在同一个会话中进行多轮流式文本对话。当前没有 Node 或 Python 绑定。架构与后续工作见[设计说明](docs/architecture.md)和[迁移清单](docs/migration.md)。

## 运行

使用 Rust 2024 工具链。首次运行由 Cargo 下载锁定依赖。示例在进程内连接两个官方 SDK 端点，不需要 Bun、模型密钥、外部 Agent 或本机凭据。

```sh
cargo run --locked --example in_process
```

预期输出为 `New -> Load (demo)`。示例 Agent 只声明了 load 能力。完整调用见 [examples/in_process.rs](examples/in_process.rs)。

## 运行本地 Agent

通常只需启用 `stdio`。用 [with_session](src/adapters/stdio/mod.rs) 指定受信任的可执行程序、绝对工作目录、打开方式和时限。回调中先保存 `conversation.opened().id`，随后调用 `prompt`，或传入取消信号并等待 `prompt_until` 返回。回调结束时 SDK 关闭连接并回收进程。不要在文本回调里执行阻塞操作。

下面的例子用仓库自带的测试进程，在 POSIX shell 中演示新建、连续提问和跨进程恢复。`test-agent` 仅用于测试。安装依赖后，运行测试进程无需模型服务或凭据。

```sh
cargo build --locked --features test-agent --bin acp-test-agent --example stdio
state=$(mktemp -d)
agent="$PWD/target/debug/acp-test-agent"
printf '第一轮\n第二轮\n' | target/debug/examples/stdio "$agent" "$state" normal
printf '第三轮\n' | ACP_RESTORE_ID=fixture-1 target/debug/examples/stdio "$agent" "$state" normal
```

[stdio 示例](examples/stdio.rs)把每行输入作为一轮，只将助手文本写到标准输出。打开方式、会话 ID 和停止原因写到标准错误。接入真实 Agent 时，程序会继承宿主环境，可自行联网、读取本地文件或产生模型费用。ACP 工作目录不提供系统隔离。当前客户端对协议内的权限请求一律回复取消。

## 使用已有连接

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
cargo test --locked --no-default-features
cargo clippy --all-targets --all-features --locked -- -D warnings
cargo test --all-targets --all-features --locked
cargo doc --no-deps --all-features --locked
```

Rust 测试直接读取[已提交的 TS 行为样本](tests/fixtures/session-open.json)。需要重新对照时，向[参考脚本](scripts/reference.mjs)传入已安装依赖的 TS v0.4.11 仓库路径。命令仅输出样本，便于先检查差异。

```sh
bun scripts/reference.mjs "$ACP_TS_ROOT" | diff -u tests/fixtures/session-open.json -
```
