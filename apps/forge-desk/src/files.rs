//! Workspace paths are relative to the canonical root. Never follow a link
//! introduced after the tree was scanned or save over an externally edited file.
use anyhow::{Context, Result, ensure};
use ignore::WalkBuilder;
use std::{
    fs,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
};

const LIMIT: usize = 1024 * 1024;

pub struct Entry {
    pub path: PathBuf,
    pub folder: bool,
}

pub fn scan(root: &Path) -> Result<(Vec<Entry>, bool)> {
    let mut entries = Vec::new();
    let mut incomplete = false;
    let walk = WalkBuilder::new(root)
        .hidden(false)
        .follow_links(false)
        .max_depth(Some(32))
        .require_git(false)
        .sort_by_file_path(|a, b| a.cmp(b))
        .filter_entry(|e| {
            e.depth() == 0
                || !matches!(
                    e.file_name().to_str(),
                    Some(".git" | "target" | "node_modules" | ".tele_bot_uploads")
                )
        })
        .build();
    for item in walk {
        let Ok(entry) = item else {
            incomplete = true;
            continue;
        };
        if entry.depth() == 0 {
            continue;
        }
        let Some(kind) = entry.file_type() else {
            continue;
        };
        if !(kind.is_file() || kind.is_dir()) {
            continue;
        }
        let path = entry.path().strip_prefix(root)?;
        if path.to_str().is_none() {
            incomplete = true;
            continue;
        }
        if entries.len() >= 6000 {
            incomplete = true;
            break;
        }
        if entry.depth() == 32 && kind.is_dir() {
            incomplete = true;
        }
        entries.push(Entry {
            path: path.to_owned(),
            folder: kind.is_dir(),
        });
    }
    Ok((entries, incomplete))
}

#[derive(Debug)]
pub struct Document {
    pub path: PathBuf,
    pub original: String,
    crlf: bool,
}
fn resolve(root: &Path, path: &Path) -> Result<PathBuf> {
    let mut full = root.to_owned();
    ensure!(root.canonicalize()? == root, "工作区位置已改变，请重新打开");
    for part in path.components() {
        let Component::Normal(name) = part else {
            anyhow::bail!("无效的相对路径")
        };
        full.push(name);
        ensure!(!full.symlink_metadata()?.is_symlink(), "不跟随符号链接");
    }
    ensure!(
        full.is_file() && full.canonicalize()?.starts_with(root),
        "请选择工作区内的普通文件"
    );
    Ok(full)
}

impl Document {
    pub fn open(root: &Path, path: &Path) -> Result<Self> {
        let full = resolve(root, path)?;
        let mut bytes = Vec::new();
        fs::File::open(full)?
            .take((LIMIT + 1) as u64)
            .read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= LIMIT, "仅支持 1 MiB 以内的文本文件");
        ensure!(!bytes.contains(&0), "无法编辑二进制文件");
        let text = String::from_utf8(bytes).context("文件不是 UTF-8 文本")?;
        let crlf = text.contains("\r\n");
        ensure!(
            !crlf || text.matches("\r\n").count() == text.matches('\n').count(),
            "暂不编辑混合换行格式的文件"
        );
        let original = if crlf {
            text.replace("\r\n", "\n")
        } else {
            text
        };
        Ok(Self {
            path: path.into(),
            original,
            crlf,
        })
    }
    pub fn save(&mut self, root: &Path, value: &str) -> Result<()> {
        let full = resolve(root, &self.path)?;
        let perms = full.metadata()?.permissions();
        ensure!(!perms.readonly(), "文件为只读");
        let mut draft = tempfile::NamedTempFile::new_in(full.parent().context("没有父目录")?)?;
        let text = if self.crlf {
            value.replace('\n', "\r\n")
        } else {
            value.into()
        };
        ensure!(
            text.len() <= LIMIT && !text.contains('\0'),
            "内容超过 1 MiB 或含有空字节"
        );
        draft.write_all(text.as_bytes())?;
        draft.as_file().set_permissions(perms)?;
        draft.as_file().sync_all()?;
        let current = Self::open(root, &self.path)?;
        ensure!(
            current.original == self.original && current.crlf == self.crlf,
            "磁盘文件已被修改，保存已阻止。请先复制你的修改，再重新载入。"
        );
        draft.persist(full)?;
        self.original = value.into();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn respects_ignores_and_detects_conflicts() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::write(root.join(".gitignore"), "cache/\n").unwrap();
        fs::create_dir(root.join("cache")).unwrap();
        fs::write(root.join("cache/hidden"), "hidden").unwrap();
        let path = Path::new("test.rs");
        fs::write(root.join(path), "// before\r\n").unwrap();
        assert!(
            !scan(&root)
                .unwrap()
                .0
                .iter()
                .any(|e| e.path.starts_with("cache"))
        );
        let mut doc = Document::open(&root, path).unwrap();
        doc.save(&root, "// changed\n").unwrap();
        assert_eq!(fs::read(root.join(path)).unwrap(), b"// changed\r\n");
        fs::write(root.join(path), "external").unwrap();
        assert!(doc.save(&root, "overwrite").is_err());
        assert_eq!(fs::read(root.join(path)).unwrap(), b"external");
        assert!(Document::open(&root, Path::new("../other")).is_err());
        fs::write(root.join(path), b"a\0b").unwrap();
        assert!(Document::open(&root, path).is_err());
        #[cfg(unix)]
        {
            let link = root.join("alias");
            std::os::unix::fs::symlink(root.join(path), &link).unwrap();
            assert!(resolve(&root, Path::new("alias")).is_err());
        }
    }
}
