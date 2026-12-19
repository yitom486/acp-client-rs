//! Integration probe only. One ACP connection per worker and identity, no production bindings.
mod approvals;
use acp_client::{Error, OpenMode, adapters::stdio};
use agentpools::{
    AgentBackend, AgentPool, AgentSession, CancellationToken, PoolConfig, ShutdownMode, TaskError,
};
use std::{
    fs,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Notify;
use turnforge::{Channel, Harness, Key, Start};

#[derive(Debug)]
enum Failure {
    Agent(Error),
    Store(turnforge::Error),
}
impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self::Agent(error)
    }
}
impl From<turnforge::Error> for Failure {
    fn from(error: turnforge::Error) -> Self {
        Self::Store(error)
    }
}

struct Backend;
struct Worker {
    active: Option<(Key, stdio::Connection)>,
    runtime: tokio::runtime::Runtime,
    dir: PathBuf,
}
type Job = (Channel, &'static str, &'static str);

impl AgentBackend for Backend {
    type Config = PathBuf;
    type Request = Job;
    type Response = String;
    type Error = Failure;
    type Session = Worker;
    fn open(&self, dir: &PathBuf) -> Result<Worker, Failure> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        Ok(Worker {
            active: None,
            runtime,
            dir: dir.clone(),
        })
    }
}

fn key(channel: Channel) -> Key {
    Key::new("workspace", "learner", channel, "reading")
}

impl Worker {
    fn connect(&mut self, key: Key, resume: Option<&str>) -> Result<(), Failure> {
        if let Some((owner, connection)) = &self.active
            && owner.parts() == key.parts()
            && Some(connection.opened().id.as_str()) == resume
        {
            return Ok(());
        }
        self.close()?;
        let agent = stdio::AcpAgentConfig::new("node")
            .arg(std::env::var("TURNFORGE_TEST_AGENT").unwrap())
            .arg(self.dir.to_str().unwrap());
        let limits = stdio::Limits {
            setup: Duration::from_secs(5),
            turn: Duration::from_secs(10),
            ..Default::default()
        };
        let mode = resume.map_or(OpenMode::New, OpenMode::RestoreOnly);
        let connection = self
            .runtime
            .block_on(stdio::Connection::open(agent, &self.dir, mode, limits))?;
        self.active = Some((key, connection));
        Ok(())
    }
}

impl AgentSession<Job, String, Failure> for Worker {
    fn run(
        &mut self,
        (channel, request, input): Job,
        cancel: &CancellationToken,
    ) -> Result<String, Failure> {
        let mut store = Harness::open(self.dir.join("test.sqlite"))?;
        let owner = key(channel);
        let (ticket, resume) = match store.begin(&owner, "test-peer", request, input)? {
            Start::Replay { output } => return Ok(output),
            Start::Ready { ticket, resume } => (ticket, resume),
        };
        if let Err(error) = self.connect(owner, resume.as_deref()) {
            store.cancel_open(&ticket)?;
            return Err(error);
        }
        let connection = &mut self.active.as_mut().unwrap().1;
        if let Err(error) = store.bind(&ticket, &connection.opened().id) {
            store.cancel_open(&ticket)?;
            return Err(error.into());
        }
        let wake = Arc::new(Notify::new());
        let signal = wake.clone();
        let _registration = cancel.register(move || signal.notify_one());
        let mut out = String::new();
        let result = self.runtime.block_on(connection.run(async |chat| {
            chat.prompt_until(input, wake.notified(), |s| out.push_str(s))
                .await
        }));
        match result {
            Ok(stdio::StopReason::EndTurn) => {
                store.complete(&ticket, &out)?;
                Ok(out)
            }
            Err(Error::Cancelled) => {
                self.close()?;
                store.confirm_cancel(&ticket)?;
                Err(Error::Cancelled.into())
            }
            // Leave ambiguous delivery pending. The host must reconcile it.
            Err(error) => Err(error.into()),
            Ok(_) => Err(Error::TurnFailed.into()),
        }
    }
    fn close(&mut self) -> Result<(), Failure> {
        let Some((_, mut connection)) = self.active.take() else {
            return Ok(());
        };
        self.runtime
            .block_on(async {
                let closed = connection.run(async |chat| chat.close().await).await;
                let stopped = connection.disconnect().await;
                match closed {
                    Err(Error::SessionClosed | Error::MethodNotFound) => stopped,
                    _ => closed.and(stopped),
                }
            })
            .map_err(Failure::from)
    }
}

fn wait_for_prompt(dir: &std::path::Path) {
    let start = Instant::now();
    while !dir.join("waiting").exists() {
        assert!(
            start.elapsed() < Duration::from_secs(6),
            "peer never received the request"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn separate_leases_resume_one_topic_and_cancel_only_the_main_conversation() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let mut pool = AgentPool::new(
        Backend,
        dir.to_path_buf(),
        PoolConfig {
            workers: 2,
            max_queued: 2,
        },
    )
    .unwrap();
    let mut topic = pool.acquire().unwrap();
    assert_eq!(
        topic.ask((Channel::Topic, "one", "first")).unwrap(),
        "first"
    );
    topic.finish_and_reset().unwrap();
    let mut main = pool.acquire().unwrap();
    let mut topic = pool.acquire().unwrap();
    let token = CancellationToken::default();
    let job = main
        .start_ask_with_cancellation((Channel::Main, "hold", "wait"), token.clone())
        .unwrap();
    wait_for_prompt(dir);
    assert_eq!(
        topic.ask((Channel::Topic, "two", "second")).unwrap(),
        "first|second"
    );
    token.cancel();
    assert!(matches!(
        job.wait(),
        Err(TaskError::Cancelled
            | TaskError::Run {
                source: Failure::Agent(Error::Cancelled),
                close: None
            })
    ));
    let before = fs::read_to_string(dir.join("calls")).unwrap();
    assert_eq!(
        topic.ask((Channel::Topic, "two", "second")).unwrap(),
        "first|second"
    );
    assert_eq!(before, fs::read_to_string(dir.join("calls")).unwrap());
    assert_eq!(main.ask((Channel::Main, "three", "main")).unwrap(), "main");
    main.finish().unwrap();
    topic.finish().unwrap();
    let report = pool.shutdown(ShutdownMode::Drain);
    assert_eq!(report.panicked_workers, 0);
    assert!(report.close_errors.is_empty());
    let store = Harness::open(dir.join("test.sqlite")).unwrap();
    let replies = |ch| {
        store
            .history(&key(ch))
            .unwrap()
            .into_iter()
            .map(|t| t.output)
            .collect::<Vec<_>>()
    };
    assert_eq!(replies(Channel::Main), ["main"]);
    assert_eq!(replies(Channel::Topic), ["first", "first|second"]);
    let log = fs::read_to_string(dir.join("calls")).unwrap();
    for (method, count) in [
        ("session/new", 2),
        ("session/load", 2),
        ("session/prompt", 4),
        ("session/cancel", 1),
    ] {
        assert_eq!(log.matches(method).count(), count, "{method}");
    }
}

#[test]
fn same_lease_reuses_one_process_and_saturation_never_starts_a_peer() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let mut pool = AgentPool::new(
        Backend,
        dir.to_path_buf(),
        PoolConfig {
            workers: 1,
            max_queued: 1,
        },
    )
    .unwrap();
    let mut lease = pool.acquire().unwrap();
    let queued = pool.request_lease().unwrap();
    assert!(matches!(
        pool.request_lease(),
        Err(agentpools::AcquireError::QueueFull)
    ));
    assert_eq!(pool.status().queued, 1);
    assert_eq!(lease.ask((Channel::Topic, "1", "first")).unwrap(), "first");
    assert_eq!(
        lease.ask((Channel::Topic, "2", "second")).unwrap(),
        "first|second"
    );
    let processes = || {
        fs::read_to_string(dir.join("processes"))
            .unwrap()
            .lines()
            .count()
    };
    assert_eq!(processes(), 1, "same topic started another ACP process");
    assert!(
        !fs::read_to_string(dir.join("calls"))
            .unwrap()
            .contains("session/load")
    );
    lease.finish_and_reset().unwrap();
    let mut next = queued.wait().unwrap();
    assert_eq!(
        next.ask((Channel::Topic, "3", "third")).unwrap(),
        "first|second|third"
    );
    assert_eq!(processes(), 2);
    assert_eq!(next.ask((Channel::Main, "4", "main")).unwrap(), "main");
    assert_eq!(processes(), 3);
    next.finish().unwrap();
    let report = pool.shutdown(ShutdownMode::Drain);
    assert_eq!(report.panicked_workers, 0);
    assert!(report.close_errors.is_empty());
    let log = fs::read_to_string(dir.join("calls")).unwrap();
    assert_eq!(log.matches("session/load").count(), 1);
    assert_eq!(log.matches("session/close").count(), 3);
}

#[test]
fn late_completion_quarantines_the_receipt_and_releases_the_worker() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let mut pool = AgentPool::new(
        Backend,
        dir.to_path_buf(),
        PoolConfig {
            workers: 1,
            max_queued: 1,
        },
    )
    .unwrap();
    let mut lease = pool.acquire().unwrap();
    let token = CancellationToken::default();
    let job = lease
        .start_ask_with_cancellation((Channel::Main, "late-id", "late"), token.clone())
        .unwrap();
    wait_for_prompt(dir);
    token.cancel();
    assert!(matches!(
        job.wait(),
        Err(TaskError::Run {
            source: Failure::Agent(Error::CancelUnconfirmed),
            close: None
        })
    ));
    let mut store = Harness::open(dir.join("test.sqlite")).unwrap();
    let main = key(Channel::Main);
    let pending = store.pending(&main).unwrap().unwrap();
    assert!(pending.dispatched);
    assert_eq!(pending.request, "late-id");
    assert!(store.history(&main).unwrap().is_empty());
    assert!(matches!(
        store.begin(&main, "test-peer", "late-id", "late"),
        Err(turnforge::Error::Pending)
    ));
    assert!(matches!(
        lease.ask((Channel::Main, "late-id", "late")),
        Err(TaskError::Run {
            source: Failure::Store(turnforge::Error::Pending),
            close: None
        })
    ));
    assert_eq!(
        lease.ask((Channel::Topic, "other", "fresh")).unwrap(),
        "fresh"
    );
    lease.finish().unwrap();
    let report = pool.shutdown(ShutdownMode::Drain);
    assert_eq!(report.panicked_workers, 0);
    assert!(report.close_errors.is_empty());
    let log = fs::read_to_string(dir.join("calls")).unwrap();
    assert_eq!(log.matches("initialize").count(), 2);
    assert_eq!(log.matches("session/prompt").count(), 2);
    assert_eq!(log.matches("session/cancel").count(), 1);
}
