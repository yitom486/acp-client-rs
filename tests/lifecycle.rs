#![cfg(all(feature = "test-agent", feature = "codex"))]
use acp_client::{
    Error, OpenMode,
    adapters::{codex, stdio},
};
use std::{fs, future::pending, path::Path, time::Duration};
use tempfile::tempdir;
fn agent(dir: &Path, mode: &str) -> stdio::AcpAgentConfig {
    stdio::AcpAgentConfig::new(env!("CARGO_BIN_EXE_acp-test-agent"))
        .arg(dir.to_str().unwrap())
        .arg(mode)
}
fn native(dir: &Path, mode: &str) -> codex::Config {
    fs::write(dir.join("mode"), mode).unwrap();
    let mut c = codex::Config::default();
    c.program = env!("CARGO_BIN_EXE_codex-test-server").into();
    c.limits.turn = Duration::from_secs(3);
    c
}
#[tokio::test]
async fn list_without_creating_or_resuming_any_session() {
    let tmp = tempdir().unwrap();
    // Windows CI may use a short TEMP path. Give the peer the expanded
    // directory while still exercising verbatim paths in the title lookup.
    let root = tmp.path().canonicalize().unwrap();
    let dir = root.as_path();
    #[cfg(windows)]
    let dir = dunce::simplified(dir);
    let codex_dir = tempdir().unwrap();
    let config = native(codex_dir.path(), "life");
    for cursor in [None, Some("next")] {
        let acp = stdio::list_sessions(
            agent(dir, "life"),
            dir,
            false,
            cursor,
            stdio::Limits::default(),
        )
        .await
        .unwrap();
        let page = codex::list_sessions(&config, codex_dir.path(), false, cursor)
            .await
            .unwrap();
        assert_eq!(acp, page);
        assert_eq!(
            page.sessions[0].id,
            if cursor.is_some() { "second" } else { "first" }
        );
        assert_eq!(
            page.next_cursor.as_deref(),
            if cursor.is_some() { None } else { Some("next") }
        );
    }
    fs::write(dir.join("titled"), "").unwrap();
    let title = stdio::session_title(
        agent(dir, "life"),
        &dir.canonicalize().unwrap(),
        "second",
        stdio::Limits::default(),
    )
    .await
    .unwrap();
    assert_eq!(title.as_deref(), Some("found"));
    for file in [dir.join("events"), codex_dir.path().join("log")] {
        let log = fs::read_to_string(file).unwrap();
        assert!(
            !log.contains("session/new")
                && !log.contains("thread/start")
                && !log.contains("resume")
        );
    }
}
#[tokio::test]
async fn acp_capabilities_gate_fork_and_terminal_operations() {
    for op in ["close", "archive", "delete", "unsupported"] {
        let tmp = tempdir().unwrap();
        let dir = tmp.path();
        let mode = if op == "unsupported" {
            "normal"
        } else {
            "life"
        };
        stdio::with_session(
            agent(dir, mode),
            dir,
            OpenMode::New,
            stdio::Limits::default(),
            async |chat| {
                if op == "unsupported" {
                    assert_eq!(chat.fork().await, Err(Error::MethodNotFound));
                    assert_eq!(chat.archive().await, Err(Error::MethodNotFound));
                    chat.prompt("still live", |_| {}).await?;
                    return Ok(());
                }
                assert_eq!(chat.fork().await?, "branch");
                assert_eq!(chat.opened().id, "fixture-1");
                match op {
                    "close" => chat.close().await?,
                    "archive" => chat.archive().await?,
                    _ => chat.delete().await?,
                }
                assert_eq!(chat.prompt("late", |_| {}).await, Err(Error::SessionClosed));
                Ok(())
            },
        )
        .await
        .unwrap();
        let log = fs::read_to_string(dir.join("events")).unwrap();
        for action in ["close", "archive", "delete"] {
            assert_eq!(log.contains(&format!("session/{action}")), op == action);
        }
    }
}
#[tokio::test]
async fn rejected_delete_preserves_the_parent_without_archiving_it() {
    for is_native in [true, false] {
        let tmp = tempdir().unwrap();
        let dir = tmp.path();
        fs::write(dir.join("referenced"), "").unwrap();
        if is_native {
            codex::with_session(native(dir, "life"), dir, OpenMode::New, async |chat| {
                assert_eq!(chat.delete().await, Err(Error::Rpc(-32600)));
                chat.prompt("continue", |_| {}).await?;
                chat.close().await
            })
            .await
            .unwrap();
        } else {
            stdio::with_session(
                agent(dir, "life"),
                dir,
                OpenMode::New,
                stdio::Limits::default(),
                async |chat| {
                    assert_eq!(chat.delete().await, Err(Error::Rpc(-32600)));
                    chat.prompt("continue", |_| {}).await?;
                    chat.close().await
                },
            )
            .await
            .unwrap();
        }
        let log = fs::read_to_string(dir.join(if is_native { "log" } else { "events" })).unwrap();
        assert_eq!(log.matches("/delete").count(), 1);
        assert!(!log.contains("/archive"));
    }
}

#[tokio::test]
async fn rewind_target_previews_distance_without_changing_history() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    codex::with_session(native(dir, "boundary"), dir, OpenMode::New, async |chat| {
        assert_eq!(chat.rewind_target(0).await, Err(Error::Configuration));
        assert_eq!(chat.rewind_target(1).await?, "t3");
        assert_eq!(chat.rewind_target(3).await?, "t1");
        assert_eq!(chat.rewind_target(4).await, Err(Error::ResourceNotFound));
        let target = chat.rewind_target(2).await?;
        assert_eq!(target, "t2");
        assert!(
            !fs::read_to_string(dir.join("log"))
                .unwrap()
                .contains("thread/revert")
        );
        chat.revert_before(&target).await
    })
    .await
    .unwrap();
    let log = fs::read_to_string(dir.join("log")).unwrap();
    assert_eq!(log.matches("thread/revert").count(), 1);
    assert!(!log.contains("thread/rollback"));
}

#[tokio::test]
async fn fork_before_resolves_across_pages_and_never_falls_back_to_tip() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    codex::with_session(native(dir, "boundary"), dir, OpenMode::New, async |chat| {
        assert_eq!(chat.fork_before(" ").await, Err(Error::Configuration));
        assert_eq!(
            chat.fork_before("missing").await,
            Err(Error::ResourceNotFound)
        );
        assert_eq!(chat.fork_before("t1").await, Err(Error::MethodNotFound));
        assert_eq!(chat.fork_before("t2").await?, "branch");
        assert_eq!(chat.opened().id, "saved");
        Ok(())
    })
    .await
    .unwrap();
    let log = fs::read_to_string(dir.join("log")).unwrap();
    assert_eq!(log.matches("thread/fork").count(), 1);
    assert!(!log.contains("thread/revert"));
}

#[tokio::test]
async fn native_fork_is_inclusive_and_end_operations_are_distinct() {
    for op in ["unsubscribe", "archive", "delete"] {
        let tmp = tempdir().unwrap();
        let dir = tmp.path();
        codex::with_session(native(dir, "life"), dir, OpenMode::New, async |chat| {
            assert_eq!(chat.fork(Some("t1")).await?, "branch");
            assert_eq!(chat.opened().id, "saved");
            match op {
                "unsubscribe" => chat.close().await?,
                "archive" => chat.archive().await?,
                _ => chat.delete().await?,
            }
            assert_eq!(chat.prompt("late", |_| {}).await, Err(Error::SessionClosed));
            Ok(())
        })
        .await
        .unwrap();
        let log = fs::read_to_string(dir.join("log")).unwrap();
        for action in ["unsubscribe", "archive", "delete"] {
            assert_eq!(log.contains(&format!("thread/{action}")), op == action);
        }
    }
}
#[tokio::test]
async fn compaction_requires_item_and_matching_terminal_even_when_ack_is_late() {
    for mode in ["life", "no-item", "bad-compact", "early-compact"] {
        let tmp = tempdir().unwrap();
        let dir = tmp.path();
        codex::with_session(native(dir, mode), dir, OpenMode::New, async |chat| {
            let result = chat.compact().await;
            match mode {
                "no-item" => assert_eq!(result, Err(Error::InvalidResponse)),
                "bad-compact" => assert_eq!(result, Err(Error::TurnFailed)),
                _ => {
                    assert_eq!(result?, "compact");
                    chat.prompt("next", |_| {}).await?;
                }
            }
            Ok(())
        })
        .await
        .unwrap();
    }
}
#[tokio::test]
async fn steer_blocks_require_confirmed_modalities_and_preserve_order() {
    use acp_client::prompt::{AudioContent, ContentBlock, ImageContent};
    for mode in ["life", "steer-media"] {
        let tmp = tempdir().unwrap();
        let dir = tmp.path();
        codex::with_session(native(dir, mode), dir, OpenMode::New, async |chat| {
            if mode == "steer-media" {
                assert_eq!(chat.input_modalities().await?.audio, Some(true));
            }
            let (handle, receiver) = codex::steering();
            let (turn, ack) = tokio::join!(
                chat.prompt_steerable("hold", receiver, pending(), |_| {}),
                async {
                    assert_eq!(handle.steer_blocks(vec![]).await, Err(Error::EmptyPrompt));
                    let blocks = vec![
                        "clarify".into(),
                        ContentBlock::Image(ImageContent::new("eA==", "image/png")),
                        ContentBlock::Audio(AudioContent::new("UklGRg==", "audio/wav")),
                    ];
                    let outcome = handle.steer_blocks(blocks).await;
                    if mode == "life" {
                        assert_eq!(outcome, Err(Error::UnconfirmedBlock("image")));
                        handle.steer("clarify").await
                    } else {
                        outcome
                    }
                }
            );
            assert_eq!(turn?, "t1");
            ack?;
            Ok(())
        })
        .await
        .unwrap();
        let log = fs::read_to_string(dir.join("log")).unwrap();
        assert_eq!(log.matches("turn/steer").count(), 1);
        assert_eq!(log.matches("turn/start").count(), 1);
    }
}

#[tokio::test]
async fn steering_is_acknowledged_on_the_active_turn_and_never_becomes_a_new_prompt() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    codex::with_session(native(dir, "life"), dir, OpenMode::New, async |chat| {
        let (handle, receiver) = codex::steering();
        let mut out = String::new();
        let (turn, ack) = tokio::join!(
            chat.prompt_steerable("hold", receiver, pending(), |s| out.push_str(s)),
            handle.steer("clarify")
        );
        assert_eq!(turn?, "t1");
        ack?;
        assert_eq!(out, "readycontinued");
        assert_eq!(handle.steer("late").await, Err(Error::SessionClosed));
        chat.prompt("next", |_| {}).await?;
        Ok(())
    })
    .await
    .unwrap();
    let log = fs::read_to_string(dir.join("log")).unwrap();
    assert_eq!(log.matches("turn/start").count(), 2);
    assert_eq!(log.matches("turn/steer").count(), 1);
}

#[tokio::test]
async fn a_refused_fork_does_not_close_the_parent() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    fs::write(dir.join("empty"), "").unwrap();
    stdio::with_session(
        agent(dir, "life"),
        dir,
        OpenMode::New,
        stdio::Limits::default(),
        async |chat| {
            assert_eq!(chat.fork().await, Err(Error::Rpc(-32602)));
            chat.prompt("first", |_| {}).await?;
            chat.close().await
        },
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn steer_handles_delayed_rejected_and_unrelated_replies() {
    for mode in [
        "late-steer",
        "steer-rejected",
        "wrong-steer",
        "cancel-steer",
    ] {
        let tmp = tempdir().unwrap();
        let dir = tmp.path();
        codex::with_session(native(dir, mode), dir, OpenMode::New, async |chat| {
            let (handle, receiver) = codex::steering();
            let cancel = async {
                if mode != "cancel-steer" {
                    pending::<()>().await;
                }
                while !dir.join("steer-id").exists() {
                    tokio::time::sleep(Duration::from_millis(3)).await;
                }
            };
            let (turn, ack) = tokio::join!(
                chat.prompt_steerable("hold", receiver, cancel, |_| {}),
                handle.steer("clarify")
            );
            match mode {
                "late-steer" => {
                    turn?;
                    ack?;
                }
                "steer-rejected" => {
                    turn?;
                    assert_eq!(ack, Err(Error::Rpc(-32602)));
                }
                "cancel-steer" => {
                    assert_eq!(turn, Err(Error::Cancelled));
                    assert_eq!(ack, Err(Error::Rpc(-32602)));
                }
                _ => {
                    assert_eq!(turn, Err(Error::InvalidResponse));
                    assert_eq!(ack, Err(Error::InvalidResponse));
                    assert_eq!(chat.prompt("next", |_| {}).await, Err(Error::SessionClosed));
                    return Ok(());
                }
            }
            assert_eq!(chat.prompt("next", |_| {}).await?, "t2");
            Ok(())
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn compaction_timeout_and_fork_identity_are_checked() {
    for mode in ["wrong-parent", "stalled-compact"] {
        let tmp = tempdir().unwrap();
        let dir = tmp.path();
        let mut cfg = native(dir, mode);
        cfg.limits.turn = Duration::from_millis(200);
        codex::with_session(cfg, dir, OpenMode::New, async |chat| {
            if mode == "wrong-parent" {
                assert_eq!(chat.fork(Some("t1")).await, Err(Error::SessionMismatch));
            } else {
                assert_eq!(chat.compact().await, Err(Error::TimedOut));
                assert_eq!(
                    chat.prompt("unconfirmed", |_| {}).await,
                    Err(Error::SessionClosed)
                );
            }
            Ok(())
        })
        .await
        .unwrap();
    }
}
