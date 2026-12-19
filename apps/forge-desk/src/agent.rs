//! TurnForge owns dispatch and durable receipts. The ACP adapter owns the child.
use acp_client::{
    OpenMode,
    adapters::codex::{self, ToolActivity},
};
use std::{
    path::PathBuf,
    rc::Rc,
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};
use tokio::{
    runtime::Runtime,
    sync::{mpsc, watch},
};
use turnforge::{Harness, Key, ports};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("会话存储失败 · {0}")]
    Storage(#[from] turnforge::Error),
    #[error("Codex · {0}")]
    Agent(#[from] acp_client::Error),
    #[error("任务线程启动失败 · {0}")]
    Worker(#[from] std::io::Error),
}
impl ports::RuntimeError for Error {
    fn is_cancelled(&self) -> bool {
        matches!(self, Self::Agent(acp_client::Error::Cancelled))
    }
}

#[derive(Default)]
pub struct Progress {
    pub status: String,
    pub text: String,
}
// Coalesce wakeups, never text. A synchronous Codex callback must not
// block waiting for the UI, including when the window is closing.
#[derive(Clone)]
struct Feed {
    pending: Arc<Mutex<Progress>>,
    wake: mpsc::Sender<()>,
}
impl Feed {
    fn update(&self, write: impl FnOnce(&mut Progress)) {
        write(&mut self.pending.lock().unwrap());
        let _ = self.wake.try_send(());
    }
}

#[derive(Clone)]
struct Engine {
    io: Rc<Runtime>,
    program: PathBuf,
    cwd: PathBuf,
    write: bool,
    stop: watch::Receiver<bool>,
    feed: Feed,
}
struct Session {
    engine: Engine,
    chat: codex::Conversation,
}

impl ports::Runtime for Engine {
    type Error = Error;
    type Session = Session;
    fn profile(&self) -> &str {
        "codex-app-server"
    }
    fn check_cancelled(&self) -> Result<(), Error> {
        if *self.stop.borrow() {
            return Err(acp_client::Error::Cancelled.into());
        }
        Ok(())
    }
    fn open(&self, resume: Option<&str>) -> Result<Session, Error> {
        self.check_cancelled()?;
        let feed = self.feed.clone();
        let mut config = codex::Config::default().with_tool_events(move |event| {
            let label = match event.activity {
                ToolActivity::Started(info) => match info.kind.as_str() {
                    "commandExecution" => "运行命令",
                    "fileChange" => "修改工作区文件",
                    "webSearch" => "搜索资料",
                    _ => "调用工具",
                },
                ToolActivity::Completed(_) => "继续处理",
                _ => return,
            };
            feed.update(|p| p.status = label.into());
        });
        config.program = self.program.clone();
        config.limits.setup = Duration::from_secs(20);
        config.limits.turn = Duration::from_secs(600);
        config.sandbox = if self.write {
            codex::Sandbox::WorkspaceWrite
        } else {
            codex::Sandbox::ReadOnly
        };
        // Never request escalation. Codex is confined to the selected sandbox.
        config.approval = codex::ApprovalPolicy::Never;
        let mode = resume.map_or(OpenMode::New, OpenMode::RestoreOnly);
        let chat = self
            .io
            .block_on(codex::Conversation::open(config, &self.cwd, mode))?;
        self.feed
            .update(|p| p.status = format!("{} 正在处理", chat.model()));
        Ok(Session {
            engine: self.clone(),
            chat,
        })
    }
}

impl ports::Session for Session {
    type Error = Error;
    fn id(&self) -> &str {
        &self.chat.opened().id
    }
    fn run(&mut self, input: &str) -> Result<String, Error> {
        let engine = &mut self.engine;
        let mut out = String::new();
        engine.io.block_on(self.chat.prompt_until(
            input,
            async {
                let _ = engine.stop.wait_for(|stopped| *stopped).await;
            },
            |chunk| {
                out.push_str(chunk);
                engine.feed.update(|p| p.text.push_str(chunk));
            },
        ))?;
        Ok(out)
    }
    fn close(self) -> Result<(), Error> {
        self.engine.io.block_on(self.chat.disconnect())?;
        Ok(())
    }
}

pub struct Request {
    pub db: PathBuf,
    pub cwd: PathBuf,
    pub key: Key,
    pub program: PathBuf,
    pub write: bool,
    pub input: String,
    pub id: String,
}
impl Request {
    fn dispatch(self, stop: watch::Receiver<bool>, feed: Feed) -> Result<String, Error> {
        let io = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let engine = Engine {
            io: Rc::new(io),
            program: self.program,
            cwd: self.cwd,
            write: self.write,
            stop,
            feed,
        };
        Harness::open(self.db)?.ask(&self.key, &self.id, &self.input, &engine)
    }
}

pub struct Job {
    stop: watch::Sender<bool>,
    pending: Arc<Mutex<Progress>>,
    join: Option<thread::JoinHandle<Result<String, Error>>>,
}
impl Job {
    pub fn start(request: Request) -> std::io::Result<(Self, mpsc::Receiver<()>)> {
        let (stop, cancel) = watch::channel(false);
        let (wake, events) = mpsc::channel(1);
        let pending = Arc::new(Mutex::new(Progress::default()));
        let updates = Feed {
            pending: pending.clone(),
            wake,
        };
        let join = thread::Builder::new()
            .name("forge-turn".into())
            .spawn(move || request.dispatch(cancel, updates))?;
        Ok((
            Self {
                stop,
                pending,
                join: Some(join),
            },
            events,
        ))
    }
    pub fn cancel(&self) {
        self.stop.send_replace(true);
    }
    pub fn progress(&self) -> Progress {
        std::mem::take(&mut *self.pending.lock().unwrap())
    }
    #[cfg(test)]
    pub fn done(&self) -> bool {
        self.join.as_ref().is_none_or(|j| j.is_finished())
    }
    pub fn finish(mut self) -> Result<String, String> {
        self.join
            .take()
            .unwrap()
            .join()
            .map_err(|_| "任务线程异常退出，请检查会话状态。".to_string())?
            .map_err(|e| match e {
                Error::Agent(acp_client::Error::Cancelled) => {
                    "已停止。已经写入的文件会保留。".into()
                }
                Error::Agent(acp_client::Error::CancelUnconfirmed) => {
                    "无法确认停止，请检查工作区和原 Codex 线程。".into()
                }
                Error::Agent(acp_client::Error::AuthenticationRequired) => {
                    "请先在终端运行 codex login 登录。".into()
                }
                e => e.to_string(),
            })
    }
}
impl Drop for Job {
    fn drop(&mut self) {
        if let Some(join) = self.join.take() {
            self.cancel();
            let _ = join.join();
        }
    }
}
