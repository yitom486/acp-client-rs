use crate::{
    agent::{Job, Request},
    store::{Workspace, fresh_id},
};
use std::{
    fs, thread,
    time::{Duration, Instant},
};
use tempfile::tempdir;
use turnforge::{Harness, Start};

#[test]
fn pending_is_scoped_to_one_topic_in_one_project() {
    let tmp = tempdir().unwrap();
    let db = tmp.path().join("desk.sqlite");
    let project = Workspace::open(tmp.path()).unwrap();
    let other = tempdir().unwrap();
    let second = Workspace::open(other.path()).unwrap();
    let id = fresh_id();
    {
        let mut h = Harness::open(&db).unwrap();
        let Start::Ready { ticket, .. } = h
            .begin(&project.key(&id), "codex-app-server", "r", "inspect")
            .unwrap()
        else {
            panic!()
        };
        h.bind(&ticket, "thread").unwrap();
    }
    let data = project.load(&db, &id).unwrap();
    assert!(data.pending);
    assert!(data.turns.is_empty());
    assert_eq!(data.sessions.len(), 1);
    assert!(!project.load(&db, &fresh_id()).unwrap().pending);
    let isolated = second.load(&db, &id).unwrap();
    assert!(isolated.sessions.is_empty() && !isolated.pending);
    assert!(Workspace::open(&db).is_err());
}

fn wait_for(mut f: impl FnMut() -> bool) {
    let started = Instant::now();
    while !f() {
        assert!(started.elapsed() < Duration::from_secs(8));
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
#[ignore = "requires FORGEDESK_TEST_CODEX pointing to the repository codex-test-server"]
fn app_server_resume_replay_cancel_and_crash() {
    let tmp = tempdir().unwrap();
    let db = tmp.path().join("db");
    let project = Workspace::open(tmp.path()).unwrap();
    let id = fresh_id();
    let program = fixture();
    let start = |request: &str, prompt: &str, write: bool| {
        fs::write(
            tmp.path().join("mode"),
            if write { "desk-write" } else { "desk-read" },
        )
        .unwrap();
        Job::start(Request {
            db: db.clone(),
            cwd: project.root.clone(),
            key: project.key(&id),
            program: program.clone(),
            write,
            input: prompt.into(),
            id: request.into(),
        })
        .unwrap()
        .0
    };
    let finish = |job: Job| {
        wait_for(|| job.done());
        job.finish()
    };
    assert_eq!(finish(start("1", "early", false)).unwrap(), "abc");
    assert_eq!(finish(start("1", "early", false)).unwrap(), "abc");
    assert_eq!(finish(start("2", "second", true)).unwrap(), "second");
    let job = start("3", "hold", false);
    let mut text = String::new();
    wait_for(|| {
        text.push_str(&job.progress().text);
        text == "ready"
    });
    job.cancel();
    assert!(finish(job).unwrap_err().contains("已停止"));
    let data = project.load(&db, &id).unwrap();
    assert_eq!(data.turns.len(), 2);
    assert!(!data.pending);
    let log = fs::read_to_string(tmp.path().join("log")).unwrap();
    assert_eq!(log.matches("thread/start").count(), 1);
    assert_eq!(log.matches("thread/resume").count(), 2);
    assert_eq!(log.matches("turn/start").count(), 3);
    assert_eq!(log.matches("turn/interrupt").count(), 1);
    assert!(finish(start("4", "crash", false)).is_err());
    assert!(project.load(&db, &id).unwrap().pending);
    assert!(finish(start("5", "do not retry", false)).is_err());
    let log = fs::read_to_string(tmp.path().join("log")).unwrap();
    assert_eq!(log.matches("turn/start").count(), 4);
}

fn fixture() -> std::path::PathBuf {
    let program = std::path::PathBuf::from(std::env::var_os("FORGEDESK_TEST_CODEX").unwrap())
        .canonicalize()
        .unwrap();
    assert_eq!(program.file_stem().unwrap(), "codex-test-server");
    program
}

#[test]
#[ignore = "requires the local codex-test-server"]
fn unconfirmed_interrupt_keeps_receipt_pending() {
    let tmp = tempdir().unwrap();
    let db = tmp.path().join("db");
    let project = Workspace::open(tmp.path()).unwrap();
    let id = fresh_id();
    fs::write(tmp.path().join("mode"), "desk-ignore").unwrap();
    let (job, _events) = Job::start(Request {
        db: db.clone(),
        cwd: project.root.clone(),
        key: project.key(&id),
        program: fixture(),
        write: false,
        input: "hold".into(),
        id: "stall".into(),
    })
    .unwrap();
    let mut text = String::new();
    wait_for(|| {
        text.push_str(&job.progress().text);
        text == "ready"
    });
    job.cancel();
    wait_for(|| job.done());
    assert!(job.finish().unwrap_err().contains("无法确认停止"));
    let snapshot = project.load(&db, &id).unwrap();
    assert!(snapshot.pending && snapshot.turns.is_empty());
}

#[test]
#[ignore = "requires the local codex-test-server"]
fn slow_consumer_keeps_all_chunks_and_silent_replay_closes() {
    use tokio::sync::mpsc::error::TryRecvError;
    let tmp = tempdir().unwrap();
    fs::write(tmp.path().join("mode"), "desk-read").unwrap();
    let workspace = Workspace::open(tmp.path()).unwrap();
    let request = || Request {
        db: tmp.path().join("state"),
        cwd: workspace.root.clone(),
        key: workspace.key("stream"),
        program: fixture(),
        write: false,
        input: "stream".into(),
        id: "same-request".into(),
    };
    let (job, mut events) = Job::start(request()).unwrap();
    // Let all six deltas accumulate without servicing the single wakeup slot.
    wait_for(|| job.done());
    assert_eq!(events.try_recv(), Ok(()));
    assert_eq!(job.progress().text, "abcdef");
    assert!(job.progress().text.is_empty());
    assert_eq!(events.try_recv(), Err(TryRecvError::Disconnected));
    assert_eq!(job.finish().unwrap(), "abcdef");
    let (job, mut events) = Job::start(request()).unwrap();
    wait_for(|| job.done());
    assert_eq!(events.try_recv(), Err(TryRecvError::Disconnected));
    assert_eq!(job.finish().unwrap(), "abcdef");
    let (job, mut events) = Job::start(Request {
        id: "setup-failure".into(),
        program: tmp.path().join("missing"),
        ..request()
    })
    .unwrap();
    wait_for(|| job.done());
    assert_eq!(events.try_recv(), Err(TryRecvError::Disconnected));
    assert!(job.finish().is_err());
}
