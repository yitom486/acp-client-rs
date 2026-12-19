//! User-triggered local preview. Never submit the diff to a model.
use anyhow::{Context, Result, bail, ensure};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{io::AsyncReadExt, process::Command, time::timeout};

const LIMIT: usize = 128 * 1024;

async fn git(program: &Path, root: &Path, args: &[&str]) -> Result<Option<Output>> {
    let mut command = Command::new(program);
    command
        .current_dir(root)
        .args([
            "--no-optional-locks",
            "--no-pager",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.quotePath=false",
        ])
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_EXTERNAL_DIFF",
    ] {
        command.env_remove(key);
    }
    #[cfg(windows)]
    command.creation_flags(0x08000000);
    let mut child = command.spawn().context("无法启动 Git")?;
    let mut stdout = child.stdout.take().unwrap().take((LIMIT + 1) as u64);
    let mut bytes = Vec::new();
    let result = timeout(Duration::from_secs(4), async {
        stdout.read_to_end(&mut bytes).await?;
        let truncated = bytes.len() > LIMIT;
        if truncated {
            child.kill().await?;
            bytes.truncate(LIMIT);
        } else if !child.wait().await?.success() {
            return Ok(None);
        }
        Ok(Some(Output {
            text: String::from_utf8_lossy(&bytes).into_owned(),
            truncated,
        }))
    })
    .await;
    match result {
        Ok(r) => r,
        Err(_) => {
            let _ = child.kill().await;
            bail!("读取 Git 变更超时")
        }
    }
}

struct Output {
    text: String,
    truncated: bool,
}
pub struct Section {
    pub name: &'static str,
    pub content: Body,
    pub truncated: bool,
}
pub enum Body {
    Files(Vec<gpui_kit::component::diff::DiffFile>),
    Text(String),
}
fn push_patch(result: &mut Vec<Section>, name: &'static str, output: Output) -> Result<()> {
    use gpui_kit::component::diff::{DiffFile, DiffParseOptions};
    let Output { text, truncated } = output;
    if text.is_empty() {
        return Ok(());
    }
    ensure!(!text.contains('\0'), "无法预览二进制内容");
    let content =
        match DiffFile::parse_with(&text, DiffParseOptions::new().truncated_hunks(truncated)) {
            Ok(files) if !files.is_empty() => Body::Files(files),
            _ => Body::Text(format!("此补丁无法结构化显示，以下为原始内容。\n\n{text}")),
        };
    result.push(Section {
        name,
        content,
        truncated,
    });
    Ok(())
}
pub fn read(root: &Path) -> Result<Vec<Section>> {
    let program =
        acp_client::adapters::runtime::find_program("git").context("未找到 Git，请检查 PATH。")?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let run = |args| git(&program, root, args);
            let files = run(&["ls-files", "--others", "--exclude-standard", "--", "."])
                .await?
                .context("无法读取 Git 工作区，请确认目录属于受信任的仓库。")?;
            let mut flags = vec![
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "--relative",
                "--ignore-submodules=all",
            ];
            let mut result = Vec::new();
            if run(&["rev-parse", "--verify", "--quiet", "HEAD"])
                .await?
                .is_some()
            {
                flags.extend(["HEAD", "--", "."]);
                let patch = git(&program, root, &flags)
                    .await?
                    .context("读取 Git 补丁失败")?;
                push_patch(&mut result, "工作区", patch)?;
            } else {
                let mut cached = flags.clone();
                cached.extend(["--cached", "--", "."]);
                flags.extend(["--", "."]);
                for (name, opts) in [("已暂存", cached), ("未暂存", flags)] {
                    let patch = git(&program, root, &opts)
                        .await?
                        .context("读取 Git 补丁失败")?;
                    push_patch(&mut result, name, patch)?;
                }
            }
            if !files.text.is_empty() {
                result.push(Section {
                    name: "未跟踪文件",
                    content: Body::Text(format!("未跟踪文件（仅列出路径）\n\n{}", files.text)),
                    truncated: files.truncated,
                });
            }
            Ok(result)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, process::Command as Git};

    #[test]
    fn preview_staged_unstaged_and_untracked() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path();
        assert!(read(path).is_err());
        let run = |args: &[&str]| {
            assert!(
                Git::new("git")
                    .args(args)
                    .current_dir(path)
                    .status()
                    .unwrap()
                    .success()
            )
        };
        run(&["init", "-q"]);
        fs::write(path.join("lib.rs"), "before\n").unwrap();
        run(&["add", "lib.rs"]);
        fs::write(path.join("lib.rs"), "after\n").unwrap();
        fs::write(path.join("notes"), "untracked content").unwrap();
        let changes = read(path).unwrap();
        assert_eq!(
            changes.iter().map(|s| s.name).collect::<Vec<_>>(),
            ["已暂存", "未暂存", "未跟踪文件"]
        );
        assert!(matches!(&changes[0].content,Body::Files(files) if files.len()==1));
        assert!(matches!(&changes[1].content,Body::Files(files) if files.len()==1));
        assert!(
            matches!(&changes[2].content,Body::Text(text) if text.contains("notes")&&!text.contains("untracked content"))
        );
        run(&[
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=.git/no-hooks",
            "commit",
            "-qm",
            "init",
        ]);
        let changes = read(path).unwrap();
        assert_eq!(changes.len(), 2);
        assert_eq!(changes[0].name, "工作区");
        let Body::Files(files) = &changes[0].content else {
            panic!("expected a structured diff")
        };
        assert_eq!(files.len(), 1);
        assert_eq!((files[0].additions(), files[0].deletions()), (1, 1));
        let lines = files[0]
            .source_lines()
            .map(|(_, s)| s.as_ref())
            .collect::<Vec<&str>>();
        assert!(lines.contains(&"before") && lines.contains(&"after"));
        fs::write(path.join("lib.rs"), "long changed line\n".repeat(10000)).unwrap();
        let changes = read(path).unwrap();
        assert!(changes[0].truncated);
        assert!(matches!(&changes[0].content,Body::Files(files) if files.len()==1));
    }
}
