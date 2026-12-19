#![cfg(feature = "test-agent")]

#[path = "stdio/group.rs"]
mod group;
#[path = "stdio/permissions.rs"]
mod permissions;

use acp_client::{
    Error, Method, OpenMode,
    adapters::stdio::{AcpAgentConfig, Limits, StopReason, with_session},
};
use std::{
    fs::{self, File},
    path::Path,
    time::Duration,
};
use tempfile::tempdir;
use tokio::time::timeout;

fn fixture(dir: &Path, mode: &str) -> AcpAgentConfig {
    AcpAgentConfig::new(env!("CARGO_BIN_EXE_acp-test-agent"))
        .arg(dir.to_str().unwrap())
        .arg(mode)
}

fn limits() -> Limits {
    Limits {
        setup: Duration::from_secs(4),
        turn: Duration::from_secs(3),
        cancel_grace: Duration::from_secs(1),
        ..Limits::default()
    }
}

fn trace(dir: &Path) -> Vec<String> {
    fs::read_to_string(dir.join("events"))
        .unwrap()
        .lines()
        .map(String::from)
        .collect()
}

// The child holds an exclusive OS lock until it exits, including during a stalled shutdown.
async fn assert_released(dir: &Path) {
    let lock = File::options()
        .read(true)
        .write(true)
        .open(dir.join("alive"))
        .unwrap();
    timeout(Duration::from_secs(3), async {
        while lock.try_lock().is_err() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("agent still running");
}

#[tokio::test]
async fn turns_are_ordered_filtered_and_do_not_grant_permission() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    with_session(
        fixture(dir, "normal"),
        dir,
        OpenMode::New,
        limits(),
        async |chat| {
            assert_eq!(chat.opened().method, Method::New);
            for q in ["one", "two"] {
                let mut received = vec![];
                let reason = chat.prompt(q, |s| received.push(s.to_string())).await?;
                assert_eq!(reason, StopReason::EndTurn);
                assert_eq!(received, ["你好", q]);
            }
            assert_eq!(
                chat.prompt("permission", |_| panic!()).await?,
                StopReason::Refusal
            );
            Ok(())
        },
    )
    .await
    .unwrap();
    assert_released(dir).await;
    assert_eq!(
        trace(dir),
        [
            "initialize",
            "session/new",
            "session/prompt",
            "session/prompt",
            "session/prompt",
            "answer",
            "eof"
        ]
    );
}

#[tokio::test]
async fn cancellation_after_first_chunk_waits_for_confirmation_then_allows_reuse() {
    for mode in ["normal", "rpc-cancel"] {
        let tmp = tempdir().unwrap();
        let dir = tmp.path();
        with_session(
            fixture(dir, mode),
            dir,
            OpenMode::New,
            limits(),
            async |chat| {
                assert_eq!(
                    chat.prompt_until("not sent", async {}, |_| panic!()).await,
                    Err(Error::Cancelled)
                );
                let (tx, rx) = tokio::sync::oneshot::channel();
                let mut tx = Some(tx);
                let result = chat
                    .prompt_until("hold", async { rx.await.unwrap() }, |text| {
                        assert_eq!(text, "ready");
                        tx.take().unwrap().send(()).unwrap();
                    })
                    .await;
                assert_eq!(result, Err(Error::Cancelled));
                assert!(tx.is_none());
                assert_eq!(chat.prompt("next", |_| {}).await?, StopReason::EndTurn);
                Ok(())
            },
        )
        .await
        .unwrap();
        assert_released(dir).await;
        assert_eq!(
            trace(dir),
            [
                "initialize",
                "session/new",
                "session/prompt",
                "session/cancel",
                "session/prompt",
                "eof"
            ]
        );
    }
}

#[tokio::test]
async fn deadline_and_output_limit_cancel_exactly_once() {
    for (question, expected) in [("hold", Error::TimedOut), ("too big", Error::OutputLimit)] {
        let tmp = tempdir().unwrap();
        let dir = tmp.path();
        let config = Limits {
            turn: Duration::from_millis(400),
            text_bytes: 5,
            ..limits()
        };
        let result = with_session(
            fixture(dir, "normal"),
            dir,
            OpenMode::New,
            config,
            async |chat| {
                chat.prompt(question, |part| assert_eq!(part, "ready"))
                    .await
            },
        )
        .await;
        assert_eq!(result, Err(expected));
        assert_released(dir).await;
        assert_eq!(
            trace(dir),
            [
                "initialize",
                "session/new",
                "session/prompt",
                "session/cancel",
                "eof"
            ]
        );
    }
}

#[tokio::test]
async fn no_reuse_after_unacknowledged_cancel() {
    for mode in ["ignore", "finished"] {
        let tmp = tempdir().unwrap();
        let dir = tmp.path();
        let config = Limits {
            turn: Duration::from_millis(200),
            cancel_grace: Duration::from_millis(250),
            ..limits()
        };
        with_session(
            fixture(dir, mode),
            dir,
            OpenMode::New,
            config,
            async |chat| {
                assert_eq!(
                    chat.prompt("hold", |_| {}).await,
                    Err(Error::CancelUnconfirmed)
                );
                assert_eq!(
                    chat.prompt("never", |_| {}).await,
                    Err(Error::SessionClosed)
                );
                Ok(())
            },
        )
        .await
        .unwrap();
        assert_released(dir).await;
        assert_eq!(
            trace(dir),
            [
                "initialize",
                "session/new",
                "session/prompt",
                "session/cancel",
                "eof"
            ]
        );
    }
}

#[tokio::test]
async fn strict_reconnect_excludes_replay_and_never_resends_an_uncertain_prompt() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let mut id = String::new();
    let lost = with_session(
        fixture(dir, "normal"),
        dir,
        OpenMode::New,
        limits(),
        async |chat| {
            id.clone_from(&chat.opened().id);
            chat.prompt("disconnect", |_| {}).await
        },
    )
    .await;
    assert_eq!(lost, Err(Error::Disconnected));
    assert_released(dir).await;

    let missing = with_session(
        fixture(dir, "normal"),
        dir,
        OpenMode::RestoreOnly("wrong"),
        limits(),
        async |_| Ok(()),
    )
    .await;
    assert_eq!(missing, Err(Error::ResourceNotFound));
    let mut answer = String::new();
    with_session(
        fixture(dir, "normal"),
        dir,
        OpenMode::RestoreOnly(&id),
        limits(),
        async |chat| {
            assert_eq!(chat.opened().method, Method::Load);
            assert_eq!(chat.opened().id, id);
            chat.prompt("new input", |part| answer.push_str(part)).await
        },
    )
    .await
    .unwrap();
    assert_eq!(answer, "你好new input");
    assert_eq!(
        trace(dir),
        [
            "initialize",
            "session/new",
            "session/prompt",
            "initialize",
            "session/load",
            "eof",
            "initialize",
            "session/load",
            "session/prompt",
            "eof"
        ]
    );
    assert_released(dir).await;
}

#[tokio::test]
async fn stalled_setup_and_stubborn_child_are_bounded() {
    for mode in ["stall-open", "linger"] {
        let tmp = tempdir().unwrap();
        let dir = tmp.path();
        let config = Limits {
            setup: Duration::from_secs(1),
            ..limits()
        };
        let result = timeout(
            Duration::from_secs(7),
            with_session(fixture(dir, mode), dir, OpenMode::New, config, async |_| {
                Ok(())
            }),
        )
        .await
        .unwrap();
        if mode == "stall-open" {
            assert_eq!(trace(dir), ["initialize", "$/cancel_request", "eof"]);
            assert_eq!(result, Err(Error::TimedOut));
        } else {
            result.unwrap();
        }
        assert_released(dir).await;
        assert_eq!(trace(dir).last().unwrap(), "eof");
    }
}

#[tokio::test]
async fn expired_turn_and_blank_input_send_nothing() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let config = Limits {
        turn: Duration::ZERO,
        ..limits()
    };
    with_session(
        fixture(dir, "normal"),
        dir,
        OpenMode::New,
        config,
        async |chat| {
            assert_eq!(
                chat.prompt("  ", |_| panic!()).await,
                Err(Error::EmptyPrompt)
            );
            assert_eq!(
                chat.prompt("not sent", |_| panic!()).await,
                Err(Error::TimedOut)
            );
            Ok(())
        },
    )
    .await
    .unwrap();
    assert_released(dir).await;
    assert_eq!(trace(dir), ["initialize", "session/new", "eof"]);
}

#[tokio::test]
async fn dropping_turn_requests_cancel_once_and_prevents_reuse() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    with_session(fixture(dir, "normal"),dir,OpenMode::New,limits(),async |chat|{
        let (tx,rx) = tokio::sync::oneshot::channel();
        let mut tx = Some(tx);
        tokio::select! {
            result = chat.prompt("hold", |_| tx.take().unwrap().send(()).unwrap()) => panic!("unexpected completion {result:?}"),
            ready = rx => ready.unwrap(),
        }
        assert_eq!(chat.prompt("never", |_| panic!()).await, Err(Error::SessionClosed));
        timeout(Duration::from_secs(2), async {
            while !trace(dir).iter().any(|method| method == "session/cancel") {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.expect("cancel must arrive before the host disconnects");
        Ok(())
    }).await.unwrap();
    assert_released(dir).await;
    assert_eq!(
        trace(dir),
        [
            "initialize",
            "session/new",
            "session/prompt",
            "session/cancel",
            "eof"
        ]
    );
}

#[tokio::test]
async fn dropping_connection_mid_prompt_releases_the_child() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let (tx, rx) = tokio::sync::oneshot::channel();
    let connection = with_session(
        fixture(dir, "linger"),
        dir,
        OpenMode::New,
        limits(),
        async move |chat| {
            let mut tx = Some(tx);
            chat.prompt("hold", |_| tx.take().unwrap().send(()).unwrap())
                .await
        },
    );
    tokio::select! {
        result = connection => panic!("unexpected completion {result:?}"),
        ready = rx => ready.unwrap(),
    }
    assert_released(dir).await;
}

#[tokio::test]
async fn owned_connection_only_reuses_confirmed_boundaries() {
    use acp_client::adapters::stdio::Connection;
    for mode in ["normal", "ignore", "finished", "crash", "rpc"] {
        let tmp = tempdir().unwrap();
        let dir = tmp.path();
        let limits = Limits {
            cancel_grace: Duration::from_millis(500),
            ..limits()
        };
        let mut connection = Connection::open(fixture(dir, mode), dir, OpenMode::New, limits)
            .await
            .unwrap();
        assert_eq!(connection.opened().id, "fixture-1");
        let outcome = connection
            .run(async |chat| {
                if mode == "rpc" {
                    return chat.prompt("rpc-error", |_| {}).await;
                }
                if mode == "crash" {
                    return chat.prompt("disconnect", |_| {}).await;
                }
                let signal = tokio::sync::Notify::new();
                chat.prompt_until("hold", signal.notified(), |_| signal.notify_one())
                    .await
            })
            .await;
        let expected = match mode {
            "normal" => Error::Cancelled,
            "crash" => Error::Disconnected,
            "rpc" => Error::Rpc(-32603),
            _ => Error::CancelUnconfirmed,
        };
        assert_eq!(outcome, Err(expected));
        let next = connection
            .run(async |chat| chat.prompt("next", |_| {}).await)
            .await;
        if mode == "normal" {
            assert_eq!(next, Ok(StopReason::EndTurn));
        } else {
            assert_eq!(next, Err(Error::SessionClosed));
        }
        let stopped = connection.disconnect().await;
        if mode != "crash" {
            stopped.unwrap();
        }
        assert_released(dir).await;
        let log = trace(dir);
        assert_eq!(log.iter().filter(|s| *s == "initialize").count(), 1);
        assert_eq!(
            log.iter().filter(|s| *s == "session/prompt").count(),
            if mode == "normal" { 2 } else { 1 }
        );
    }
}
