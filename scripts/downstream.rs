//! Integration probe only. One ACP connection per dispatch, no production bindings.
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

struct Backend;
struct Worker {
    runtime: tokio::runtime::Runtime,
    dir: PathBuf,
}
type Job = (Channel, &'static str, &'static str);

impl AgentBackend for Backend {
    type Config = PathBuf;
    type Request = Job;
    type Response = String;
    type Error = Error;
    type Session = Worker;
    fn open(&self, dir: &PathBuf) -> Result<Worker, Error> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        Ok(Worker {
            runtime,
            dir: dir.clone(),
        })
    }
}

fn key(channel: Channel) -> Key {
    Key::new("workspace", "learner", channel, "reading")
}

impl AgentSession<Job, String, Error> for Worker {
    fn run(
        &mut self,
        (channel, request, input): Job,
        cancel: &CancellationToken,
    ) -> Result<String, Error> {
        let dir = &self.dir;
        let mut store = Harness::open(dir.join("test.sqlite")).unwrap();
        let (ticket, resume) = match store
            .begin(&key(channel), "test-peer", request, input)
            .unwrap()
        {
            Start::Replay { output } => return Ok(output),
            Start::Ready { ticket, resume } => (ticket, resume),
        };
        let agent = stdio::AcpAgentConfig::new("node")
            .arg(std::env::var("TURNFORGE_TEST_AGENT").unwrap())
            .arg(dir.to_str().unwrap());
        let mode = resume
            .as_deref()
            .map_or(OpenMode::New, OpenMode::RestoreOnly);
        let wake = Arc::new(Notify::new());
        let signal = wake.clone();
        let _registration = cancel.register(move || signal.notify_one());
        let limits = stdio::Limits {
            setup: Duration::from_secs(5),
            turn: Duration::from_secs(10),
            ..Default::default()
        };
        self.runtime.block_on(stdio::with_session(
            agent,
            dir,
            mode,
            limits,
            async |chat| {
                store.bind(&ticket, &chat.opened().id).unwrap();
                let mut out = String::new();
                let result = chat
                    .prompt_until(input, wake.notified(), |s| out.push_str(s))
                    .await;
                match result {
                    Ok(stdio::StopReason::EndTurn) => store.complete(&ticket, &out).unwrap(),
                    Err(Error::Cancelled) => {
                        store.confirm_cancel(&ticket).unwrap();
                        return Err(Error::Cancelled);
                    }
                    other => panic!("unexpected test outcome {other:?}"),
                }
                chat.close().await?;
                Ok(out)
            },
        ))
    }
    fn close(&mut self) -> Result<(), Error> {
        Ok(())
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
    let start = Instant::now();
    while !dir.join("waiting").exists() {
        assert!(
            start.elapsed() < Duration::from_secs(6),
            "peer never received the request"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        topic.ask((Channel::Topic, "two", "second")).unwrap(),
        "first|second"
    );
    token.cancel();
    assert!(matches!(
        job.wait(),
        Err(TaskError::Cancelled
            | TaskError::Run {
                source: Error::Cancelled,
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
