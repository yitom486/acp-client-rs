# ForgeDesk

基于 TurnForge 的原生编程客户端，当前为开发预览版。GPUI Kit 负责界面，TurnForge v0.1.4 管理会话、请求去重和执行状态，同仓 Rust ACP Client 通过 stdio 启动 Codex App Server。应用不依赖 Bun 网关、Node 桥接或常驻的自建后台。

## 启动

使用带图形桌面的电脑。将可信的 `codex` 可执行程序和 Git 加入 PATH，先在终端确认 Codex 能正常工作。需要登录时运行 `codex login`。模型、服务商与鉴权由 Codex CLI 的配置决定。窗口中的检测提示只表示能找到程序。

在仓库根目录使用稳定版 Rust 执行以下命令。首次构建需要下载依赖，Linux 还需安装[构建工作流](../../.github/workflows/forge-desk.yml)列出的开发库，并提供 X11 或 XWayland、图形驱动和中文字体。

```sh
cargo run --locked --manifest-path apps/forge-desk/Cargo.toml -- "$PWD"
```

省略路径可在窗口里选择目录。只打开受信任的项目。左侧新建对话或选择已有记录。右下角点发送，也可按 Ctrl+Enter，macOS 可按 ⌘+Enter。三个快捷入口只填入任务草稿。

- 每次打开项目、新建或切换会话时默认只读。点击输入框下方的权限按钮切换到工作区可写。Codex 可在所选沙箱允许的范围内执行命令，权限策略为 `never`，不发起提权审批。只读仍然允许读取代码，模型请求可能把内容发送给配置的服务商。不要输入凭据。
- 回复按片段渲染 Markdown，有语言标记的代码块使用 Syntect 高亮。上滑阅读时暂停自动跟随，滚回底部后继续跟随。复制回复可取得当前已收到的 Markdown 原文。
- 点击输入框下方的模型按钮，按需查询可用模型和推理强度。选择从下一轮生效，当前打开的对话继续使用，切换会话后交回 Codex 决定。发送前校验模型是否可用，完成后核对服务端回报。若核对失败，界面提示并保留已完成的回复，不重发任务。
- 最近一轮回复上方可展开工具调用，查看最多 64 项的执行顺序、状态和文件变更数量。不会展示工具的原始命令、参数和输出。上下文占用按服务端最近一次模型调用的 Token 数及窗口大小估算，不代表账户余额。时间线和上下文仅保存在当前窗口，下一轮开始或切换会话就会清空。
- 每次只运行一个任务。单次输入上限为 1 MiB，连接超时为 20 秒，单轮时限为 10 分钟。点击停止会请求中断，已落盘的改动不会回滚。状态不确定时暂停该会话，先核对工作区，再决定是否开新会话。不要直接重发可能已执行的任务。
- 点击右上角查看变更。预览使用本地 Git，显示当前目录相对 HEAD 的已跟踪变更，未跟踪文件仅列出路径。首次提交前分开显示暂存和未暂存内容。包含原有修改，忽略子模块，不自动发送给模型。支持统一和并排视图，按文件折叠。每条 Git 命令最多等待 4 秒，预览上限为 128 KiB，超出时提示截断。解析失败的补丁以原文显示。
- 在同一项目打开已有会话，下一次发送会恢复原 Codex 线程。每轮结束后断开子进程。原线程丢失时不会自动创建替代线程。工作区由规范化后的绝对路径区分，移动目录后会出现新的会话列表。
- 会话文本由 TurnForge 保存在用户本地数据目录的 `sessions.sqlite`，Linux 默认路径为 `~/.local/share/forgedesk/sessions.sqlite`。数据库没有应用层加密。Codex 另行管理自己的线程文件。删除本地数据库不会删除 Codex 的历史。

## 验证

从仓库根目录执行。测试替身只在临时目录中运行，无需真实登录。

```sh
cargo build --locked --features test-agent,codex --bin codex-test-server
cd apps/forge-desk
cargo fmt --all --check
cargo clippy --all-targets --locked -- -D warnings
FORGEDESK_TEST_CODEX="$PWD/../../target/debug/codex-test-server" cargo test --locked -- --include-ignored
```

Windows 对应测试程序名为 `codex-test-server.exe`。三端 CI 生成可执行文件，尚未提供签名安装包。发布前需分别在干净桌面验证目录选择、真实模型、中文输入、停止任务和重启恢复。
