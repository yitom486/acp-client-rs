//! Opt-in tests launched only in the isolated workspace of scripts/check-cli.py.
#![cfg(feature = "runtimes")]

use acp_client::{
    Error, OpenMode,
    adapters::runtime::{
        Launch, NewSessionRequest, Outcome, PromptRequest, Session, SessionState, SessionUpdate,
        StopReason, lookup,
    },
    prompt::{ContentBlock, ImageContent},
};
use std::{
    env,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn launch(program: &Path) -> Launch<'_> {
    let id = env::var("ACP_TEST_RUNTIME").unwrap();
    let mut launch = Launch::new(lookup(&id).unwrap(), program);
    launch.limits.turn = Duration::from_secs(35);
    launch.limits.cancel_grace = Duration::from_secs(5);
    launch
}

async fn prompt(session: &mut Session, key: &str) -> Result<Option<String>> {
    let text = Arc::new(Mutex::new(String::new()));
    let out = text.clone();
    session.on_update(move |note| {
        if let SessionUpdate::AgentMessageChunk(chunk) = note.update
            && let ContentBlock::Text(t) = chunk.content
        {
            out.lock().unwrap().push_str(&t.text);
        }
    });
    let req = PromptRequest::new(
        session.opened().id.clone(),
        vec![format!("acpcheck-{key}").into()],
    );
    let (handle, run) = session.start_turn(req)?;
    let report = run.await?;
    assert_eq!(report.response.stop_reason, StopReason::EndTurn);
    assert_eq!(handle.snapshot().outcome, Outcome::Completed);
    assert!(!handle.cancel());
    assert_eq!(text.lock().unwrap().trim(), format!("ok-{key}"));
    let u = report.usage;
    match env::var("ACP_TEST_RUNTIME")?.as_str() {
        "codex-native" => {
            assert_eq!(
                u.turn.as_ref().map(|v| v.total_tokens),
                (key != "three").then_some(7)
            );
            assert_eq!(
                u.session.as_ref().unwrap().total_tokens,
                match key {
                    "one" => 7,
                    "two" => 14,
                    _ => 21,
                }
            );
        }
        "claude-native" | "pi-native" => assert_eq!(u.turn.as_ref().unwrap().total_tokens, 7),
        _ => {
            assert!(u.turn.is_none() && u.session.is_none());
            assert!(u.unscoped.is_some());
        }
    }
    println!(
        "{key} turn={:?} session={:?} unscoped={:?} last_call={}",
        u.turn.map(|u| u.total_tokens),
        u.session.map(|u| u.total_tokens),
        u.unscoped.map(|u| u.total_tokens),
        u.last_call.is_some()
    );
    Ok(report.execution.turn_id)
}

#[tokio::test]
#[ignore = "run with scripts/check-cli.py"]
async fn files() -> Result<()> {
    use acp_client::adapters::runtime::NativeTools;
    assert_eq!(env::var("ACP_TEST_RUNTIME")?, "claude-native");
    let program = env::var("ACP_TEST_PROGRAM")?;
    let cwd = env::current_dir()?;
    let target = cwd.join("probe.txt");
    assert!(!target.exists());
    let existing = cwd.join("existing.txt");
    std::fs::File::create_new(&existing)?;
    std::fs::write(&existing, "before\n")?;
    let editable = existing.clone();
    let file = target.clone();
    let reviews = Arc::new(Mutex::new(Vec::new()));
    let log = reviews.clone();
    let tools = NativeTools::new(&["Read", "Write", "Edit"])?
        .with_claude_file_checkpointing()
        .with_claude_reviewer(move |r| {
            let allow = match r.tool.as_str() {
                "Write" => {
                    assert_eq!(r.input["file_path"], file.to_str().unwrap());
                    r.input["content"] == "approved"
                }
                "Read" | "Edit" => {
                    assert_eq!(r.input["file_path"], editable.to_str().unwrap());
                    r.tool == "Read"
                        || (r.input["old_string"] == "before" && r.input["new_string"] == "after")
                }
                _ => false,
            };
            log.lock().unwrap().push((r.session_id, allow));
            async move { allow }
        });
    let mut chat = launch(Path::new(&program))
        .open_native(&cwd, OpenMode::New, tools)
        .await?;
    let id = chat.opened().id.clone();
    for key in ["denied", "approved"] {
        let (_, run) = chat.start_turn(PromptRequest::new(
            id.clone(),
            vec![format!("acpcheck-{key}").into()],
        ))?;
        assert_eq!(run.await?.response.stop_reason, StopReason::EndTurn);
        if key == "denied" {
            assert!(!target.exists());
        }
    }
    assert_eq!(
        *reviews.lock().unwrap(),
        [(id.clone(), false), (id.clone(), true)]
    );
    assert_eq!(std::fs::read_to_string(&target)?, "approved");
    let checkpoint = chat.file_checkpoint().ok_or("unconfirmed checkpoint")?;
    let preview = chat.preview_file_rewind(&checkpoint).await?;
    assert!(preview.can_rewind);
    assert_eq!(std::fs::read_to_string(&target)?, "approved");
    let result = chat.rewind_files(&checkpoint).await?;
    assert!(result.can_rewind && result.skipped_links.unwrap_or(0) == 0);
    assert!(!target.exists());
    for key in ["read", "edit"] {
        let (_, run) = chat.start_turn(PromptRequest::new(
            id.clone(),
            vec![format!("acpcheck-{key}").into()],
        ))?;
        assert_eq!(run.await?.response.stop_reason, StopReason::EndTurn);
    }
    assert_eq!(std::fs::read_to_string(&existing)?, "after\n");
    let checkpoint = chat
        .file_checkpoint()
        .ok_or("unconfirmed edit checkpoint")?;
    let preview = chat.preview_file_rewind(&checkpoint).await?;
    assert!(preview.can_rewind);
    assert_eq!(std::fs::read_to_string(&existing)?, "after\n");
    let restored = chat.rewind_files(&checkpoint).await?;
    assert!(restored.can_rewind && restored.skipped_links.unwrap_or(0) == 0);
    assert_eq!(std::fs::read_to_string(&existing)?, "before\n");
    chat.disconnect().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "run with scripts/check-cli.py"]
async fn disconnect() -> Result<()> {
    let program = env::var("ACP_TEST_PROGRAM")?;
    let cwd = env::current_dir()?;
    let mut chat = launch(Path::new(&program))
        .open(&cwd, OpenMode::New)
        .await?;
    let id = chat.opened().id.clone();
    prompt(&mut chat, "one").await?;
    let (handle, run) = chat.start_turn(PromptRequest::new(
        id.clone(),
        vec!["acpcheck-disconnect".into()],
    ))?;
    let error = run.await.unwrap_err();
    println!(
        "lost connection: {error:?}, outcome {:?}",
        handle.snapshot().outcome
    );
    assert_eq!(handle.snapshot().outcome, Outcome::Unknown);
    assert!(!handle.cancel());
    let _ = chat.disconnect().await;
    let restored = launch(Path::new(&program))
        .open(&cwd, OpenMode::RestoreOnly(&id))
        .await?;
    assert_eq!(restored.opened().id, id);
    println!("strict restore via {:?}", restored.opened().method);
    restored.disconnect().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "run with scripts/check-cli.py"]
async fn restore() -> Result<()> {
    let program = env::var("ACP_TEST_PROGRAM")?;
    let cwd = env::current_dir()?;
    let mut chat = launch(Path::new(&program))
        .open(&cwd, OpenMode::New)
        .await?;
    let id = chat.opened().id.clone();
    prompt(&mut chat, "one").await?;
    let turn = prompt(&mut chat, "two").await?;
    chat.disconnect().await?;
    let mut chat = launch(Path::new(&program))
        .open(&cwd, OpenMode::RestoreOnly(&id))
        .await?;
    assert_eq!(chat.opened().id, id);
    println!("restore via {:?}", chat.opened().method);
    if env::var("ACP_TEST_RUNTIME")? == "codex-native" {
        let turn = turn.ok_or("missing turn ID")?;
        let row = chat
            .saved_turn(&turn)
            .await?
            .ok_or("turn missing after restore")?;
        assert_eq!(row.id, turn);
        assert_eq!(row.status, "completed");
    }
    prompt(&mut chat, "three").await?;
    chat.disconnect().await?;
    Ok(())
}

async fn received(name: &str) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(12), async {
        while !Path::new(name).exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await?;
    Ok(())
}

// Direct wire experiment only. An independent result per queued UUID is
// deliberately not part of the client contract.
#[tokio::test]
#[ignore = "run with scripts/check-cli.py"]
async fn claude_queue() -> Result<()> {
    use serde_json::{Value, json};
    use std::process::Stdio;
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        process::Command,
    };
    use uuid::Uuid;

    assert_eq!(env::var("ACP_TEST_RUNTIME")?, "claude-native");
    let sid = Uuid::new_v4().to_string();
    let mut child = Command::new(env::var("ACP_TEST_PROGRAM")?)
        .args([
            "--print",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
            "--permission-prompt-tool",
            "stdio",
            "--tools",
            "",
            "--strict-mcp-config",
            "--session-id",
            &sid,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut send = async |msg: Value| stdin.write_all(format!("{msg}\n").as_bytes()).await;
    let names = ["first", "second", "third", "fourth"];
    let ids = names.map(|_| Uuid::new_v4().to_string());
    let user = |i: usize| {
        json!({"type":"user", "uuid":ids[i], "session_id":sid,
        "parent_tool_use_id":null, "message":{"role":"user","content":format!("acpcheck-{}", names[i])}})
    };
    send(json!({"type":"control_request","request_id":"init","request":{"subtype":"initialize"}}))
        .await?;
    let mut states = names.map(|_| Vec::<String>::new());
    let mut results = Vec::new();
    let mut withdrawn = false;
    while states[3].last().map(String::as_str) != Some("completed") {
        let line = tokio::time::timeout(Duration::from_secs(15), lines.next_line())
            .await??
            .ok_or("Claude exited before queue drained")?;
        let msg: Value = serde_json::from_str(&line)?;
        let response = &msg["response"];
        match msg["type"].as_str() {
            Some("control_response") if response["request_id"] == "init" => {
                assert_eq!(response["subtype"], "success");
                send(user(0)).await?;
                received("first").await?;
                for i in 1..4 {
                    send(user(i)).await?;
                }
            }
            Some("command_lifecycle") => {
                assert_eq!(msg["session_id"], sid);
                let i = ids
                    .iter()
                    .position(|id| msg["command_uuid"] == *id)
                    .ok_or("unknown UUID")?;
                states[i].push(msg["state"].as_str().ok_or("missing state")?.into());
                if i == 3 && msg["state"] == "queued" {
                    send(json!({"type":"control_request","request_id":"withdraw",
                        "request":{"subtype":"cancel_async_message","message_uuid":ids[2]}}))
                    .await?;
                }
            }
            Some("control_response") if response["request_id"] == "withdraw" => {
                assert_eq!(response["subtype"], "success");
                assert_eq!(response["response"]["cancelled"], true);
                withdrawn = true;
                std::fs::write("release", [])?;
            }
            Some("result") => {
                assert_eq!(msg["subtype"], "success");
                results.push(
                    msg["user_message_uuid"]
                        .as_str()
                        .ok_or("missing UUID")?
                        .to_owned(),
                );
            }
            _ => {}
        }
    }
    drop(stdin);
    tokio::time::timeout(Duration::from_secs(8), child.wait()).await??;
    assert!(withdrawn);
    assert_eq!(states[2], ["queued", "cancelled"]);
    for i in [0, 1, 3] {
        assert_eq!(states[i], ["queued", "started", "completed"]);
    }
    assert_eq!(results, [&ids[0], &ids[3]].map(String::as_str));
    Ok(())
}

#[tokio::test]
#[ignore = "run with scripts/check-cli.py"]
async fn abandon() -> Result<()> {
    let program = env::var("ACP_TEST_PROGRAM")?;
    let cwd = env::current_dir()?;
    let mut chat = launch(Path::new(&program))
        .open(&cwd, OpenMode::New)
        .await?;
    let id = chat.opened().id.clone();
    let (unsent, dormant) = chat.start_turn(PromptRequest::new(
        id.clone(),
        vec!["acpcheck-unsent".into()],
    ))?;
    drop(dormant);
    assert_eq!(unsent.snapshot().outcome, Outcome::NotSent);
    let (lost, mut run) = chat.start_turn(PromptRequest::new(id, vec!["acpcheck-lost".into()]))?;
    tokio::select! {
        result = &mut run => panic!("unexpected terminal result {result:?}"),
        ready = received("lost") => ready?,
    }
    drop(run);
    assert_eq!(lost.snapshot().outcome, Outcome::Unknown);
    assert!(!lost.cancel());
    chat.disconnect().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "run with scripts/check-cli.py"]
async fn media() -> Result<()> {
    let program = env::var("ACP_TEST_PROGRAM")?;
    let cwd = env::current_dir()?;
    let mut group = launch(Path::new(&program)).sessions(&cwd)?;
    let id = group
        .new_session(NewSessionRequest::new(&cwd))
        .await?
        .session_id;
    let image = ImageContent::new(
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=",
        "image/png",
    );
    let blocks = vec!["acpcheck-media".into(), ContentBlock::Image(image)];
    let (handle, run) = group.start_turn(PromptRequest::new(id.clone(), blocks))?;
    let append = async {
        received("media").await?;
        let result =
            tokio::time::timeout(Duration::from_secs(5), handle.steer("acpcheck-extra")).await;
        std::fs::write("release", [])?;
        if matches!(
            env::var("ACP_TEST_RUNTIME")?.as_str(),
            "pi-native" | "codex-native"
        ) {
            result??;
        } else {
            assert_eq!(result?, Err(Error::MethodNotFound));
        }
        Ok::<_, Box<dyn std::error::Error>>(())
    };
    let (result, appended) = tokio::join!(run, append);
    assert_eq!(result?.execution.outcome, Outcome::Completed);
    appended?;
    assert!(!handle.snapshot().queued);
    assert!(handle.steer("acpcheck-stale").await.is_err());
    group.release(&id).await?;
    group.disconnect().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "run with scripts/check-cli.py"]
async fn overlap() -> Result<()> {
    let program = env::var("ACP_TEST_PROGRAM")?;
    let cwd = env::current_dir()?;
    let mut group = launch(Path::new(&program)).sessions(&cwd)?;
    let a = group
        .new_session(NewSessionRequest::new(&cwd))
        .await?
        .session_id;
    let (first, run_a) =
        group.start_turn(PromptRequest::new(a.clone(), vec!["acpcheck-first".into()]))?;
    let later = async {
        received("first").await?;
        let b = group
            .new_session(NewSessionRequest::new(&cwd))
            .await?
            .session_id;
        assert_ne!(a, b);
        assert_eq!(group.session_state(&a), SessionState::Busy);
        let (second, run_b) = group.start_turn(PromptRequest::new(
            b.clone(),
            vec!["acpcheck-cancel".into()],
        ))?;
        let signal = async {
            received("cancel").await?;
            assert_eq!(group.active_turns().len(), 2);
            assert!(second.cancel());
            Ok::<_, Box<dyn std::error::Error>>(())
        };
        let (result, sent) = tokio::join!(run_b, signal);
        std::fs::write("release", [])?;
        sent?;
        println!(
            "cancel {:?} route {:?}",
            second.snapshot().outcome,
            group.session_state(&b)
        );
        assert_eq!(result.unwrap_err(), Error::Cancelled);
        assert_eq!(second.snapshot().outcome, Outcome::Cancelled);
        assert!(!second.cancel());
        group.release(&b).await?;
        assert_eq!(group.session_state(&b), SessionState::Missing);
        Ok::<_, Box<dyn std::error::Error>>(())
    };
    let (result, other) = tokio::join!(run_a, later);
    other?;
    assert_eq!(result?.execution.outcome, Outcome::Completed);
    assert_eq!(group.session_state(&a), SessionState::Ready);
    let (_, run) =
        group.start_turn(PromptRequest::new(a.clone(), vec!["acpcheck-after".into()]))?;
    assert!(!first.cancel());
    assert_eq!(run.await?.execution.outcome, Outcome::Completed);
    group.release(&a).await?;
    group.disconnect().await?;
    Ok(())
}
