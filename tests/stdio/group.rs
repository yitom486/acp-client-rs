use super::{assert_released, fixture, limits, trace};
use acp_client::{
    Error, Method, OpenMode,
    adapters::{events::SessionEvent, stdio::*},
};
use std::{path::Path, time::Duration};
use tempfile::tempdir;
use tokio::sync::Notify;

async fn group(dir: &Path, services: ClientServices) -> SessionGroup {
    Connection::open_with_services(
        fixture(dir, "group"),
        dir,
        OpenMode::New,
        limits(),
        None,
        services,
    )
    .await
    .unwrap()
    .into_sessions()
}

async fn ask(chat: &mut Conversation, input: &str) -> Result<String, Error> {
    let mut output = String::new();
    chat.prompt(input, |s| output.push_str(s)).await?;
    Ok(output)
}

#[tokio::test]
async fn one_handshake_concurrent_permissions_children_and_recovery() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let mut g = group(dir, ClientServices::default().dialect(Dialect::OpenCode)).await;
    let options = SessionOptions {
        limits: limits(),
        permissions: Permissions::new(PermissionMode::Auto),
        ..Default::default()
    };
    assert_eq!(g.open(OpenMode::New, options).await.unwrap().id, "s2");
    let mut left = g.conversation("s1").unwrap().subscribe();
    let mut right = g.conversation("s2").unwrap().subscribe();
    assert_eq!(
        g.open(OpenMode::RestoreOrCreate(" s1 "), limits()).await,
        Err(Error::SessionAlreadyOpen)
    );
    assert_eq!(
        g.run_many(["s2", "s2"], async |_| Ok(())).await,
        Err(Error::SessionAlreadyOpen)
    );
    let (a, b) = g
        .run_many(["s2", "s1"], async |[two, one]| {
            let (a, b) = tokio::join!(ask(two, "check"), ask(one, "check"));
            Ok((a?, b?))
        })
        .await
        .unwrap();
    assert_eq!(a, "s2yes");
    assert_eq!(b, "s1cancelled");
    for (s, rx) in [("s1", &mut left), ("s2", &mut right)] {
        assert!(g.conversation(s).unwrap().quota_snapshot().is_some());
        let mut quota = 0;
        let mut children = vec![];
        while let Ok(event) = rx.try_recv() {
            match event {
                SessionEvent::RateLimitsChanged => quota += 1,
                SessionEvent::Child { id, .. } => children.push(id),
                _ => (),
            }
        }
        assert_eq!(quota, 1);
        assert_eq!(children, [format!("child-{s}")]);
    }
    g.run("s1", async |c| c.close().await).await.unwrap();
    assert!(matches!(g.conversation("s1"), Err(Error::SessionClosed)));
    g.release("s1").unwrap();
    assert_eq!(
        g.run("s2", async |c| ask(c, "after close").await)
            .await
            .unwrap(),
        "s2"
    );
    assert_eq!(
        g.open(OpenMode::RestoreOnly("s1"), limits())
            .await
            .unwrap()
            .method,
        Method::Load
    );
    assert_eq!(
        g.run("s1", async |c| ask(c, "after restore").await)
            .await
            .unwrap(),
        "s1"
    );
    g.disconnect().await.unwrap();
    assert_released(dir).await;
    let methods = trace(dir);
    for (name, count) in [
        ("initialize", 1),
        ("session/new", 2),
        ("session/load", 1),
        ("session/close", 1),
    ] {
        assert_eq!(methods.iter().filter(|s| *s == name).count(), count);
    }
}

#[tokio::test]
async fn cancellation_is_local_and_exit_is_shared() {
    let tmp = tempdir().unwrap();
    let mut g = group(tmp.path(), ClientServices::default()).await;
    g.open(OpenMode::New, limits()).await.unwrap();
    g.run_many(["s1", "s2"], async |[one, two]| {
        let ready = Notify::new();
        let (a, b) = tokio::join!(
            one.prompt_until("hold", ready.notified(), |_| ready.notify_one()),
            ask(two, "continue")
        );
        assert_eq!(a, Err(Error::Cancelled));
        assert_eq!(b?, "s2");
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(
        g.run("s1", async |c| ask(c, "after cancel").await)
            .await
            .unwrap(),
        "s1"
    );
    assert_eq!(
        g.run("s2", async |c| ask(c, "exit").await).await,
        Err(Error::Disconnected)
    );
    assert!(
        g.run("s1", async |c| ask(c, "no replay").await)
            .await
            .is_err()
    );
    assert_eq!(g.sessions().count(), 2);
    g.release("s1").unwrap();
    g.release("s2").unwrap();
    assert_eq!(g.sessions().count(), 0);
    let _ = g.disconnect().await;
    assert_released(tmp.path()).await;
    assert_eq!(
        trace(tmp.path())
            .iter()
            .filter(|s| *s == "session/prompt")
            .count(),
        4
    );
}

#[tokio::test]
async fn unscoped_approval_and_incompatible_services_are_rejected() {
    let tmp = tempdir().unwrap();
    let mut g = group(
        tmp.path(),
        ClientServices::default()
            .dialect(Dialect::Cursor)
            .cursor_plan(|_| async { panic!("ambiguous approval") }),
    )
    .await;
    assert_eq!(
        g.open_with_services(
            OpenMode::New,
            limits(),
            ClientServices::default().on_notice(|_| {})
        )
        .await,
        Err(Error::Configuration)
    );
    g.open(OpenMode::New, limits()).await.unwrap();
    assert_eq!(
        g.run("s1", async |c| ask(c, "unscoped").await)
            .await
            .unwrap(),
        "rejected"
    );
    g.disconnect().await.unwrap();
    assert_released(tmp.path()).await;
}

#[tokio::test]
async fn missing_restore_does_not_replace_the_other_session_or_retry_creation() {
    let tmp = tempdir().unwrap();
    let mut g = group(tmp.path(), ClientServices::default()).await;
    assert_eq!(
        g.open(OpenMode::RestoreOnly("missing"), limits()).await,
        Err(Error::ResourceNotFound)
    );
    assert_eq!(g.sessions().count(), 1);
    assert_eq!(
        g.run("s1", async |c| ask(c, "check existing").await)
            .await
            .unwrap(),
        "s1"
    );
    g.release("s1").unwrap();
    assert_eq!(g.sessions().count(), 0);
    assert_eq!(
        g.open(OpenMode::RestoreOrCreate("missing"), limits())
            .await
            .unwrap()
            .id,
        "s2"
    );
    g.disconnect().await.unwrap();
    assert_released(tmp.path()).await;
    assert_eq!(
        trace(tmp.path()),
        [
            "initialize",
            "session/new",
            "session/load",
            "session/prompt",
            "session/load",
            "session/new",
            "eof"
        ]
    );
}

#[tokio::test]
async fn dropping_an_open_future_disables_reuse_but_cleanup_still_works() {
    let tmp = tempdir().unwrap();
    let mut g = group(tmp.path(), ClientServices::default()).await;
    let result = tokio::time::timeout(
        Duration::from_millis(80),
        g.open(OpenMode::RestoreOnly("stall"), limits()),
    )
    .await;
    assert!(result.is_err());
    assert_eq!(
        g.open(OpenMode::New, limits()).await,
        Err(Error::SessionClosed)
    );
    let _ = g.disconnect().await;
    assert_released(tmp.path()).await;
}

#[tokio::test]
async fn abandoned_turn_cannot_be_reattached_while_siblings_survive() {
    let tmp = tempdir().unwrap();
    let mut g = group(tmp.path(), ClientServices::default()).await;
    g.open(OpenMode::New, limits()).await.unwrap();
    g.run("s1", async |chat| {
        let ready = Notify::new();
        tokio::select! {
            result = chat.prompt("hold", |_|ready.notify_one()) => panic!("unexpected result {result:?}"),
            _ = ready.notified() => Ok(()),
        }
    }).await.unwrap();
    g.release("s1").unwrap();
    assert_eq!(
        g.open(OpenMode::RestoreOnly("s1"), limits()).await,
        Err(Error::SessionClosed)
    );
    assert_eq!(
        g.run("s2", async |c| ask(c, "continue").await)
            .await
            .unwrap(),
        "s2"
    );
    g.disconnect().await.unwrap();
    assert_released(tmp.path()).await;
    assert!(!trace(tmp.path()).iter().any(|m| m == "session/load"));
}

#[tokio::test]
async fn ambiguous_open_disables_reuse_and_never_retries() {
    for duplicate in [true, false] {
        let tmp = tempdir().unwrap();
        let mut g = group(tmp.path(), ClientServices::default()).await;
        if duplicate {
            std::fs::write(tmp.path().join("duplicate"), "").unwrap();
            assert_eq!(
                g.open(OpenMode::New, limits()).await,
                Err(Error::SessionMismatch)
            );
        } else {
            let mut budget = limits();
            budget.setup = Duration::from_millis(120);
            assert_eq!(
                g.open(OpenMode::RestoreOnly("stall"), budget).await,
                Err(Error::TimedOut)
            );
        }
        assert_eq!(
            g.open(OpenMode::New, limits()).await,
            Err(Error::SessionClosed)
        );
        assert!(matches!(g.conversation("s1"), Err(Error::SessionClosed)));
        let _ = g.disconnect().await;
        assert_released(tmp.path()).await;
        assert_eq!(
            trace(tmp.path())
                .iter()
                .filter(|s| *s == "session/new" || *s == "session/load")
                .count(),
            2
        );
    }
}
