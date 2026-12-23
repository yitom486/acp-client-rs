#![cfg(all(feature = "test-agent", feature = "runtimes"))]
use acp_client::{
    Error, OpenMode,
    adapters::runtime::{BUILTINS, Launch, Protocol, Turn, lookup},
};
use std::{path::Path, time::Duration};
use tempfile::tempdir;

fn launch(name: &str) -> Launch<'static> {
    Launch::new(
        lookup(name).unwrap(),
        Path::new(env!("CARGO_BIN_EXE_runtime-test-agent")),
    )
}

#[test]
fn registry_only_selects_direct_cli_protocols() {
    let ids: Vec<_> = BUILTINS.iter().map(|r| r.id).collect();
    assert_eq!(
        ids,
        [
            "codex-native",
            "claude-native",
            "pi-native",
            "antigravity-cli",
            "copilot",
            "opencode",
            "cursor-cli",
            "deepseek"
        ]
    );
    for (alias, id) in [
        ("codex", "codex-native"),
        ("codex-app-server", "codex-native"),
        ("claude", "claude-native"),
        ("claude-stream-json", "claude-native"),
        ("agy", "antigravity-cli"),
        ("cursor", "cursor-cli"),
        ("pi", "pi-native"),
    ] {
        assert_eq!(lookup(alias).unwrap().id, id);
    }
    for id in [
        "codex-acp",
        "claude-sdk",
        "claude-agent-acp",
        "agy-acp",
        "gemini",
        "opencode-v2",
        "untrusted-cli",
    ] {
        assert!(lookup(id).is_none(), "{id}");
    }
    for (program, protocol) in [
        ("codex", Protocol::Codex),
        ("claude", Protocol::Claude),
        ("pi", Protocol::Pi),
    ] {
        let r = lookup(program).unwrap();
        assert_eq!(r.program, Some(program));
        assert_eq!(r.protocol, protocol);
    }
}

#[test]
fn cli_programs_and_lookup_names_are_unique() {
    let mut programs = std::collections::HashSet::new();
    let mut names = std::collections::HashSet::new();
    for runtime in BUILTINS {
        assert_eq!(runtime.dialect.is_some(), runtime.protocol == Protocol::Acp);
        let program = runtime.program.expect("each built-in targets a local CLI");
        assert!(programs.insert(program), "duplicate CLI: {program}");
        for name in std::iter::once(runtime.id).chain(runtime.aliases.iter().copied()) {
            assert!(!name.is_empty() && name.trim() == name);
            assert!(names.insert(name), "duplicate ID or alias: {name}");
            assert_eq!(lookup(name).unwrap().id, runtime.id);
        }
    }
}

#[test]
fn acp_recipes_use_cli_subcommands_directly() {
    let exe = std::env::current_exe().unwrap();
    for (id, program, args) in [
        ("copilot", Some("copilot"), vec!["--acp", "--stdio"]),
        ("opencode", Some("opencode"), vec!["acp"]),
        ("cursor-cli", Some("agent"), vec!["acp"]),
        ("deepseek", Some("dsh"), vec!["--profile", "acp"]),
        ("antigravity-cli", Some("agy"), vec!["acp"]),
        ("agy", Some("agy"), vec!["acp"]),
    ] {
        let r = lookup(id).unwrap();
        assert_eq!(r.program, program);
        let cfg = r.acp_config(&exe).unwrap();
        assert_eq!(cfg.command(), exe);
        assert_eq!(cfg.arguments(), args);
    }
    assert!(lookup("pi").unwrap().acp_config(&exe).is_err());
    assert!(
        lookup("agy")
            .unwrap()
            .acp_config(Path::new("./agent"))
            .is_err()
    );
}

async fn exercise(id: &str, exe: &Path) {
    let dir = tempdir().unwrap();
    let mut saved = None;
    for _ in 0..2 {
        let launch = Launch::new(lookup(id).unwrap(), exe);
        let mode = saved
            .as_deref()
            .map_or(OpenMode::New, OpenMode::RestoreOnly);
        let mut chat = launch.open(dir.path(), mode).await.unwrap();
        if let Some(previous) = saved {
            assert_eq!(chat.opened().id, previous);
        }
        saved = Some(chat.opened().id.clone());
        for text in ["first", "fallback"] {
            let mut out = String::new();
            chat.prompt(text, |s| out.push_str(s)).await.unwrap();
            assert_eq!(out, text, "{id}");
        }
        chat.disconnect().await.unwrap();
    }
}

#[tokio::test]
async fn standard_acp_recipes_open_stream_and_restore() {
    for r in BUILTINS.iter().filter(|r| r.protocol == Protocol::Acp) {
        exercise(r.id, launch(r.id).program).await;
    }
}

#[tokio::test]
async fn pi_settles_and_claude_declines_tools_without_duplicate_text() {
    for id in ["pi", "claude"] {
        exercise(id, launch(id).program).await;
    }
}

#[tokio::test]
async fn codex_keeps_native_turn_id() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("mode"), "normal").unwrap();
    let launch = Launch::new(
        lookup("codex-native").unwrap(),
        Path::new(env!("CARGO_BIN_EXE_codex-test-server")),
    );
    let mut chat = launch.open(dir.path(), OpenMode::New).await.unwrap();
    assert_eq!(chat.opened().id, "saved");
    assert!(matches!(chat.prompt("hi",|_|{}).await.unwrap(),Turn::Codex(id) if id=="t1"));
    chat.disconnect().await.unwrap();
}

#[tokio::test]
async fn reject_untrusted_or_ambiguous_launch_inputs() {
    let dir = tempdir().unwrap();
    for (id, mode, err) in [
        ("pi", OpenMode::RestoreOnly("../file"), Error::Configuration),
        (
            "pi",
            OpenMode::RestoreOrCreate("00000000-0000-0000-0000-000000000000"),
            Error::SessionMismatch,
        ),
    ] {
        assert_eq!(launch(id).open(dir.path(), mode).await.err(), Some(err));
    }
}

#[tokio::test]
async fn mismatches_limits_and_idle_close_the_native_session() {
    let dir = tempdir().unwrap();
    for (agent, text, err) in [
        ("pi", "wrong", Error::InvalidResponse),
        ("claude-native", "wrong", Error::SessionMismatch),
        ("pi", "stall", Error::IdleTimedOut),
        ("claude-native", "large", Error::OutputLimit),
    ] {
        let mut l = launch(agent);
        if text == "stall" {
            l.limits.idle = Some(Duration::from_millis(100));
        }
        if text == "large" {
            l.limits.text_bytes = 3;
        }
        let mut chat = l.open(dir.path(), OpenMode::New).await.unwrap();
        assert_eq!(chat.prompt(text, |_| panic!()).await.err(), Some(err));
        assert_eq!(
            chat.prompt("retry", |_| panic!()).await.err(),
            Some(Error::SessionClosed)
        );
        chat.disconnect().await.unwrap();
    }
}

#[tokio::test]
async fn cancellation_before_write_is_safe_and_after_write_is_uncertain() {
    let dir = tempdir().unwrap();
    let mut l = launch("pi");
    l.limits.cancel_grace = Duration::from_millis(75);
    let mut chat = l.open(dir.path(), OpenMode::New).await.unwrap();
    assert_eq!(
        chat.prompt_until("unused", async {}, |_| panic!())
            .await
            .err(),
        Some(Error::Cancelled)
    );
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mut tx = Some(tx);
    let turn = chat.prompt_until("hold", async { rx.await.unwrap() }, |_| {
        tx.take().unwrap().send(()).unwrap()
    });
    assert_eq!(turn.await.err(), Some(Error::CancelUnconfirmed));
    assert_eq!(
        chat.prompt("retry", |_| panic!()).await.err(),
        Some(Error::SessionClosed)
    );
}

use acp_client::{
    adapters::{
        events::{Notice, SessionEvent},
        runtime::{PromptRequest, SessionUpdate, StopReason},
        stdio,
    },
    prompt::{ContentBlock, ImageContent},
};
use std::{
    future::pending,
    sync::{Arc, Mutex},
};

#[tokio::test]
async fn typed_prompts_are_session_bound_and_stream_once() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("mode"), "normal").unwrap();
    for name in ["opencode", "pi", "claude", "codex"] {
        let mut l = launch(name);
        if name == "codex" {
            l.program = Path::new(env!("CARGO_BIN_EXE_codex-test-server"));
        }
        let mut chat = l.open(dir.path(), OpenMode::New).await.unwrap();
        let id = chat.opened().id.clone();
        let mut meta = chat.subscribe();
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        chat.on_update(move |e| sink.lock().unwrap().push(e));
        let req = PromptRequest::new("wrong", vec!["x".into()]);
        assert_eq!(
            chat.prompt_acp(req, pending()).await.err(),
            Some(Error::SessionMismatch)
        );
        let native = matches!(name, "pi" | "claude");
        let mut blocks = vec![
            if native {
                "image"
            } else if name == "codex" {
                "mapped-plan"
            } else {
                "hi"
            }
            .into(),
        ];
        if native {
            blocks.push(ContentBlock::Image(ImageContent::new("eA==", "image/png")));
        }
        let result = chat
            .prompt_acp(PromptRequest::new(id.clone(), blocks), pending())
            .await
            .unwrap();
        assert_eq!(
            result.stop_reason,
            if native {
                StopReason::MaxTokens
            } else {
                StopReason::EndTurn
            }
        );
        let updates = std::mem::take(&mut *events.lock().unwrap());
        assert!(updates.iter().all(|u| u.session_id.to_string() == id));
        let count = updates
            .iter()
            .filter(|u| matches!(u.update, SessionUpdate::AgentMessageChunk(_)))
            .count();
        assert!(count > 0, "{name}");
        use acp_client::adapters::events::ToolKind;
        let kind = if name == "codex" {
            ToolKind::Execute
        } else {
            ToolKind::Read
        };
        assert!(
            updates
                .iter()
                .any(|u| matches!(&u.update,SessionUpdate::ToolCall(call) if call.kind==kind)),
            "{name}"
        );
        assert!(!serde_json::to_string(&updates).unwrap().contains("secret"));
        if name == "codex" {
            let mut exits = vec![];
            while let Ok(event) = meta.try_recv() {
                if let SessionEvent::ShellExit { id, code } = event {
                    exits.push((id, code));
                }
            }
            assert_eq!(exits, vec![("cmd".to_string(), 17)]);
        }
        if name == "opencode" {
            assert!(updates.iter().any(|u|matches!(&u.update,SessionUpdate::UsageUpdate(v) if v.cost.as_ref().is_some_and(|c|c.amount==0.25 && c.currency=="USD"))));
            assert!(updates.iter().any(|u|matches!(&u.update,SessionUpdate::AgentMessageChunk(chunk) if chunk.message_id.as_ref().is_some_and(|id|id.to_string()=="answer"))));
        }
        if name == "codex" {
            assert!(updates.iter().any(|u|matches!(&u.update,SessionUpdate::Plan(plan) if plan.entries[0].content=="verify")));
        }
        if native {
            assert_eq!(count, 1);
            let usage = result.usage.unwrap();
            assert_eq!(
                (
                    usage.total_tokens,
                    usage.input_tokens,
                    usage.output_tokens,
                    usage.cached_read_tokens
                ),
                (9, 7, 2, Some(3))
            );
            assert!(
                updates
                    .iter()
                    .any(|u| matches!(u.update, SessionUpdate::ToolCall(_)))
            );
            assert!(
                updates
                    .iter()
                    .any(|u| matches!(u.update, SessionUpdate::ToolCallUpdate(_)))
            );
        }
        chat.disconnect().await.unwrap();
    }
}

#[tokio::test]
async fn long_lived_claude_task_snapshot_is_bounded_after_subscriber_lag() {
    use acp_client::adapters::runtime::{Feature, Support};
    let tmp = tempdir().unwrap();
    let mut chat = launch("claude")
        .open(tmp.path(), OpenMode::New)
        .await
        .unwrap();
    let mut events = chat.subscribe();
    let id = chat.opened().id.clone();
    assert_eq!(
        chat.capabilities().get(Feature::TaskActivity).available,
        Support::Unknown
    );
    for i in 0..300 {
        chat.prompt(&format!("task-{i}"), |_| panic!())
            .await
            .unwrap();
    }
    assert!(matches!(
        events.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_))
    ));
    let observed = chat.capabilities().get(Feature::TaskActivity);
    assert_eq!(observed.declared, Support::Unknown);
    assert_eq!(observed.available, Support::Yes);
    let snapshot = chat.tasks();
    assert_eq!(snapshot.len(), 256);
    assert_eq!(snapshot.first().unwrap().task_id, "44");
    assert_eq!(snapshot.last().unwrap().task_id, "299");
    assert!(
        snapshot
            .iter()
            .all(|t| t.run_id.is_none() && t.status.as_deref() == Some("completed"))
    );
    let mut text = String::new();
    chat.prompt("after", |chunk| text.push_str(chunk))
        .await
        .unwrap();
    assert_eq!(chat.opened().id, id);
    assert_eq!(text, "after");
    chat.disconnect().await.unwrap();
}

#[tokio::test]
async fn native_tool_progress_is_scoped_redacted_and_keeps_failure_visible() {
    use acp_client::adapters::events::{ToolCallStatus as Status, ToolKind};
    use acp_client::adapters::runtime::{NativePayload, ToolPayload};
    for name in ["pi", "claude"] {
        let tmp = tempdir().unwrap();
        let mut chat = launch(name).open(tmp.path(), OpenMode::New).await.unwrap();
        let mut events = chat.subscribe();
        let (send, mut updates) = tokio::sync::mpsc::unbounded_channel();
        chat.on_update(move |note| send.send(note).unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        let session = chat.opened().id.clone();
        chat.on_native_event(move |e| {
            assert_eq!(e.session_id, session);
            assert_eq!(e.turn_id, None);
            assert_eq!(e.protocol, lookup(name).unwrap().protocol);
            let NativePayload::Tool(t) = e.payload else {
                return;
            };
            assert_eq!(t.id, "t");
            match t.source {
                ToolPayload::Pi(frame) if t.start => assert_eq!(frame["args"]["private"], "secret"),
                ToolPayload::Pi(frame) if t.status == Some(Status::Failed) => {
                    assert_eq!(frame["result"]["details"]["diff"], "private diff")
                }
                ToolPayload::Pi(frame) => assert_eq!(frame["partialResult"]["text"], "secret"),
                ToolPayload::Claude {
                    block,
                    message_id,
                    uuid,
                    result,
                } if t.start => {
                    assert_eq!(message_id, Some("m1"));
                    assert_eq!(uuid, Some("u1"));
                    assert!(result.is_none());
                    assert_eq!(block["input"]["secret"], true);
                    assert!(!block.to_string().contains("hidden"));
                }
                ToolPayload::ClaudeProgress(frame) => assert_eq!(frame["elapsed_time_seconds"], 1),
                ToolPayload::Claude { block, result, .. } => {
                    assert_eq!(block["content"], "secret");
                    assert_eq!(result.unwrap()["structuredPatch"][0], "private diff");
                }
                _ => panic!("unexpected native tool"),
            }
            tx.send((t.start, t.status.unwrap())).unwrap();
        });
        let mut text = String::new();
        chat.prompt("activity", |s| text.push_str(s)).await.unwrap();
        assert_eq!(
            rx.try_iter().collect::<Vec<_>>(),
            [
                (true, Status::InProgress),
                (false, Status::InProgress),
                (false, Status::Failed)
            ]
        );
        assert_eq!(text, "activity");
        let mut statuses = vec![];
        while let Ok(note) = updates.try_recv() {
            assert_eq!(note.session_id.to_string(), chat.opened().id);
            assert!(!serde_json::to_string(&note).unwrap().contains("secret"));
            match note.update {
                SessionUpdate::ToolCall(t) => {
                    assert_eq!(t.tool_call_id.to_string(), "t");
                    statuses.push(t.status);
                }
                SessionUpdate::ToolCallUpdate(t) => {
                    assert_eq!(t.tool_call_id.to_string(), "t");
                    if t.fields.status == Some(Status::InProgress) {
                        assert_eq!(t.fields.kind, Some(ToolKind::Read));
                    }
                    statuses.push(t.fields.status.unwrap());
                }
                _ => {}
            }
        }
        assert_eq!(
            statuses,
            [Status::InProgress, Status::InProgress, Status::Failed],
            "{name}"
        );
        let mut notices = vec![];
        while let Ok(event) = events.try_recv() {
            assert!(!format!("{event:?}").contains("secret"));
            if matches!(
                event,
                SessionEvent::Notice(_) | SessionEvent::CommandsChanged { .. }
            ) {
                notices.push(event);
            }
        }
        if name == "claude" {
            assert_eq!(
                notices,
                [
                    SessionEvent::Notice(Notice::Retry),
                    SessionEvent::CommandsChanged { count: 1 }
                ]
            );
            assert_eq!(chat.command_names().await.unwrap().unwrap(), ["compact"]);
            assert!(chat.controls().compact);
            chat.prompt("clear-commands", |_| panic!()).await.unwrap();
            assert_eq!(
                events.try_recv().unwrap(),
                SessionEvent::CommandsChanged { count: 0 }
            );
            assert_eq!(chat.capabilities().commands, Some(vec![]));
            assert!(!chat.controls().compact);
        }
        chat.disconnect().await.unwrap();
    }
}

#[tokio::test]
async fn model_selection_and_controls_follow_the_active_protocol() {
    let dir = tempdir().unwrap();
    for (name, target) in [("pi", "org/b"), ("claude", "b"), ("copilot", "b")] {
        let mut chat = launch(name).open(dir.path(), OpenMode::New).await.unwrap();
        assert!(chat.model_ids().await.unwrap().iter().any(|s| s == target));
        assert_eq!(
            chat.select_model("unknown").await,
            Err(Error::Configuration)
        );
        chat.select_model(target).await.unwrap();
        assert_eq!(chat.model(), Some(target));
        if name != "copilot" {
            assert_eq!(chat.command_names().await.unwrap().unwrap(), ["fixture"]);
            assert_eq!(
                chat.set_thinking("invalid").await,
                Err(Error::Configuration)
            );
            chat.set_thinking(if name == "pi" { "high" } else { "4096" })
                .await
                .unwrap();
        }
        assert_eq!(chat.controls().compact, name == "pi");
        assert_eq!(chat.controls().archive, name == "copilot");
        if name == "pi" {
            assert_eq!(chat.compact().await.unwrap(), None);
        } else {
            assert_eq!(chat.compact().await, Err(Error::MethodNotFound));
        }
        assert_eq!(chat.fork().await, Err(Error::MethodNotFound));
        chat.disconnect().await.unwrap();
    }
}

#[tokio::test]
async fn explicit_account_and_session_operations_use_the_advertised_methods() {
    let dir = tempdir().unwrap();
    let l = launch("cursor");
    let cfg = || l.runtime.acp_config(l.program).unwrap();
    let limits = stdio::Limits {
        setup: Duration::from_secs(3),
        ..Default::default()
    };
    assert_eq!(
        stdio::authenticate(cfg(), "unknown", limits).await,
        Err(Error::Configuration)
    );
    stdio::authenticate(cfg(), "local", limits).await.unwrap();
    assert_eq!(
        stdio::auth_status(cfg(), limits).await.unwrap().state,
        agent_client_protocol::v1::schema::AuthState::Authenticated
    );
    assert!(
        stdio::quota_status(cfg(), limits)
            .await
            .unwrap()
            .pools
            .is_empty()
    );
    stdio::session_options(cfg(), dir.path(), limits)
        .await
        .unwrap();
    stdio::unarchive(cfg(), "existing", limits).await.unwrap();
    stdio::logout(cfg(), limits).await.unwrap();
    let mut chat = l
        .open_acp(dir.path(), OpenMode::New, limits.into(), Some("local"))
        .await
        .unwrap();
    chat.acp_mut()
        .unwrap()
        .run(async |c| {
            assert_eq!(
                c.status().await?,
                agent_client_protocol::v1::schema::SessionStatus::Open
            );
            assert_eq!(c.set_title(" ").await, Err(Error::Configuration));
            assert_eq!(c.set_title("new").await?, "new");
            Ok(())
        })
        .await
        .unwrap();
    chat.disconnect().await.unwrap();
}

#[tokio::test]
async fn dialect_recognition_is_local_to_the_chosen_runtime() {
    use serde_json::json;
    assert_eq!(
        stdio::Dialect::Copilot
            .exit_code(&json!({"contents":[{"type":"shell_exit","exitCode":4}]})),
        Some(4)
    );
    assert_eq!(
        stdio::Dialect::OpenCode.exit_code(&json!({"metadata":{"exit":-1}})),
        Some(-1)
    );
    assert_eq!(
        stdio::Dialect::Antigravity.exit_code(&json!({"exit_code":123456789123_i64})),
        None
    );
    let dir = tempdir().unwrap();
    let text = "Upgrade your plan to continue";
    for name in ["cursor", "copilot"] {
        let mut chat = launch(name).open(dir.path(), OpenMode::New).await.unwrap();
        let mut sub = chat.subscribe();
        let mut out = String::new();
        chat.prompt(text, |s| out.push_str(s)).await.unwrap();
        if name == "cursor" {
            assert_eq!(sub.try_recv().unwrap(), SessionEvent::Notice(Notice::Quota));
            assert!(out.is_empty());
        } else {
            assert_eq!(out, text);
        }
        chat.disconnect().await.unwrap();
    }
}

#[tokio::test]
async fn runtime_mcp_requirements_are_isolated_and_do_not_grant_tools() {
    use acp_client::adapters::{
        mcp::{McpServer, McpServerStdio},
        runtime::{Feature, NewSessionRequest, Support},
    };
    let dir = tempdir().unwrap();
    let servers = || vec![McpServer::Stdio(McpServerStdio::new("math", "fixture"))];
    let request = || NewSessionRequest::new(dir.path()).mcp_servers(servers());
    let mut group = launch("opencode").sessions(dir.path()).unwrap();
    let a = group.new_session(request()).await.unwrap().session_id;
    let b = group.new_session(request()).await.unwrap().session_id;
    for id in [&a, &b] {
        group.require_mcp_tool(id, "math", "add").await.unwrap();
    }
    let ma = group.monitor_mcp(&a, "math").await.unwrap();
    let mb = group.monitor_mcp(&b, "math").await.unwrap();
    let mut first = ma.discovered_tools(&["subtract"]).unwrap();
    let _second = mb.discovered_tools(&["add"]).unwrap();
    assert_eq!(group.ensure_mcp(&a).await, Err(Error::McpUnavailable));
    group.ensure_mcp(&b).await.unwrap();
    first.replace_tools(&["add"]).unwrap();
    group.ensure_mcp(&a).await.unwrap();
    assert_eq!(
        group
            .capabilities(&a)
            .unwrap()
            .get(Feature::McpDiscovery)
            .available,
        Support::Yes
    );
    let (_, run) = group
        .start_turn(PromptRequest::new(a.clone(), vec!["hold".into()]))
        .unwrap();
    assert_eq!(group.ensure_mcp(&a).await, Err(Error::SessionAlreadyOpen));
    group.ensure_mcp(&b).await.unwrap();
    drop(run);
    ma.revoke();
    assert_eq!(group.ensure_mcp(&a).await, Err(Error::McpUnavailable));
    group.ensure_mcp(&b).await.unwrap();
    group.disconnect().await.unwrap();
    assert!(!mb.is_ready());

    let options = stdio::SessionOptions {
        mcp_servers: servers(),
        ..Default::default()
    };
    let mut chat = launch("opencode")
        .open_acp(dir.path(), OpenMode::New, options, None)
        .await
        .unwrap();
    assert_eq!(
        chat.require_mcp_tool("other", "add").await,
        Err(Error::InvalidMcp)
    );
    chat.require_mcp_tool("math", "add").await.unwrap();
    let monitor = chat.monitor_mcp("math").await.unwrap();
    let _connection = monitor.discovered_tools(&["add"]).unwrap();
    chat.ensure_mcp().await.unwrap();
    monitor.revoke();
    let (handle, run) = chat
        .start_turn(PromptRequest::new(
            chat.opened().id.clone(),
            vec!["hold".into()],
        ))
        .unwrap();
    assert_eq!(run.await.unwrap_err(), Error::McpUnavailable);
    assert_eq!(
        handle.snapshot().outcome,
        acp_client::adapters::runtime::Outcome::NotSent
    );
    chat.disconnect().await.unwrap();
    for name in ["pi", "claude"] {
        let mut group = launch(name).sessions(dir.path()).unwrap();
        if name == "pi" {
            assert_eq!(
                group.new_session(request()).await.unwrap_err(),
                Error::UnsupportedMcp
            );
        }
        let mut chat = launch(name).open(dir.path(), OpenMode::New).await.unwrap();
        assert_eq!(
            chat.require_mcp_tool("math", "add").await,
            Err(Error::UnsupportedMcp)
        );
        assert_eq!(chat.ensure_mcp().await, Err(Error::UnsupportedMcp));
        chat.disconnect().await.unwrap();
    }
}

#[tokio::test]
async fn claude_mcp_checks_actual_status_and_refreshes_before_sending() {
    use acp_client::adapters::{
        mcp::{HttpHeader, McpServer, McpServerHttp},
        runtime::{Feature, NativeTools, Outcome, Support},
    };
    let dir = tempdir().unwrap();
    let mode = dir.path().join("mcp-mode");
    let tools = || {
        NativeTools::default()
            .with_claude_mcp_servers(vec![McpServer::Http(
                McpServerHttp::new("math", "https://example.test/mcp")
                    .headers(vec![HttpHeader::new("Authorization", "fixture-secret")]),
            )])
            .unwrap()
    };
    for (value, error) in [
        ("failed", Error::McpUnavailable),
        ("login", Error::AuthenticationRequired),
    ] {
        std::fs::write(&mode, value).unwrap();
        let result = launch("claude")
            .open_native(dir.path(), OpenMode::New, tools())
            .await;
        assert_eq!(result.err(), Some(error));
    }
    std::fs::write(&mode, "ok").unwrap();
    let mut chat = launch("claude")
        .open_native(dir.path(), OpenMode::New, tools())
        .await
        .unwrap();
    assert_eq!(
        chat.require_mcp_tool("math", "*").await,
        Err(Error::InvalidMcp)
    );
    chat.require_mcp_tool("math", "add").await.unwrap();
    chat.ensure_mcp().await.unwrap();
    assert_eq!(
        chat.capabilities().get(Feature::McpDiscovery).available,
        Support::Yes
    );
    std::fs::write(&mode, "missing").unwrap();
    let (handle, run) = chat
        .start_turn(PromptRequest::new(
            chat.opened().id.clone(),
            vec!["test".into()],
        ))
        .unwrap();
    assert_eq!(run.await.unwrap_err(), Error::McpUnavailable);
    assert_eq!(handle.snapshot().outcome, Outcome::NotSent);
    assert_eq!(
        chat.capabilities().get(Feature::McpDiscovery).available,
        Support::No
    );
    chat.disconnect().await.unwrap();
}

#[tokio::test]
async fn native_mcp_config_is_explicit_and_protocol_specific() {
    use acp_client::adapters::{
        mcp::{McpServer, McpServerStdio},
        runtime::NativeTools,
    };
    let dir = tempdir().unwrap();
    let server = |id: &str| McpServer::Stdio(McpServerStdio::new(id.to_owned(), "fixture"));
    for servers in [vec![server("a"), server("a")], vec![server("a__b")]] {
        assert!(matches!(
            NativeTools::default().with_claude_mcp_servers(servers),
            Err(Error::InvalidMcp)
        ));
    }
    for name in ["read", "mcp__x__*", "mcp__x__a,b", "mcp__x__"] {
        assert!(matches!(
            NativeTools::default().with_pi_mcp(dir.path(), &[name]),
            Err(Error::InvalidMcp)
        ));
    }
    let pi = NativeTools::default()
        .with_pi_mcp(dir.path(), &["mcp__x__a"])
        .unwrap();
    let claude = NativeTools::default()
        .with_claude_mcp_servers(vec![server("x")])
        .unwrap();
    for (id, tools) in [("pi", claude), ("claude", pi)] {
        assert_eq!(
            launch(id)
                .open_native(dir.path(), OpenMode::New, tools)
                .await
                .err(),
            Some(Error::Configuration)
        );
    }
}

#[tokio::test]
async fn native_cancel_requires_both_ack_and_interrupted_terminal() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("confirm"), "").unwrap();
    for name in ["pi", "claude"] {
        let mut chat = launch(name).open(dir.path(), OpenMode::New).await.unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let mut tx = Some(tx);
        assert_eq!(
            chat.prompt_until("hold", async { rx.await.unwrap() }, |_| tx
                .take()
                .unwrap()
                .send(())
                .unwrap())
                .await
                .err(),
            Some(Error::Cancelled)
        );
        assert_eq!(
            chat.prompt("retry", |_| panic!()).await.err(),
            Some(Error::SessionClosed)
        );
    }
}
#[tokio::test]
async fn claude_interrupt_requires_ack_and_explicit_abort_reason() {
    use acp_client::adapters::runtime::Outcome;
    for (reason, expected) in [
        ("aborted_streaming", Outcome::Cancelled),
        ("aborted_tools", Outcome::Cancelled),
        ("api_error", Outcome::CancelUnconfirmed),
        ("completed", Outcome::CancelUnconfirmed),
        ("missing-ack", Outcome::CancelUnconfirmed),
    ] {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("terminal-reason"), reason).unwrap();
        let mut launch = launch("claude");
        launch.limits.cancel_grace = Duration::from_millis(500);
        let mut chat = launch.open(dir.path(), OpenMode::New).await.unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        chat.on_update(move |_| {
            let _ = tx.send(());
        });
        let req = PromptRequest::new(chat.opened().id.clone(), vec!["hold".into()]);
        let (handle, run) = chat.start_turn(req).unwrap();
        let (result, ()) = tokio::join!(run, async {
            rx.recv().await.unwrap();
            assert!(handle.cancel());
        });
        assert_eq!(handle.snapshot().outcome, expected, "{reason}");
        assert_eq!(
            result.unwrap_err(),
            if expected == Outcome::Cancelled {
                Error::Cancelled
            } else {
                Error::CancelUnconfirmed
            }
        );
    }
}

#[tokio::test]
async fn pi_steer_blocks_rejects_reordered_text_then_accepts_images() {
    let dir = tempdir().unwrap();
    let mut chat = launch("pi").open(dir.path(), OpenMode::New).await.unwrap();
    let (tx, rx) = acp_client::adapters::codex::steering();
    let image = ContentBlock::Image(ImageContent::new("eA==", "image/png"));
    let (turn, steer) = tokio::join!(
        chat.prompt_steerable("hold", rx, pending(), |_| {}),
        async {
            assert_eq!(
                tx.steer_blocks(vec![image.clone(), "text".into()]).await,
                Err(Error::UnsupportedBlock("text after Pi image"))
            );
            tx.steer_blocks(vec!["image".into(), image]).await
        }
    );
    turn.unwrap();
    steer.unwrap();
    chat.disconnect().await.unwrap();
}

#[tokio::test]
async fn pi_steer_is_bound_to_one_turn_even_when_settlement_precedes_ack() {
    let dir = tempdir().unwrap();
    let mut chat = launch("pi").open(dir.path(), OpenMode::New).await.unwrap();
    let (tx, rx) = acp_client::adapters::codex::steering();
    let (turn, steer) = tokio::join!(
        chat.prompt_steerable("hold", rx, pending(), |_| {}),
        tx.steer("append")
    );
    turn.unwrap();
    steer.unwrap();
    assert_eq!(tx.steer("too late").await, Err(Error::SessionClosed));
    chat.disconnect().await.unwrap();
}

#[tokio::test]
async fn filesystem_and_terminal_are_explicit_scoped_host_callbacks() {
    use agent_client_protocol::v1::schema::{
        CreateTerminalResponse, KillTerminalResponse, ReadTextFileResponse,
        ReleaseTerminalResponse, TerminalExitStatus, TerminalOutputResponse,
        WaitForTerminalExitResponse, WriteTextFileResponse,
    };
    let dir = tempdir().unwrap();
    let services = stdio::ClientServices::default()
        .create_terminal(|_| async { Ok(CreateTerminalResponse::new("owned")) });
    assert_eq!(
        launch("cursor")
            .open_acp_with_services(
                dir.path(),
                OpenMode::New,
                Default::default(),
                None,
                services
            )
            .await
            .err(),
        Some(Error::Configuration)
    );
    std::fs::write(dir.path().join("services"), "").unwrap();
    let services = stdio::ClientServices::default()
        .read_text_file(|req| async move {
            assert_eq!(req.path, Path::new("/virtual"));
            Ok(ReadTextFileResponse::new("in-memory"))
        })
        .write_text_file(|req| async move {
            assert_eq!(req.content, "value");
            Ok(WriteTextFileResponse::new())
        })
        .create_terminal(|req| async move {
            assert_eq!(req.command, "virtual");
            Ok(CreateTerminalResponse::new("owned"))
        })
        .terminal_output(|req| async move {
            assert_eq!(req.terminal_id.to_string(), "owned");
            Ok(TerminalOutputResponse::new("mock", false))
        })
        .kill_terminal(|_| async { Ok(KillTerminalResponse::new()) })
        .wait_for_terminal_exit(|_| async {
            Ok(WaitForTerminalExitResponse::new(TerminalExitStatus::new()))
        })
        .release_terminal(|_| async { Ok(ReleaseTerminalResponse::new()) });
    let mut chat = launch("cursor")
        .open_acp_with_services(
            dir.path(),
            OpenMode::New,
            Default::default(),
            None,
            services,
        )
        .await
        .unwrap();
    chat.prompt("host-calls", |_| panic!()).await.unwrap();
    chat.disconnect().await.unwrap();
}

#[tokio::test]
async fn provider_setup_and_cursor_operations_require_current_authority() {
    use agent_client_protocol::v1::schema::{LlmProtocol, SetProviderRequest};
    let dir = tempdir().unwrap();
    let services = stdio::ClientServices::default().disable_provider("main");
    assert_eq!(
        launch("opencode")
            .open_acp_with_services(
                dir.path(),
                OpenMode::New,
                Default::default(),
                None,
                services
            )
            .await
            .err(),
        Some(Error::Configuration)
    );
    for target in ["live", "no-ack"] {
        let services = stdio::ClientServices::default().with_provider(SetProviderRequest::new(
            "main",
            LlmProtocol::OpenAi,
            "http://127.0.0.1:1",
        ));
        let mut chat = launch("opencode")
            .open_acp_with_services(
                dir.path(),
                OpenMode::New,
                Default::default(),
                None,
                services,
            )
            .await
            .unwrap();
        assert!(!chat.controls().rewind);
        chat.prompt("positions", |_| {}).await.unwrap();
        assert!(chat.controls().rewind);
        assert_eq!(chat.rewind("removed").await, Err(Error::Configuration));
        assert_eq!(chat.fork_at("live").await.unwrap(), "branch");
        if target == "live" {
            chat.rewind(target).await.unwrap();
            assert!(!chat.controls().rewind);
            assert_eq!(chat.fork_at(target).await, Err(Error::Configuration));
        } else {
            assert_eq!(chat.rewind(target).await, Err(Error::InvalidResponse));
            assert_eq!(
                chat.prompt("unsafe", |_| panic!()).await.err(),
                Some(Error::SessionClosed)
            );
        }
        chat.disconnect().await.unwrap();
    }
}

#[tokio::test]
async fn sessionless_dialect_messages_only_reach_the_live_session() {
    let dir = tempdir().unwrap();
    let services = stdio::ClientServices::default().cursor_questions(|questions| async move {
        assert_eq!(questions[0].prompt, "Pick");
        assert!(questions[0].multiple);
        Some(vec![vec!["a".into(), "b".into()]])
    });
    let mut opts = stdio::SessionOptions::default();
    opts.limits.turn = Duration::from_secs(3);
    let mut chat = launch("cursor")
        .open_acp_with_services(dir.path(), OpenMode::New, opts, None, services)
        .await
        .unwrap();
    chat.prompt("question", |_| panic!()).await.unwrap();
    chat.disconnect().await.unwrap();
    let mut chat = launch("opencode")
        .open(dir.path(), OpenMode::New)
        .await
        .unwrap();
    let mut events = chat.subscribe();
    chat.prompt("child", |s| assert_eq!(s, "child"))
        .await
        .unwrap();
    let children = chat.children();
    assert_eq!(children.len(), 1);
    assert_eq!(children[0].id, "worker");
    assert_eq!(children[0].status.as_deref(), Some("working"));
    assert_eq!(
        events.try_recv().unwrap(),
        SessionEvent::Child {
            id: "worker".into(),
            status: Some("working".into())
        }
    );
    assert_eq!(
        events.try_recv().unwrap(),
        SessionEvent::Notice(Notice::Retry)
    );
    chat.disconnect().await.unwrap();
}

#[tokio::test]
async fn native_tools_are_opt_in_and_claude_approves_only_the_original_input() {
    use acp_client::adapters::runtime::NativeTools;
    let dir = tempdir().unwrap();
    for name in ["*", "default", "read,bash", "--tools", "+codemode", ""] {
        assert!(NativeTools::new(&[name]).is_err());
    }
    let tools = NativeTools::new(&["Read"])
        .unwrap()
        .with_claude_reviewer(|r| async move {
            assert_eq!(r.tool, "Read");
            r.input["file_path"] == "/virtual"
        });
    let mut chat = launch("claude")
        .open_native(dir.path(), OpenMode::New, tools)
        .await
        .unwrap();
    let mut text = String::new();
    chat.prompt("read", |s| text.push_str(s)).await.unwrap();
    assert_eq!(text, "approved");
    chat.disconnect().await.unwrap();
    let tools = NativeTools::new(&["read", "grep"]).unwrap();
    launch("pi")
        .open_native(dir.path(), OpenMode::New, tools)
        .await
        .unwrap()
        .disconnect()
        .await
        .unwrap();
}

#[tokio::test]
async fn unsupported_native_blocks_are_rejected_before_sending() {
    let dir = tempdir().unwrap();
    let mut chat = launch("pi").open(dir.path(), OpenMode::New).await.unwrap();
    let blocks = vec![
        ContentBlock::Image(ImageContent::new("eA==", "image/png")),
        "extra".into(),
    ];
    assert_eq!(
        chat.prompt_blocks_until(blocks, pending(), |_| panic!())
            .await
            .err(),
        Some(Error::UnsupportedBlock("text after Pi image"))
    );
    let req = PromptRequest::new(chat.opened().id.clone(), vec!["skip".into()]);
    assert_eq!(
        chat.prompt_acp(req, async {}).await.unwrap().stop_reason,
        StopReason::Cancelled
    );
    chat.prompt("safe", |s| assert_eq!(s, "safe"))
        .await
        .unwrap();
    chat.disconnect().await.unwrap();
}

#[tokio::test]
async fn connection_pushes_replace_deduplicate_and_never_cross_connections() {
    use agent_client_protocol::v1::schema::AuthState;
    let dir = tempdir().unwrap();
    let mut chat = launch("copilot")
        .open(dir.path(), OpenMode::New)
        .await
        .unwrap();
    let mut other = launch("copilot")
        .open(dir.path(), OpenMode::New)
        .await
        .unwrap();
    let mut rx = chat.subscribe();
    chat.prompt("auth-push", |_| {}).await.unwrap();
    assert_eq!(rx.try_recv().unwrap(), SessionEvent::AccountChanged);
    assert_eq!(rx.try_recv().unwrap(), SessionEvent::RateLimitsChanged);
    assert!(matches!(
        rx.try_recv().unwrap(),
        SessionEvent::Output { .. }
    ));
    assert!(rx.try_recv().is_err());
    let c = chat.acp_mut().unwrap().conversation();
    assert_eq!(c.auth_snapshot().unwrap().state, AuthState::Authenticated);
    assert_eq!(c.quota_snapshot().unwrap().pools.len(), 1);
    chat.prompt("clear-quota", |_| {}).await.unwrap();
    assert_eq!(rx.try_recv().unwrap(), SessionEvent::RateLimitsChanged);
    assert!(
        chat.acp_mut()
            .unwrap()
            .conversation()
            .quota_snapshot()
            .unwrap()
            .pools
            .is_empty()
    );
    assert!(
        other
            .acp_mut()
            .unwrap()
            .conversation()
            .auth_snapshot()
            .is_none()
    );
    chat.disconnect().await.unwrap();
    other.disconnect().await.unwrap();
}

#[tokio::test]
async fn cursor_plans_require_a_host_decision_and_are_dialect_scoped() {
    let dir = tempdir().unwrap();
    for (name, review, commands) in [
        ("cursor", true, vec!["yes", "no", "bad"]),
        ("cursor", false, vec!["no"]),
        ("opencode", true, vec!["foreign"]),
    ] {
        let mut services = stdio::ClientServices::default();
        if review {
            services = services.cursor_plan(move |plan| async move {
                assert_eq!(name, "cursor");
                plan == "proceed"
            });
        }
        let mut opts = stdio::SessionOptions {
            permissions: stdio::Permissions::new(stdio::PermissionMode::Auto),
            ..Default::default()
        };
        opts.limits.turn = Duration::from_secs(2);
        let mut chat = launch(name)
            .open_acp_with_services(dir.path(), OpenMode::New, opts, None, services)
            .await
            .unwrap();
        for cmd in commands {
            chat.prompt(&format!("cursor-plan-{cmd}"), |_| panic!())
                .await
                .unwrap();
        }
        chat.disconnect().await.unwrap();
    }
}

#[tokio::test]
async fn notices_are_negotiated_separately_from_assistant_text() {
    let dir = tempdir().unwrap();
    for enabled in [true, false] {
        let shown = Arc::new(Mutex::new(Vec::new()));
        let capture = shown.clone();
        let mut services = stdio::ClientServices::default();
        if enabled {
            services = services
                .on_notice(move |notice| capture.lock().unwrap().push(notice.title.clone()));
        }
        let mut chat = launch("copilot")
            .open_acp_with_services(
                dir.path(),
                OpenMode::New,
                Default::default(),
                None,
                services,
            )
            .await
            .unwrap();
        let message = if enabled { "notice-on" } else { "notice-off" };
        let mut answer = String::new();
        chat.prompt(message, |text| answer.push_str(text))
            .await
            .unwrap();
        assert_eq!(message, answer);
        let expected = if enabled {
            vec!["warning text"]
        } else {
            vec![]
        };
        assert_eq!(*shown.lock().unwrap(), expected);
        chat.disconnect().await.unwrap();
    }
}

#[tokio::test]
async fn command_discovery_preserves_early_state_without_replaying_text() {
    use agent_client_protocol::v1::schema::SessionUpdate;
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("initial-commands"), "").unwrap();
    let mut chat = launch("opencode")
        .open(dir.path(), OpenMode::New)
        .await
        .unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    chat.on_update(move |note| tx.send(note.update).unwrap());
    let names = chat
        .wait_for_command_names(Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(names, Some(vec!["compact".to_owned()]));
    assert_eq!(
        chat.wait_for_command_names(Duration::ZERO).await.unwrap(),
        names
    );
    assert_eq!(chat.model(), Some("b"));
    assert_eq!(
        chat.acp_mut().unwrap().conversation().context_usage(),
        Some((7, 100))
    );
    assert!(chat.controls().compact);
    assert!(matches!(
        rx.try_recv(),
        Ok(SessionUpdate::ConfigOptionUpdate(_))
    ));
    assert!(matches!(rx.try_recv(), Ok(SessionUpdate::UsageUpdate(_))));
    assert!(matches!(
        rx.try_recv(),
        Ok(SessionUpdate::AvailableCommandsUpdate(_))
    ));
    assert!(rx.try_recv().is_err());
    let mut output = String::new();
    chat.prompt("fresh", |s| output.push_str(s)).await.unwrap();
    assert_eq!(output, "fresh");
    chat.disconnect().await.unwrap();
}

#[tokio::test]
async fn missing_command_announcement_is_optional_and_does_not_close_the_session() {
    let dir = tempdir().unwrap();
    let mut chat = launch("opencode")
        .open(dir.path(), OpenMode::New)
        .await
        .unwrap();
    assert_eq!(
        chat.wait_for_command_names(Duration::from_millis(10))
            .await
            .unwrap(),
        None
    );
    chat.prompt("still open", |_| {}).await.unwrap();
    chat.disconnect().await.unwrap();
}

#[tokio::test]
async fn pi_manual_compaction_reports_scoped_progress_and_summary() {
    use agent_client_protocol::v1::schema::{CompactionStatus, SessionUpdate};
    let dir = tempdir().unwrap();
    let mut chat = launch("pi").open(dir.path(), OpenMode::New).await.unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    chat.on_update(move |note| {
        let SessionUpdate::CompactionUpdate(update) = note.update else {
            panic!("unexpected update")
        };
        tx.send(update).unwrap();
    });
    assert_eq!(
        chat.compact_with_instructions("  ").await,
        Err(Error::Configuration)
    );
    assert!(rx.try_recv().is_err());
    chat.compact_with_instructions("preserve tests")
        .await
        .unwrap();
    let start = rx.try_recv().unwrap();
    let done = rx.try_recv().unwrap();
    assert_eq!(start.status, CompactionStatus::InProgress);
    assert_eq!(done.status, CompactionStatus::Completed);
    assert_eq!(start.compaction_id, done.compaction_id);
    assert_eq!(
        serde_json::to_value(&done).unwrap()["summary"][0]["text"],
        "kept tests"
    );
    assert_eq!(
        chat.compact_with_instructions("fail").await,
        Err(Error::TurnFailed)
    );
    let second = rx.try_recv().unwrap();
    let failed = rx.try_recv().unwrap();
    assert_ne!(done.compaction_id, second.compaction_id);
    assert_eq!(second.compaction_id, failed.compaction_id);
    assert_eq!(failed.status, CompactionStatus::Failed);
    assert!(serde_json::to_value(failed).unwrap().get("error").is_none());
    assert!(rx.try_recv().is_err());
    chat.disconnect().await.unwrap();
    let mut other = launch("claude")
        .open(dir.path(), OpenMode::New)
        .await
        .unwrap();
    assert_eq!(
        other.compact_with_instructions("preserve tests").await,
        Err(Error::MethodNotFound)
    );
    other.disconnect().await.unwrap();
}

#[tokio::test]
async fn claude_compact_instructions_require_advertised_command_and_success() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("allow-compact"), "").unwrap();
    let mut chat = launch("claude")
        .open(dir.path(), OpenMode::New)
        .await
        .unwrap();
    assert!(chat.controls().compact);
    chat.compact_with_instructions("preserve tests")
        .await
        .unwrap();
    assert_eq!(
        chat.compact_with_instructions(" ").await,
        Err(Error::Configuration)
    );
    assert_eq!(chat.compact().await.unwrap(), None);
    assert_eq!(
        chat.compact_with_instructions("refuse").await,
        Err(Error::TurnFailed)
    );
    chat.disconnect().await.unwrap();
}

#[tokio::test]
async fn claude_fork_opens_an_independent_child_and_checks_its_identity() {
    let dir = tempdir().unwrap();
    let cwd = dir.path();
    let parent = "12345678-1234-4321-8321-123456789012";
    std::fs::write(cwd.join("expect-fork"), parent).unwrap();
    assert_eq!(
        launch("pi")
            .fork_claude(cwd, parent, Default::default())
            .await
            .err(),
        Some(Error::MethodNotFound)
    );
    assert_eq!(
        launch("claude")
            .fork_claude(cwd, "bad", Default::default())
            .await
            .err(),
        Some(Error::Configuration)
    );
    let mut child = launch("claude")
        .fork_claude(cwd, parent, Default::default())
        .await
        .unwrap();
    assert_ne!(child.opened().id, parent);
    assert_eq!(child.opened().method, acp_client::Method::New);
    child.prompt("first", |_| {}).await.unwrap();
    child.disconnect().await.unwrap();
    std::fs::write(cwd.join("wrong-branch"), "").unwrap();
    assert_eq!(
        launch("claude")
            .fork_claude(cwd, parent, Default::default())
            .await
            .err(),
        Some(Error::SessionMismatch)
    );
}

#[tokio::test]
async fn claude_file_checkpoints_require_opt_in_and_never_cross_sessions() {
    use acp_client::adapters::runtime::NativeTools;
    let dir = tempdir().unwrap();
    let cwd = dir.path();
    let tools = || NativeTools::default().with_claude_file_checkpointing();
    let mut chat = launch("claude")
        .open_native(cwd, OpenMode::New, tools())
        .await
        .unwrap();
    assert!(chat.file_checkpoint().is_none());
    chat.prompt("checkpoint", |_| {}).await.unwrap();
    let key = chat.file_checkpoint().unwrap();
    let mut other = launch("claude")
        .open_native(cwd, OpenMode::New, tools())
        .await
        .unwrap();
    assert_eq!(
        other.preview_file_rewind(&key).await.err(),
        Some(Error::SessionMismatch)
    );
    other.disconnect().await.unwrap();
    let preview = chat.preview_file_rewind(&key).await.unwrap();
    assert!(preview.can_rewind);
    assert_eq!(preview.files_changed.unwrap(), ["demo.txt"]);
    assert_eq!(preview.insertions, Some(2));
    assert_eq!(preview.deletions, Some(1));
    assert!(!cwd.join("applied").exists());
    assert_eq!(
        chat.rewind(key.message_id()).await,
        Err(Error::MethodNotFound)
    );
    let result = chat.rewind_files(&key).await.unwrap();
    assert!(result.can_rewind);
    assert_eq!(result.skipped_links, Some(1));
    assert!(cwd.join("applied").exists());
    chat.prompt("unconfirmed", |_| {}).await.unwrap();
    assert!(chat.file_checkpoint().is_none());
    chat.disconnect().await.unwrap();
    assert_eq!(
        launch("pi")
            .open_native(cwd, OpenMode::New, tools())
            .await
            .err(),
        Some(Error::Configuration)
    );
    let mut off = launch("claude").open(cwd, OpenMode::New).await.unwrap();
    assert_eq!(
        off.rewind_files(&key).await.err(),
        Some(Error::MethodNotFound)
    );
    off.disconnect().await.unwrap();
}

#[tokio::test]
async fn claude_never_relabels_a_queued_prompt_as_current_turn_steering() {
    let dir = tempdir().unwrap();
    let mut chat = launch("claude")
        .open(dir.path(), OpenMode::New)
        .await
        .unwrap();
    assert!(!chat.controls().steer);
    let (handle, receiver) = acp_client::adapters::codex::steering();
    let (attempt, send) = tokio::join!(
        chat.prompt_steerable("hold", receiver, pending(), |_| {}),
        handle.steer("next")
    );
    assert_eq!(attempt.err(), Some(Error::MethodNotFound));
    assert_eq!(send, Err(Error::SessionClosed));
    chat.prompt("first", |_| {}).await.unwrap();
    chat.disconnect().await.unwrap();
}

#[tokio::test]
async fn account_queries_use_current_connection_and_preserve_acp_metadata() {
    use acp_client::adapters::runtime::{AuthStatusRequest, QuotaStatusRequest};
    use agent_client_protocol::v1::schema::{AuthState, Meta};
    let tmp = tempdir().unwrap();
    let tag: Meta = serde_json::from_str(r#"{"scope":"here"}"#).unwrap();
    let mut c = launch("opencode")
        .open(tmp.path(), OpenMode::New)
        .await
        .unwrap();
    let status = c
        .auth_status(AuthStatusRequest::new().meta(tag.clone()))
        .await
        .unwrap();
    assert_eq!(status.state, AuthState::Authenticated);
    assert_eq!(status.meta, Some(tag.clone()));
    let quota = c
        .quota_status(QuotaStatusRequest::new().meta(tag.clone()))
        .await
        .unwrap();
    assert_eq!(quota.meta, Some(tag));
    assert!(quota.pools.is_empty());
    c.prompt("after", |_| {}).await.unwrap();
    c.disconnect().await.unwrap();
    for name in ["pi", "claude"] {
        let mut c = launch(name).open(tmp.path(), OpenMode::New).await.unwrap();
        assert_eq!(
            c.auth_status(AuthStatusRequest::new()).await.err(),
            Some(Error::MethodNotFound)
        );
        assert_eq!(
            c.quota_status(QuotaStatusRequest::new()).await.err(),
            Some(Error::MethodNotFound)
        );
        c.disconnect().await.unwrap();
    }
}

#[tokio::test]
async fn codex_quota_mapping_keeps_windows_without_counting_the_compatibility_view_twice() {
    use acp_client::adapters::runtime::{AuthStatusRequest, QuotaStatusRequest};
    use agent_client_protocol::v1::schema::{AuthState, Meta, QuotaPoolState};
    for mode in ["quota-mapping", "compat-quota", "signed-out"] {
        let tmp = tempdir().unwrap();
        std::fs::write(tmp.path().join("mode"), mode).unwrap();
        let mut c = Launch::new(
            lookup("codex").unwrap(),
            Path::new(env!("CARGO_BIN_EXE_codex-test-server")),
        )
        .open(tmp.path(), OpenMode::New)
        .await
        .unwrap();
        let a = c.auth_status(AuthStatusRequest::new()).await.unwrap();
        assert_eq!(
            a.state,
            if mode == "signed-out" {
                AuthState::Unauthenticated
            } else {
                AuthState::Authenticated
            }
        );
        assert!(a.accounts.is_empty());
        assert_eq!(
            c.quota_status(QuotaStatusRequest::new().meta(Meta::new()))
                .await
                .err(),
            Some(Error::Configuration)
        );
        let pools = c
            .quota_status(QuotaStatusRequest::new())
            .await
            .unwrap()
            .pools;
        if mode == "quota-mapping" {
            assert_eq!(pools.len(), 2);
            assert_eq!(pools[0].pool_id.to_string(), "api");
            let primary = &pools[0].meters[0];
            assert_eq!(primary.used_percent, Some(123.0));
            assert_eq!(primary.window.as_deref(), Some("PT300M"));
            assert_eq!(primary.resets_at.as_deref(), Some("2023-11-14T22:13:20Z"));
            assert_eq!(pools[0].state, None);
            assert_eq!(pools[0].meters[1].used_percent, Some(0.0));
            assert_eq!(pools[1].state, Some(QuotaPoolState::Unavailable));
        } else if mode == "compat-quota" {
            assert_eq!(pools.len(), 1);
            assert_eq!(pools[0].meters[0].used_percent, Some(7.0));
        }
        c.disconnect().await.unwrap();
        let log = std::fs::read_to_string(tmp.path().join("log")).unwrap();
        assert_eq!(log.matches("account/rateLimits/read").count(), 1);
        assert_eq!(log.matches("initialize\n").count(), 1);
    }
}

#[tokio::test]
async fn opencode_compaction_markers_map_to_acp_only_for_that_dialect() {
    use agent_client_protocol::v1::schema::CompactionStatus;
    let dir = tempdir().unwrap();
    for name in ["opencode", "copilot"] {
        let mut chat = launch(name).open(dir.path(), OpenMode::New).await.unwrap();
        let id = chat.opened().id.clone();
        let mut events = chat.subscribe();
        let (tx, rx) = std::sync::mpsc::channel();
        chat.on_update(move |note| {
            assert_eq!(note.session_id.to_string(), id);
            if let SessionUpdate::CompactionUpdate(u) = note.update {
                let wire = serde_json::to_value(&u).unwrap();
                assert!(wire.get("error").is_none() && wire.get("summary").is_none());
                tx.send((u.compaction_id, u.status)).unwrap();
            }
        });
        let mut text = String::new();
        chat.prompt("compact-markers", |s| text.push_str(s))
            .await
            .unwrap();
        if name == "opencode" {
            assert_eq!(text, "compact-markers");
            let updates: Vec<_> = rx.try_iter().collect();
            assert_eq!(updates.len(), 4);
            assert_eq!(updates[0].0, updates[1].0);
            assert_ne!(updates[1].0, updates[2].0);
            assert_eq!(updates[2].0, updates[3].0);
            assert_eq!(
                updates.into_iter().map(|(_, s)| s).collect::<Vec<_>>(),
                [
                    CompactionStatus::InProgress,
                    CompactionStatus::Completed,
                    CompactionStatus::InProgress,
                    CompactionStatus::Failed
                ]
            );
            for notice in [
                Notice::Compacting,
                Notice::Compacted,
                Notice::Compacting,
                Notice::CompactionFailed,
            ] {
                assert_eq!(events.try_recv().unwrap(), SessionEvent::Notice(notice));
            }
        } else {
            assert_eq!(text, format!("{}compact-markers", "progress".repeat(4)));
            assert!(rx.try_recv().is_err());
        }
        chat.disconnect().await.unwrap();
    }
}

#[tokio::test]
async fn usage_intervals_do_not_mix_cost_context_and_token_totals() {
    for name in ["opencode", "claude", "pi"] {
        let tmp = tempdir().unwrap();
        let mut chat = launch(name).open(tmp.path(), OpenMode::New).await.unwrap();
        chat.prompt("hi", |_| {}).await.unwrap();
        let snap = chat.usage_snapshot();
        assert!(snap.session.is_none());
        if name == "opencode" {
            assert!(snap.turn.is_none());
            assert_eq!(snap.unscoped.unwrap().total_tokens, 100);
            assert_eq!(snap.context, Some((9, 128)));
            let cost = snap.session_cost.unwrap();
            assert_eq!((cost.amount, cost.currency.as_str()), (0.25, "USD"));
            chat.prompt("again", |_| {}).await.unwrap();
            assert!(chat.usage_snapshot().unscoped.is_none());
        } else {
            let u = snap.turn.unwrap();
            assert_eq!(
                (
                    u.input_tokens,
                    u.output_tokens,
                    u.total_tokens,
                    u.cached_read_tokens
                ),
                (7, 2, 9, Some(3))
            );
            assert!(snap.unscoped.is_none());
            if name == "claude" {
                assert_eq!(snap.unscoped_cost.unwrap().amount, 0.125);
            }
        }
        chat.disconnect().await.unwrap();
    }
}

#[tokio::test]
async fn tracked_turns_preserve_media_steering_and_delivery_boundaries() {
    use acp_client::adapters::runtime::{Delivery, Outcome};
    let tmp = tempdir().unwrap();
    let mut chat = launch("pi").open(tmp.path(), OpenMode::New).await.unwrap();
    let id = chat.opened().id.clone();
    let request = || {
        PromptRequest::new(
            id.clone(),
            vec![
                "hold".into(),
                ContentBlock::Image(ImageContent::new("eA==", "image/png")),
            ],
        )
    };
    let (tx, rx) = std::sync::mpsc::channel();
    chat.on_native_event(move |event| {
        if let acp_client::adapters::runtime::NativePayload::Finished { execution, result } =
            event.payload
        {
            tx.send((execution.outcome, result.err().cloned())).unwrap();
        }
    });
    let (_, dropped) = chat.start_turn(request()).unwrap();
    drop(dropped);
    let (old, run) = chat.start_turn(request()).unwrap();
    assert_eq!(old.snapshot().delivery, Delivery::NotSent);
    assert!(old.cancel());
    assert_eq!(run.await.err(), Some(Error::Cancelled));
    assert_eq!(old.snapshot().outcome, Outcome::NotSent);
    let (live, run) = chat.start_turn(request()).unwrap();
    let (result, append) = tokio::join!(run, live.steer("append"));
    append.unwrap();
    let report = result.unwrap();
    assert_eq!(report.execution.outcome, Outcome::Completed);
    assert!(report.execution.accepted && report.execution.running);
    assert_eq!(report.execution.delivery, Delivery::Written);
    assert!(!live.cancel());
    assert_eq!(live.steer("late").await, Err(Error::SessionClosed));
    let (lost, run) = chat
        .start_turn(PromptRequest::new(id, vec!["wrong".into()]))
        .unwrap();
    assert_eq!(run.await.err(), Some(Error::InvalidResponse));
    assert_eq!(lost.snapshot().outcome, Outcome::Unknown);
    assert_eq!(
        rx.try_iter().collect::<Vec<_>>(),
        [
            (Outcome::NotSent, Some(Error::Cancelled)),
            (Outcome::Completed, None),
            (Outcome::Unknown, Some(Error::InvalidResponse)),
        ]
    );
    chat.disconnect().await.unwrap();
}

#[tokio::test]
async fn adopt_open_connections_and_bind_early_steering_to_one_turn() {
    use acp_client::adapters::{codex, runtime::Session};
    let tmp = tempdir().unwrap();
    std::fs::write(tmp.path().join("mode"), "group").unwrap();
    let (early, receiver) = codex::steering();
    let mut config = codex::Config::default();
    config.program = env!("CARGO_BIN_EXE_codex-test-server").into();
    let connection = codex::Conversation::open(config, tmp.path(), OpenMode::New)
        .await
        .unwrap();
    let mut c = Session::from(connection);
    let request = PromptRequest::new(c.opened().id.clone(), vec!["hold".into()]);
    let (handle, run) = c.start_turn_with_steering(request, receiver).unwrap();
    let (result, steered) = tokio::join!(run, early.steer("continue"));
    steered.unwrap();
    result.unwrap();
    assert_eq!(handle.steer("late").await, Err(Error::SessionClosed));
    assert_eq!(early.steer("late").await, Err(Error::SessionClosed));
    c.disconnect().await.unwrap();

    let l = launch("opencode");
    let options = l.limits.into();
    let mut c = Session::from(
        l.connect_acp(tmp.path(), OpenMode::New, options, None, Default::default())
            .await
            .unwrap(),
    );
    let request = PromptRequest::new(c.opened().id.clone(), vec!["hi".into()]);
    acp_client::prompt::validate(&request.prompt).unwrap();
    assert!(matches!(
        c.start_turn_with_steering(request.clone(), codex::steering().1),
        Err(Error::MethodNotFound)
    ));
    c.start_turn(request).unwrap().1.await.unwrap();
    c.disconnect().await.unwrap();
}

#[tokio::test]
async fn tracked_codex_and_acp_keep_native_ids_and_reject_unavailable_steer() {
    use acp_client::adapters::runtime::{Delivery, Outcome};
    use agent_client_protocol::v1::schema::AudioContent;
    let tmp = tempdir().unwrap();
    std::fs::write(tmp.path().join("mode"), "steer-media").unwrap();
    let mut l = launch("codex");
    l.program = Path::new(env!("CARGO_BIN_EXE_codex-test-server"));
    let mut c = l.open(tmp.path(), OpenMode::New).await.unwrap();
    let blocks = |text: &str| {
        vec![
            text.to_owned().into(),
            ContentBlock::Image(ImageContent::new("eA==", "image/png")),
            ContentBlock::Audio(AudioContent::new("UklGRg==", "audio/wav")),
        ]
    };
    let (handle, run) = c
        .start_turn(PromptRequest::new("saved", blocks("hold")))
        .unwrap();
    let (result, steer) = tokio::join!(run, handle.steer_blocks(blocks("clarify")));
    steer.unwrap();
    let info = result.unwrap().execution;
    assert_eq!(info.turn_id.as_deref(), Some("t1"));
    assert_eq!(info.message_id.as_deref(), Some("i"));
    assert_eq!(info.delivery, Delivery::Written);
    assert_eq!(info.outcome, Outcome::Completed);
    c.disconnect().await.unwrap();

    let mut c = launch("opencode")
        .open(tmp.path(), OpenMode::New)
        .await
        .unwrap();
    let (handle, run) = c
        .start_turn(PromptRequest::new(c.opened().id.clone(), vec!["hi".into()]))
        .unwrap();
    assert_eq!(handle.steer("no").await, Err(Error::MethodNotFound));
    let info = run.await.unwrap().execution;
    assert_eq!(info.message_id.as_deref(), Some("answer"));
    assert_eq!(info.delivery, Delivery::Submitted);
    assert!(!info.accepted);
    c.disconnect().await.unwrap();
}

#[tokio::test]
async fn handshake_only_projection_never_claims_a_live_model() {
    use acp_client::adapters::{
        runtime::{Feature, Support},
        stdio,
    };
    for runtime in BUILTINS {
        let exe = Path::new(env!("CARGO_BIN_EXE_runtime-test-agent"));
        if runtime.protocol == Protocol::Acp {
            let response = stdio::probe(runtime.acp_config(exe).unwrap(), Default::default())
                .await
                .unwrap();
            let caps = runtime
                .negotiated_capabilities(&response.agent_capabilities)
                .unwrap();
            let load = caps.get(Feature::Load);
            assert_eq!(load.declared, Support::Yes);
            assert_eq!(load.available, Support::Unknown);
            assert_eq!(caps.get(Feature::Image).available, Support::No);
            assert!(caps.model.is_none());
        } else {
            assert!(matches!(
                runtime.negotiated_capabilities(&Default::default()),
                Err(Error::MethodNotFound)
            ));
        }
    }
}

#[tokio::test]
async fn explicit_empty_model_list_is_distinct_from_absent_command_catalog() {
    use acp_client::adapters::runtime::{Feature, Support};
    let tmp = tempdir().unwrap();
    std::fs::write(tmp.path().join("missing-commands"), "").unwrap();
    let mut c = launch("claude")
        .open(tmp.path(), OpenMode::New)
        .await
        .unwrap();
    assert!(c.model_ids().await.unwrap().is_empty());
    assert_eq!(c.command_names().await.unwrap(), None);
    let caps = c.capabilities();
    assert_eq!(caps.model_choices, Some(vec![]));
    assert_eq!(caps.get(Feature::SelectModel).available, Support::No);
    assert_eq!(caps.get(Feature::Commands).available, Support::Unknown);
    assert_eq!(c.set_mode("plan").await, Err(Error::MethodNotFound));
    c.disconnect().await.unwrap();
}

#[tokio::test]
async fn unrecognized_catalog_entries_do_not_imply_an_empty_catalog() {
    use acp_client::adapters::runtime::{Feature, Support};
    let tmp = tempdir().unwrap();
    std::fs::write(tmp.path().join("unknown-catalog"), "").unwrap();
    let mut c = launch("claude")
        .open(tmp.path(), OpenMode::New)
        .await
        .unwrap();
    assert_eq!(c.command_names().await.unwrap(), None);
    let caps = c.capabilities();
    assert_eq!(caps.model_choices, None);
    assert_eq!(caps.get(Feature::SelectModel).available, Support::Unknown);
    assert_eq!(caps.get(Feature::Commands).available, Support::Unknown);
    c.disconnect().await.unwrap();
}

#[tokio::test]
async fn modes_use_the_advertised_acp_method_and_refresh_the_snapshot() {
    use acp_client::adapters::{runtime::Session, stdio};
    for mode in ["legacy", "dual"] {
        let tmp = tempdir().unwrap();
        let config = stdio::AcpAgentConfig::new(env!("CARGO_BIN_EXE_acp-test-agent"))
            .arg(tmp.path().to_str().unwrap())
            .arg(mode);
        let mut session = Session::from(
            stdio::Connection::open(config, tmp.path(), OpenMode::New, stdio::Limits::default())
                .await
                .unwrap(),
        );
        assert_eq!(session.capabilities().mode.as_deref(), Some("read"));
        session.set_mode("plan").await.unwrap();
        assert_eq!(session.capabilities().mode.as_deref(), Some("plan"));
        session.disconnect().await.unwrap();
        let log = std::fs::read_to_string(tmp.path().join("events")).unwrap();
        assert_eq!(
            log.matches("session/set_mode").count(),
            usize::from(mode == "legacy")
        );
        assert_eq!(
            log.matches("session/set_config_option").count(),
            usize::from(mode == "dual")
        );
    }
}

#[tokio::test]
async fn capability_evidence_keeps_unknown_separate_from_unsupported() {
    use acp_client::adapters::runtime::{Feature::*, Support::*};
    let initial = lookup("opencode").unwrap().capabilities();
    assert!(initial.get(Image).implemented);
    assert_eq!(initial.get(Image).declared, Unknown);
    assert_eq!(initial.get(Image).available, Unknown);
    assert!(!initial.get(Steer).implemented);
    let tmp = tempdir().unwrap();
    std::fs::write(tmp.path().join("initial-commands"), "").unwrap();
    let mut chat = launch("opencode")
        .open(tmp.path(), OpenMode::New)
        .await
        .unwrap();
    let first = chat.capabilities();
    assert_eq!(first.get(Image).declared, No);
    assert_eq!(first.get(Fork).declared, Yes);
    assert_eq!(first.get(Resume).declared, No);
    assert_eq!(first.get(Load).available, Yes);
    assert_eq!(first.get(Compact).available, Unknown);
    chat.wait_for_command_names(Duration::from_secs(2))
        .await
        .unwrap();
    let after = chat.capabilities();
    assert_eq!(after.get(Compact).available, Yes);
    assert_eq!(after.model.as_deref(), Some("b"));
    assert_eq!(after.get(NativeQueue).available, No);
    chat.disconnect().await.unwrap();

    std::fs::write(tmp.path().join("mode"), "controls").unwrap();
    let mut l = launch("codex");
    l.program = Path::new(env!("CARGO_BIN_EXE_codex-test-server"));
    let mut chat = l.open(tmp.path(), OpenMode::New).await.unwrap();
    assert_eq!(chat.capabilities().get(Audio).available, Unknown);
    chat.model_ids().await.unwrap();
    assert_eq!(chat.capabilities().get(Audio).available, No);
    assert_eq!(chat.capabilities().get(SelectModel).available, No);
    assert_eq!(chat.select_model("big").await, Err(Error::Configuration));
    chat.codex_mut()
        .unwrap()
        .select_model("big", "high")
        .await
        .unwrap();
    let caps = chat.capabilities();
    assert_eq!(caps.get(Audio).available, Yes);
    assert_eq!(caps.thinking.as_deref(), Some("high"));
    assert_eq!(caps.get(QueueList).available, No);
    chat.disconnect().await.unwrap();
}

#[tokio::test]
async fn saved_turn_uses_paginated_metadata_only_and_never_guesses() {
    let tmp = tempdir().unwrap();
    std::fs::write(tmp.path().join("mode"), "boundary").unwrap();
    let mut l = launch("codex");
    l.program = Path::new(env!("CARGO_BIN_EXE_codex-test-server"));
    let mut chat = l
        .open(tmp.path(), OpenMode::RestoreOnly("saved"))
        .await
        .unwrap();
    assert_eq!(chat.saved_turn(" ").await, Err(Error::Configuration));
    let record = chat.saved_turn("t1").await.unwrap().unwrap();
    assert_eq!(record.status, "completed");
    assert_eq!(record.id, "t1");
    assert_eq!(chat.saved_turn("missing").await.unwrap(), None);
    std::fs::write(tmp.path().join("foreign"), "").unwrap();
    assert_eq!(chat.saved_turn("t1").await, Err(Error::SessionMismatch));
    std::fs::write(tmp.path().join("ambiguous"), "").unwrap();
    assert_eq!(chat.saved_turn("t1").await, Err(Error::InvalidResponse));
    chat.disconnect().await.unwrap();
    let log = std::fs::read_to_string(tmp.path().join("log")).unwrap();
    assert_eq!(log.matches("thread/turns/list").count(), 6);
    assert!(!log.contains("turn/start"));
    assert!(!log.contains("thread/read"));
    let mut chat = launch("pi").open(tmp.path(), OpenMode::New).await.unwrap();
    assert_eq!(chat.saved_turn("t1").await, Err(Error::MethodNotFound));
    chat.disconnect().await.unwrap();
}

#[tokio::test]
async fn native_catalog_refresh_is_atomic_and_reports_only_changes() {
    use acp_client::adapters::runtime::{Feature, Support};
    let tmp = tempdir().unwrap();
    std::fs::write(tmp.path().join("mode"), "controls").unwrap();
    let mut l = launch("codex");
    l.program = Path::new(env!("CARGO_BIN_EXE_codex-test-server"));
    let mut chat = l.open(tmp.path(), OpenMode::New).await.unwrap();
    let mut events = chat.subscribe();
    assert_eq!(chat.model_ids().await.unwrap(), ["fixture-model", "big"]);
    assert_eq!(events.try_recv().unwrap(), SessionEvent::ModelsChanged);
    assert_eq!(
        chat.capabilities().get(Feature::Image).available,
        Support::No
    );
    chat.refresh_model_ids().await.unwrap();
    assert!(events.try_recv().is_err());
    std::fs::write(tmp.path().join("new-model"), "").unwrap();
    assert_eq!(chat.model_ids().await.unwrap().len(), 2);
    assert_eq!(chat.refresh_model_ids().await.unwrap(), ["fixture-model"]);
    assert_eq!(events.try_recv().unwrap(), SessionEvent::ModelsChanged);
    assert_eq!(
        chat.capabilities().get(Feature::Image).available,
        Support::Yes
    );
    std::fs::write(tmp.path().join("catalog-error"), "").unwrap();
    assert_eq!(chat.refresh_model_ids().await, Err(Error::InvalidResponse));
    assert_eq!(events.try_recv().unwrap(), SessionEvent::ModelsChanged);
    let snapshot = chat.capabilities();
    assert_eq!(snapshot.model_choices, None);
    assert_eq!(snapshot.get(Feature::Image).available, Support::Unknown);
    assert_eq!(snapshot.model.as_deref(), Some("fixture-model"));
    chat.disconnect().await.unwrap();
}

#[tokio::test]
async fn missing_catalog_method_is_not_an_empty_model_list() {
    use acp_client::adapters::runtime::{Feature, Support};
    let tmp = tempdir().unwrap();
    std::fs::write(tmp.path().join("mode"), "no-catalog").unwrap();
    let mut l = launch("codex");
    l.program = Path::new(env!("CARGO_BIN_EXE_codex-test-server"));
    let mut chat = l.open(tmp.path(), OpenMode::New).await.unwrap();
    chat.codex_mut().unwrap().input_modalities().await.unwrap();
    assert_eq!(chat.model_ids().await, Err(Error::MethodNotFound));
    let snapshot = chat.capabilities();
    assert_eq!(snapshot.model_choices, None);
    assert_eq!(snapshot.get(Feature::Models).available, Support::No);
    assert_eq!(snapshot.get(Feature::Image).available, Support::Unknown);
    chat.disconnect().await.unwrap();
    let log = std::fs::read_to_string(tmp.path().join("log")).unwrap();
    assert_eq!(log.matches("model/list").count(), 1);
}

#[tokio::test]
async fn claude_withdrawal_invalidates_the_pending_host_answer() {
    use acp_client::adapters::runtime::NativeTools;
    let tmp = tempdir().unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel::<bool>();
    let pending = Mutex::new(Some(rx));
    let tools = NativeTools::new(&["Read"])
        .unwrap()
        .with_claude_reviewer(move |q| {
            let answer = if q.request_id == "expired" {
                pending.lock().unwrap().take()
            } else {
                None
            };
            async move {
                if let Some(rx) = answer {
                    rx.await.unwrap()
                } else {
                    true
                }
            }
        });
    let mut l = launch("claude");
    l.limits.turn = Duration::from_secs(2);
    let mut chat = l
        .open_native(tmp.path(), OpenMode::New, tools)
        .await
        .unwrap();
    chat.prompt("rescinded", |s| assert_eq!(s, "withdrawn"))
        .await
        .unwrap();
    assert!(tx.send(true).is_err());
    chat.prompt("read", |s| assert_eq!(s, "approved"))
        .await
        .unwrap();
    chat.disconnect().await.unwrap();
}

#[tokio::test]
async fn codex_native_observer_gets_scoped_patches_and_public_summary() {
    use acp_client::adapters::{
        codex::Detail,
        runtime::{Feature, NativePayload, Support, ToolPayload},
    };
    let tmp = tempdir().unwrap();
    std::fs::write(tmp.path().join("mode"), "normal").unwrap();
    let mut l = launch("codex");
    l.program = Path::new(env!("CARGO_BIN_EXE_codex-test-server"));
    let mut chat = l.open(tmp.path(), OpenMode::New).await.unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    chat.on_native_event(move |e| {
        assert_eq!(e.session_id, "saved");
        assert_eq!(e.turn_id, Some("t1"));
        let value = match e.payload {
            NativePayload::CodexDetail(d) => match &d.detail {
                Detail::FileChanges { changes, .. } => {
                    changes.first().map_or("cleared", |c| c.diff)
                }
                Detail::Diff { diff } => diff,
                Detail::Summary { delta, .. } => delta,
                _ => panic!("unexpected detail"),
            },
            NativePayload::Tool(tool) => {
                let ToolPayload::Codex {
                    item: Some(item), ..
                } = tool.source
                else {
                    return;
                };
                assert_eq!(item["id"], tool.id);
                assert_eq!(item["changes"][0]["diff"], "private add");
                "tool"
            }
            NativePayload::Update(SessionUpdate::AgentMessageChunk(chunk)) => {
                let ContentBlock::Text(t) = &chunk.content else {
                    panic!()
                };
                &t.text
            }
            NativePayload::Finished { .. } => "finished",
            _ => return,
        };
        tx.send(value.to_owned()).unwrap();
    });
    assert_eq!(
        chat.capabilities().get(Feature::ToolDiffs).available,
        Support::Yes
    );
    let (_, run) = chat
        .start_turn(PromptRequest::new("saved", vec!["details".into()]))
        .unwrap();
    run.await.unwrap();
    assert_eq!(
        rx.try_iter().collect::<Vec<_>>(),
        [
            "private edit",
            "cleared",
            "private add",
            "tool",
            "patch",
            "summary",
            "details",
            "finished"
        ]
    );
    chat.disconnect().await.unwrap();
}

#[tokio::test]
async fn codex_completion_racing_interrupt_is_never_confirmed_cancelled() {
    use acp_client::adapters::runtime::Outcome;
    let tmp = tempdir().unwrap();
    std::fs::write(tmp.path().join("mode"), "race").unwrap();
    let mut l = launch("codex");
    l.program = Path::new(env!("CARGO_BIN_EXE_codex-test-server"));
    let mut chat = l.open(tmp.path(), OpenMode::New).await.unwrap();
    let (mut handle, run) = chat
        .start_turn(PromptRequest::new("saved", vec!["hold".into()]))
        .unwrap();
    let (result, ()) = tokio::join!(run, async {
        while !handle.snapshot().running {
            handle.changed().await.unwrap();
        }
        assert!(handle.cancel());
    });
    assert_eq!(result.err(), Some(Error::CancelUnconfirmed));
    assert_eq!(handle.snapshot().outcome, Outcome::Completed);
    assert_eq!(handle.snapshot().turn_id.as_deref(), Some("t1"));
    let log = std::fs::read_to_string(tmp.path().join("log")).unwrap();
    assert_eq!(log.matches("turn/start").count(), 1);
    chat.disconnect().await.unwrap();
}

#[tokio::test]
async fn project_stdio_probe_uses_child_env_and_completes_handshake() {
    use acp_client::adapters::mcp::{self, EnvVariable, McpServerStdio};
    let folder = tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let server = McpServerStdio::new("test", env!("CARGO_BIN_EXE_acp-test-agent"))
        .args(vec![
            root.to_string_lossy().into_owned(),
            "mcp-handshake".into(),
        ])
        .env(vec![EnvVariable::new("PROJECT_PROBE", "server")]);
    let env = [
        ("PROJECT_PROBE".into(), "wrong".into()),
        ("PROJECT_ONLY".into(), "project".into()),
    ]
    .into();
    mcp::probe_stdio(&server, &root, &env).await.unwrap();
    assert!(root.join("probe-ok").is_file());
}
#[tokio::test]
async fn codex_environment_is_scoped_to_the_child() {
    use acp_client::adapters::codex;
    let dir = tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::write(root.join("mode"), "desk-read").unwrap();
    let mut config = codex::Config::default();
    config.program = env!("CARGO_BIN_EXE_codex-test-server").into();
    config
        .environment
        .insert("FORGE_TEST_CHILD_MARKER".into(), "scoped".into());
    let before = std::env::var_os("FORGE_TEST_CHILD_MARKER");
    codex::list_models(&config, &root).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("child-marker")).unwrap(),
        "scoped"
    );
    assert_eq!(std::env::var_os("FORGE_TEST_CHILD_MARKER"), before);
}
