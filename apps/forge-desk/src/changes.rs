//! User-triggered local preview. Never submit the diff to a model.
use anyhow::{Context, Result, bail, ensure};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{io::AsyncReadExt, process::Command, time::timeout};

const LIMIT: usize = 128 * 1024;

async fn git(program: &Path, root: &Path, args: &[&str]) -> Result<Option<String>> {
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
        if bytes.len() > LIMIT {
            child.kill().await?;
            bytes.truncate(LIMIT);
            bytes.extend_from_slice("\n… 预览已截断，请用 Git 查看全部变更。".as_bytes());
        } else if !child.wait().await?.success() {
            return Ok(None);
        }
        Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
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

pub fn read(root: &Path) -> Result<String> {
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
            let mut result = String::new();
            if run(&["rev-parse", "--verify", "--quiet", "HEAD"])
                .await?
                .is_some()
            {
                flags.extend(["HEAD", "--", "."]);
                result = git(&program, root, &flags)
                    .await?
                    .context("读取 Git 补丁失败")?;
            } else {
                let mut cached = flags.clone();
                cached.extend(["--cached", "--", "."]);
                flags.extend(["--", "."]);
                for (name, opts) in [("已暂存", cached), ("未暂存", flags)] {
                    let patch = git(&program, root, &opts)
                        .await?
                        .context("读取 Git 补丁失败")?;
                    if !patch.is_empty() {
                        result.push_str(&format!("【{name}】\n{patch}\n"));
                    }
                }
            }
            if !files.is_empty() {
                result.push_str(&format!("\n【未跟踪文件】\n{files}"));
            }
            if result.is_empty() {
                result.push_str("当前目录没有可显示的变更。");
            }
            ensure!(!result.contains('\0'), "无法预览二进制内容");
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
        assert!(changes.contains("+before") && changes.contains("+after"));
        assert!(changes.contains("notes") && !changes.contains("untracked content"));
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
        assert!(changes.contains("-before") && changes.contains("+after"));
        assert!(!changes.contains("+before"));
    }
}
