#![cfg(all(feature = "test-agent", feature = "codex"))]
#[path = "codex/group.rs"]
mod group;
#[path = "codex/interactions.rs"]
mod interactions;
use acp_client::{
    Error, Method, OpenMode,
    adapters::{codex::*, mcp::*},
};
use std::{
    fs::{self, File},
    path::Path,
    time::Duration,
};
use tempfile::tempdir;
use tokio::time::{sleep, timeout};

fn fixture(dir: &Path, mode: &str) -> Config {
    fs::write(dir.join("mode"), mode).unwrap();
    let mut config = Config::default();
    config.program = env!("CARGO_BIN_EXE_codex-test-server").into();
    config.limits = Limits {
        setup: Duration::from_secs(4),
        turn: Duration::from_secs(3),
        cancel_grace: Duration::from_secs(1),
        ..Limits::default()
    };
    config
}
fn log(dir: &Path) -> Vec<String> {
    fs::read_to_string(dir.join("log"))
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}
async fn released(dir: &Path) {
    let f = File::options()
        .read(true)
        .write(true)
        .open(dir.join("alive"))
        .unwrap();
    timeout(Duration::from_secs(3), async {
        while f.try_lock().is_err() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("server still running");
}

#[cfg(windows)]
#[tokio::test]
async fn headless_app_server_accepts_normalized_windows_cwd() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    for mode in [OpenMode::New, OpenMode::RestoreOnly("saved")] {
        with_session(
            fixture(&dir, "windows-headless"),
            &dir,
            mode,
            async |chat| {
                assert_eq!(chat.opened().id, "saved");
                Ok(())
            },
        )
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn native_threads_preserve_settings_history_and_order() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    for mode in [OpenMode::New, OpenMode::RestoreOnly("saved")] {
        let mut config = fixture(dir, "configured").trust_tool("math", "add");
        config.model = Some("fixture-model".into());
        config.effort = Some("high".into());
        config.approval = ApprovalPolicy::Never;
        config.sandbox = Sandbox::WorkspaceWrite;
        config.mcp_servers = vec![
            McpServer::Stdio(
                McpServerStdio::new("math", "calc")
                    .args(vec!["--stdio".into()])
                    .env(vec![EnvVariable::new("LANG", "ja")]),
            ),
            McpServer::Http(
                McpServerHttp::new("docs", "https://example.test/mcp")
                    .headers(vec![HttpHeader::new("X-Test", "ok")]),
            ),
        ];
        with_session(config, dir, mode, async |chat| {
            assert_eq!(chat.opened().id, "saved");
            assert_eq!(chat.model(), "fixture-model");
            assert_eq!(
                chat.opened().method,
                if mode == OpenMode::New {
                    Method::New
                } else {
                    Method::Resume
                }
            );
            let mut chunks = vec![];
            chat.prompt("early", |s| chunks.push(s.to_owned())).await?;
            assert_eq!(chunks, ["a", "b", "c"]);
            let id = chat.prompt("full", |s| assert_eq!(s, "complete")).await?;
            chat.revert_before(&id).await?;
            assert_eq!(
                chat.prompt("failed", |_| panic!()).await,
                Err(Error::TurnFailed)
            );
            chat.prompt("next", |s| assert_eq!(s, "next")).await?;
            Ok(())
        })
        .await
        .unwrap();
        released(dir).await;
    }
    assert_eq!(
        log(dir),
        [
            "initialize",
            "initialized",
            "thread/start",
            "turn/start",
            "turn/start",
            "thread/revert",
            "turn/start",
            "turn/start",
            "eof",
            "initialize",
            "initialized",
            "thread/resume",
            "turn/start",
            "turn/start",
            "thread/revert",
            "turn/start",
            "turn/start",
            "eof"
        ]
    );
}

#[tokio::test]
async fn only_matching_approval_reaches_the_reviewer() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    for with_host in [true, false] {
        let mut config = fixture(dir, "normal");
        if with_host {
            config = config.with_reviewer(|req| async move {
                assert_eq!(req.params["threadId"], "saved");
                assert_eq!(req.params["command"], "demo");
                true
            });
        }
        with_session(config, dir, OpenMode::New, async |chat| {
            let mut answers = vec![];
            for prompt in ["approval", "foreign", "question"] {
                chat.prompt(prompt, |s| answers.push(s.to_owned())).await?;
            }
            assert_eq!(
                answers,
                [
                    if with_host { "accept" } else { "decline" },
                    "decline",
                    "unanswered"
                ]
            );
            Ok(())
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn cancellation_orders_ack_and_completion_before_reuse() {
    for mode in ["normal", "reverse", "ignore"] {
        let tmp = tempdir().unwrap();
        let dir = tmp.path();
        let mut config = fixture(dir, mode);
        config.limits.cancel_grace = Duration::from_millis(500);
        with_session(config, dir, OpenMode::New, async |chat| {
            assert_eq!(
                chat.prompt_until("unsent", async {}, |_| panic!()).await,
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
            if mode == "ignore" {
                assert_eq!(result, Err(Error::CancelUnconfirmed));
                assert_eq!(
                    chat.prompt("unsent", |_| panic!()).await,
                    Err(Error::SessionClosed)
                );
            } else {
                assert_eq!(result, Err(Error::Cancelled));
                chat.prompt("reuse", |s| assert_eq!(s, "reuse")).await?;
            }
            Ok(())
        })
        .await
        .unwrap();
        released(dir).await;
        assert_eq!(
            log(dir).iter().filter(|m| *m == "turn/interrupt").count(),
            1
        );
    }
}

#[tokio::test]
async fn timeout_even_before_turn_id_and_output_overflow_interrupt_once() {
    for (question, expected) in [("delayed", Error::TimedOut), ("hold", Error::OutputLimit)] {
        let tmp = tempdir().unwrap();
        let dir = tmp.path();
        let mut config = fixture(dir, "normal");
        if question == "delayed" {
            config.limits.turn = Duration::from_millis(70);
        } else {
            config.limits.text_bytes = 4;
        }
        let result = with_session(config, dir, OpenMode::New, async |chat| {
            chat.prompt(question, |_| panic!()).await
        })
        .await;
        assert_eq!(result, Err(expected));
        assert_eq!(
            log(dir),
            [
                "initialize",
                "initialized",
                "thread/start",
                "turn/start",
                "turn/interrupt",
                "eof"
            ]
        );
        released(dir).await;
    }
}

#[tokio::test]
async fn uncertain_restore_or_configuration_change_never_starts_a_replacement() {
    for (mode, id, error) in [
        ("normal", "other", Error::SessionMismatch),
        ("normal", "missing", Error::Rpc(-32600)),
        ("mismatch", "saved", Error::Configuration),
    ] {
        let tmp = tempdir().unwrap();
        let dir = tmp.path();
        let result = with_session(
            fixture(dir, mode),
            dir,
            OpenMode::RestoreOrCreate(id),
            async |_| Ok(()),
        )
        .await;
        assert_eq!(result, Err(error));
        released(dir).await;
        assert_eq!(log(dir), ["initialize", "initialized", "thread/resume"]);
    }
}

#[tokio::test]
async fn crash_mismatched_rpc_and_dropped_turn_never_replay() {
    for (question, expected) in [
        ("crash", Error::Disconnected),
        ("bad", Error::InvalidResponse),
        ("hold", Error::Cancelled),
    ] {
        let tmp = tempdir().unwrap();
        let dir = tmp.path();
        with_session(fixture(dir, "normal"), dir, OpenMode::New, async |chat| {
            let (tx, rx) = tokio::sync::oneshot::channel();
            let mut tx = Some(tx);
            let result = tokio::select! {
                result = chat.prompt(question,|_|tx.take().unwrap().send(()).unwrap())=>result,
                ready=rx=>{ready.unwrap();Err(Error::Cancelled)}
            };
            assert_eq!(result, Err(expected));
            assert_eq!(
                chat.prompt("unsent", |_| panic!()).await,
                Err(Error::SessionClosed)
            );
            Ok(())
        })
        .await
        .unwrap();
        released(dir).await;
        assert_eq!(
            log(dir),
            ["initialize", "initialized", "thread/start", "turn/start"]
        );
    }
}

#[tokio::test]
async fn setup_deadline_and_invalid_configuration_are_bounded() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    for tool in ["*", "read"] {
        let mut bad = fixture(dir, "normal").trust_tool("math", tool);
        if tool == "*" {
            bad.mcp_servers
                .push(McpServer::Stdio(McpServerStdio::new("math", "calc")));
        }
        assert_eq!(
            with_session(bad, dir, OpenMode::New, async |_| Ok(())).await,
            Err(Error::InvalidMcp)
        );
    }
    let mut invalid = fixture(dir, "normal");
    invalid.mcp_servers.push(McpServer::Sse(McpServerSse::new(
        "bad",
        "https://example.test",
    )));
    assert_eq!(
        with_session(invalid, dir, OpenMode::New, async |_| Ok(())).await,
        Err(Error::UnsupportedMcp)
    );
    assert!(!dir.join("alive").exists());
    let mut config = fixture(dir, "stall");
    config.limits.setup = Duration::from_secs(1);
    assert_eq!(
        with_session(config, dir, OpenMode::New, async |_| Ok(())).await,
        Err(Error::TimedOut)
    );
    released(dir).await;
}

#[tokio::test]
async fn owned_native_connection_reuses_one_server_and_releases_it_before_restore() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let mut chat = Conversation::open(fixture(dir, "normal"), dir, OpenMode::New)
        .await
        .unwrap();
    let id = chat.opened().id.clone();
    for input in ["first", "second"] {
        let mut out = String::new();
        chat.prompt(input, |s| out.push_str(s)).await.unwrap();
        assert_eq!(out, input);
    }
    chat.disconnect().await.unwrap();
    released(dir).await;
    assert_eq!(
        log(dir),
        [
            "initialize",
            "initialized",
            "thread/start",
            "turn/start",
            "turn/start",
            "eof"
        ]
    );
    let chat = Conversation::open(fixture(dir, "normal"), dir, OpenMode::RestoreOnly(&id))
        .await
        .unwrap();
    assert_eq!(chat.opened().id, id);
    assert_eq!(chat.opened().method, Method::Resume);
    chat.disconnect().await.unwrap();
    released(dir).await;
}

#[tokio::test]
async fn standalone_model_catalog_pages_without_opening_threads() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let config = fixture(dir, "vision");
    let models = list_models(&config, dir).await.unwrap();
    assert_eq!(
        models.iter().map(|m| m.model.as_str()).collect::<Vec<_>>(),
        ["different", "fixture-model"]
    );
    assert_eq!(
        log(dir),
        [
            "initialize",
            "initialized",
            "model/list",
            "model/list",
            "eof"
        ]
    );
    released(dir).await;
}

#[tokio::test]
async fn ephemeral_threads_send_ephemeral_true_and_unsubscribe_cleanly() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let mut config = fixture(dir, "ephemeral");
    config.ephemeral = true;
    let mut chat = Conversation::open(config, dir, OpenMode::New)
        .await
        .unwrap();
    assert_eq!(chat.opened().id, "saved");
    assert!(!dir.join("saved").exists());
    chat.close().await.unwrap();
    chat.disconnect().await.unwrap();
    released(dir).await;
    assert_eq!(
        log(dir),
        [
            "initialize",
            "initialized",
            "thread/start",
            "thread/unsubscribe",
            "eof"
        ]
    );
}

#[tokio::test]
async fn codex_retry_error_publishes_retry_notice() {
    use acp_client::adapters::events::{Notice, SessionEvent};
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let mut chat = Conversation::open(fixture(dir, "normal"), dir, OpenMode::New)
        .await
        .unwrap();
    let mut events = chat.subscribe();
    let mut text = String::new();
    chat.prompt("retry", |chunk| text.push_str(chunk))
        .await
        .unwrap();
    assert_eq!(text, "draftfinal");
    let mut saw_retry = false;
    while let Ok(ev) = events.try_recv() {
        if ev == SessionEvent::Notice(Notice::Retry) {
            saw_retry = true;
        }
    }
    assert!(saw_retry, "expected SessionEvent::Notice(Notice::Retry)");
    chat.disconnect().await.unwrap();
    released(dir).await;
}
