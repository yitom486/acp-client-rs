use super::{fixture, log, released};
use acp_client::{
    Error, Method, OpenMode,
    adapters::{
        codex::{Conversation, ThreadGroup},
        events::SessionEvent,
    },
};
use std::path::Path;
use tempfile::tempdir;
use tokio::sync::Notify;

async fn setup(dir: &Path) -> ThreadGroup {
    let chat = Conversation::open(fixture(dir, "group"), dir, OpenMode::New)
        .await
        .unwrap();
    let mut g = chat.into_threads().unwrap();
    let config = fixture(dir, "group").with_reviewer(|req| async move {
        assert_eq!(req.params["threadId"], "c2");
        true
    });
    let second = g.open(config, OpenMode::New).await.unwrap();
    assert_eq!(second.id, "c2");
    g
}

async fn ask(chat: &mut Conversation, input: &str) -> Result<String, Error> {
    let mut output = String::new();
    chat.prompt(input, |s| output.push_str(s)).await?;
    Ok(output)
}

#[tokio::test]
async fn one_process_reversed_rpc_responses_and_distinct_approval_policies() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let mut g = setup(dir).await;
    let mut a = g.conversation("c1").unwrap().subscribe();
    let mut b = g.conversation("c2").unwrap().subscribe();
    let result = g
        .run_many(["c2", "c1"], async |[two, one]| {
            let (left, right) = tokio::join!(ask(one, "pair"), ask(two, "pair"));
            Ok((left?, right?))
        })
        .await
        .unwrap();
    assert_eq!(result, ("c1decline".into(), "c2accept".into()));
    let children = g.conversation("c1").unwrap().children();
    assert_eq!(children.len(), 1);
    assert_eq!(children[0].id, "child");
    assert_eq!(children[0].status.as_deref(), Some("completed"));
    assert!(g.conversation("c2").unwrap().children().is_empty());
    for (rx, expected) in [(&mut a, vec!["working", "completed"]), (&mut b, vec![])] {
        let mut statuses = vec![];
        let mut accounts = 0;
        while let Ok(event) = rx.try_recv() {
            assert!(!format!("{event:?}").contains("secret"));
            match event {
                SessionEvent::Child { id, status } => {
                    assert_eq!(id, "child");
                    statuses.push(status.unwrap());
                }
                SessionEvent::AccountChanged => accounts += 1,
                _ => (),
            }
        }
        assert_eq!(statuses, expected);
        assert_eq!(accounts, 1);
    }
    assert_eq!(
        g.run_many(["c1", "c1"], async |_| Ok(())).await,
        Err(Error::SessionAlreadyOpen)
    );
    assert_eq!(
        g.open(fixture(dir, "group"), OpenMode::RestoreOnly(" c1 "))
            .await,
        Err(Error::SessionAlreadyOpen)
    );
    g.release("c1").await.unwrap();
    assert_eq!(
        g.run("c2", async |c| ask(c, "still live").await)
            .await
            .unwrap(),
        "c2"
    );
    assert_eq!(
        g.open(fixture(dir, "group"), OpenMode::RestoreOnly("c1"))
            .await
            .unwrap()
            .method,
        Method::Resume
    );
    assert!(g.conversation("c1").unwrap().children().is_empty());
    g.disconnect().await.unwrap();
    released(dir).await;
    let methods = log(dir);
    for (name, count) in [
        ("initialize", 1),
        ("thread/start", 2),
        ("thread/resume", 1),
        ("thread/unsubscribe", 1),
        ("reply", 3),
    ] {
        assert_eq!(methods.iter().filter(|s| *s == name).count(), count);
    }
}

#[tokio::test]
async fn interrupt_is_thread_local_and_does_not_replay() {
    let tmp = tempdir().unwrap();
    let mut g = setup(tmp.path()).await;
    let ready = Notify::new();
    g.run_many(["c1", "c2"], async |[a, b]| {
        let (first, second) = tokio::join!(
            a.prompt_until("hold", ready.notified(), |_| ready.notify_one()),
            ask(b, "continue")
        );
        assert_eq!(first, Err(Error::Cancelled));
        assert_eq!(second?, "c2");
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(
        g.run("c1", async |c| ask(c, "after").await).await.unwrap(),
        "c1"
    );
    g.disconnect().await.unwrap();
    released(tmp.path()).await;
    let methods = log(tmp.path());
    assert_eq!(methods.iter().filter(|s| *s == "turn/start").count(), 3);
    assert_eq!(methods.iter().filter(|s| *s == "turn/interrupt").count(), 1);
}

#[tokio::test]
async fn malformed_reply_or_child_exit_disables_the_group() {
    for (action, reason) in [
        ("bad-id", Error::InvalidResponse),
        ("exit", Error::Disconnected),
    ] {
        let tmp = tempdir().unwrap();
        let mut g = setup(tmp.path()).await;
        assert_eq!(
            g.run("c1", async |c| ask(c, action).await).await,
            Err(reason)
        );
        assert_eq!(
            g.run("c2", async |c| ask(c, "never").await).await,
            Err(Error::SessionClosed)
        );
        g.disconnect().await.unwrap();
        released(tmp.path()).await;
    }
}

#[tokio::test]
async fn duplicate_pending_server_request_ids_never_grant_approval() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let config = fixture(dir, "group").with_reviewer(|_| std::future::pending());
    let chat = Conversation::open(config, dir, OpenMode::New)
        .await
        .unwrap();
    let mut g = chat.into_threads().unwrap();
    g.open(fixture(dir, "group"), OpenMode::New).await.unwrap();
    assert_eq!(
        g.run("c1", async |c| ask(c, "collision").await).await,
        Err(Error::InvalidResponse)
    );
    g.disconnect().await.unwrap();
    released(dir).await;
    assert!(!log(dir).iter().any(|method| method == "reply"));
}

#[tokio::test]
async fn dropping_one_turn_prevents_its_rebinding_without_stopping_its_peer() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let mut g = setup(dir).await;
    g.run("c1", async |chat| {
        let ready = Notify::new();
        tokio::select! {
            result=chat.prompt("hold",|_|ready.notify_one())=>panic!("unexpected {result:?}"),
            _=ready.notified()=>Ok(()),
        }
    })
    .await
    .unwrap();
    g.release("c1").await.unwrap();
    assert_eq!(
        g.open(fixture(dir, "group"), OpenMode::RestoreOnly("c1"))
            .await,
        Err(Error::SessionClosed)
    );
    assert_eq!(
        g.run("c2", async |c| ask(c, "continue").await)
            .await
            .unwrap(),
        "c2"
    );
    g.disconnect().await.unwrap();
    released(dir).await;
    assert!(!log(dir).iter().any(|method| method == "thread/resume"));
}

#[tokio::test]
async fn wrong_program_and_duplicate_thread_are_rejected() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let mut g = setup(dir).await;
    let mut config = fixture(dir, "group");
    config.program = "/invalid".into();
    assert_eq!(
        g.open(config, OpenMode::New).await,
        Err(Error::Configuration)
    );
    std::fs::write(dir.join("duplicate"), "").unwrap();
    assert_eq!(
        g.open(fixture(dir, "group"), OpenMode::New).await,
        Err(Error::SessionMismatch)
    );
    assert_eq!(
        g.run("c2", async |_| Ok(())).await,
        Err(Error::SessionClosed)
    );
    g.disconnect().await.unwrap();
    released(dir).await;
}
