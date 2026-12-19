use anyhow::{Context, Result, ensure};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use turnforge::{Channel, Harness, Key, Turn};
use uuid::Uuid;

pub fn database() -> Result<PathBuf> {
    let dirs = directories::ProjectDirs::from("dev", "TurnForge", "ForgeDesk")
        .context("找不到用户数据目录")?;
    let root = dirs.data_local_dir();
    fs::create_dir_all(root)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(root, fs::Permissions::from_mode(0o700))?;
    }
    let db = root.join("sessions.sqlite");
    Harness::open(&db)?;
    Ok(db)
}

pub fn fresh_id() -> String {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    format!("{ms:020}-{}", Uuid::new_v4())
}
#[derive(Clone)]
pub struct Workspace {
    pub root: PathBuf,
    pub scope: String,
}
impl Workspace {
    pub fn open(path: &Path) -> Result<Self> {
        let root = path.canonicalize().context("无法打开工作区")?;
        ensure!(root.is_dir(), "请选择目录");
        let scope = root.to_str().context("工作区路径需要是 UTF-8")?.to_owned();
        ensure!(
            scope.len() <= 512 && scope.trim() == scope,
            "工作区路径过长或有首尾空格"
        );
        Ok(Self { root, scope })
    }
    pub fn key(&self, id: &str) -> Key {
        Key::new(&self.scope, "local", Channel::Topic, id)
    }
    pub fn name(&self) -> String {
        self.root
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&self.scope)
            .to_owned()
    }
    pub fn load(&self, db: &Path, selected: &str) -> Result<Snapshot> {
        let store = Harness::open(db)?;
        let mut names = store.list(&self.scope, "local", Channel::Topic)?;
        let pending = store.unfinished(&self.scope, "local", Channel::Topic)?;
        names.extend(pending.iter().map(|item| item.name.clone()));
        names.sort_unstable_by(|a, b| b.cmp(a));
        names.dedup();
        let mut sessions = Vec::new();
        let mut turns = Vec::new();
        for id in names {
            let history = store.history(&self.key(&id))?;
            let title = history
                .first()
                .map(|t| {
                    t.input
                        .trim()
                        .lines()
                        .next()
                        .unwrap_or("")
                        .chars()
                        .take(45)
                        .collect()
                })
                .unwrap_or_else(|| "未完成的任务".to_owned());
            if id == selected {
                turns = history;
            }
            sessions.push((id, title));
        }
        Ok(Snapshot {
            sessions,
            turns,
            pending: pending.iter().any(|p| p.name == selected),
        })
    }
}

#[derive(Default)]
pub struct Snapshot {
    pub sessions: Vec<(String, String)>,
    pub turns: Vec<Turn>,
    pub pending: bool,
}
