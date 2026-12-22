# Cargo 构建与发布

本仓库只发布 Rust 库 `acp-client`。TypeScript 包由独立仓库管理。Rust 的工作流不读取 `NPM_TOKEN`。

## 本地验证

从干净的 Git 工作树运行以下命令。默认构建不启用 CLI，TurnForge 使用 `runtimes`。

```sh
cargo build --locked --release --lib --features runtimes
cargo test --locked --all-targets --all-features
cargo publish --locked --registry crates-io --dry-run --features runtimes
cargo package --locked --features runtimes
```

演练需要访问 crates.io 索引。看到 `aborting upload due to dry run` 表示已跳过上传。这一步不验证令牌写权限。另行运行 `cargo package` 生成并校验 `target/package/acp-client-<版本>.crate`，工作流还会核对包内的 Git 提交号。

## GitHub Actions 演练

在 GitHub Actions 选择 [Prepare or publish crate](https://github.com/yitom486/acp-client-rs/actions/workflows/release.yml)，选择分支，输入与 `Cargo.toml` 一致的版本号，保持 `publish` 关闭。也可从仓库根目录运行以下命令。

```sh
gh workflow run release.yml --ref main -f version=0.1.1 -f publish=false
```

工作流复用 Linux 和 Windows CI，并在 Linux 单独运行 Cargo 发布演练。可从运行记录下载同名版本的校验包。演练产物仅用于检查。正式发布从指定标签的源码重新构建。

## 正式发布

1. 核对演练通过的提交、版本号和归档内容。确认目标版本尚未发布，仓库或 `crates-io` 环境已配置 `CARGO_REGISTRY_TOKEN`。首次发布需要允许创建新 crate 的凭据。
2. 从已验证的提交创建并推送匹配的版本标签，例如 `v0.1.1`。仅推送标签不会发包。
3. 在该标签上运行同一工作流，输入无前缀版本号并启用 `publish`。例如 `gh workflow run release.yml --ref v0.1.1 -f version=0.1.1 -f publish=true`。
4. 等待验证、打包和发布任务完成。只有发布步骤使用令牌。若上传后连接中断，先核对 [crates.io 版本记录](https://crates.io/crates/acp-client/versions)，避免重复提交。

版本发布后，TurnForge 可将路径依赖替换为 `acp-client = { version = "=0.1.1", default-features = false, features = ["runtimes"] }`。示例中的版本号需与实际发布版本一致。
