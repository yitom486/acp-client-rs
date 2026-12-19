#![cfg(all(feature = "test-agent", feature = "runtimes"))]
use acp_client::{Error, adapters::runtime::*};
use agent_client_protocol::v1::schema::ContentBlock;
use std::{
    fs,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tempfile::tempdir;

fn group(name: &str, dir: &Path) -> SessionGroup<'static> {
    fs::write(dir.join("group"), "").unwrap();
    fs::write(dir.join("mode"), "group").unwrap();
    fs::write(dir.join("confirm"), "").unwrap();
    let exe = if name == "codex" {
        env!("CARGO_BIN_EXE_codex-test-server")
    } else {
        env!("CARGO_BIN_EXE_runtime-test-agent")
    };
    let mut launch = Launch::new(lookup(name).unwrap(), Path::new(exe));
    launch.limits.turn = Duration::from_secs(3);
    launch.sessions(dir).unwrap()
}

fn prompt(id: &SessionId, text: &str) -> PromptRequest {
    PromptRequest::new(id.clone(), vec![text.to_owned().into()])
}

#[tokio::test]
async fn identical_sdk_interface_across_all_builtin_agents() {
    for agent in BUILTINS {
        let dir = tempdir().unwrap();
        let name = if agent.protocol == Protocol::Codex {
            "codex"
        } else {
            agent.id
        };
        let mut g = group(name, dir.path());
        let a = g
            .new_session(NewSessionRequest::new(dir.path()))
            .await
            .unwrap()
            .session_id;
        let b = g
            .new_session(NewSessionRequest::new(dir.path()))
            .await
            .unwrap()
            .session_id;
        assert_ne!(a, b);
        let caps = g.agent_capabilities().unwrap();
        assert_eq!(
            caps.session_capabilities.close.is_some(),
            g.controls(&a).unwrap().close
        );
        let page = g.list_sessions(ListSessionsRequest::new()).await;
        if caps.session_capabilities.list.is_some() {
            let page = page.unwrap();
            assert_eq!(page.next_cursor.as_deref(), Some("page2"));
            assert_eq!(page.sessions[0].session_id.to_string(), "persisted");
            if agent.protocol == Protocol::Acp {
                assert_eq!(page.sessions[0].meta.as_ref().unwrap()["kept"], true);
            }
        } else {
            assert_eq!(page.unwrap_err(), Error::MethodNotFound);
        }
        assert_eq!(g.session_ids(), [a.clone(), b.clone()]);
        let updates = Arc::new(Mutex::new(Vec::new()));
        let sink = updates.clone();
        g.on_update(move |note| {
            if let SessionUpdate::AgentMessageChunk(c) = note.update
                && let ContentBlock::Text(t) = c.content
            {
                sink.lock().unwrap().push((note.session_id, t.text));
            }
        });
        assert_eq!(
            g.prompt_many([prompt(&a, "duplicate"), prompt(&a, "again")])
                .await
                .unwrap_err(),
            Error::SessionAlreadyOpen
        );
        let unknown = SessionId::new("unknown");
        assert_eq!(
            g.prompt_many([prompt(&b, "ignored"), prompt(&unknown, "missing")])
                .await
                .unwrap_err(),
            Error::ResourceNotFound
        );
        assert!(updates.lock().unwrap().is_empty());
        let [rb, ra] = g
            .prompt_many([prompt(&b, "second"), prompt(&a, "first")])
            .await
            .unwrap();
        for reply in [ra.unwrap(), rb.unwrap()] {
            if matches!(agent.protocol, Protocol::Claude | Protocol::Pi) {
                assert_eq!(reply.stop_reason, StopReason::MaxTokens);
                assert!(reply.usage.is_some());
            } else {
                assert_eq!(reply.stop_reason, StopReason::EndTurn);
            }
        }
        let data = updates.lock().unwrap().clone();
        assert_eq!(data.len(), 2, "{name}");
        for (id, text) in [(&a, "first"), (&b, "second")] {
            let text = if name == "codex" {
                id.to_string()
            } else {
                text.to_owned()
            };
            assert!(data.contains(&(id.clone(), text)), "{name}");
        }
        if g.controls(&a).unwrap().close {
            g.close_session(CloseSessionRequest::new(a.clone()))
                .await
                .unwrap();
        } else {
            assert_eq!(
                g.close_session(CloseSessionRequest::new(a.clone()))
                    .await
                    .unwrap_err(),
                Error::MethodNotFound
            );
            g.release(&a).await.unwrap();
        }
        assert_eq!(g.session_ids(), std::slice::from_ref(&b));
        g.prompt(prompt(&b, "still-live")).await.unwrap();
        if agent.protocol == Protocol::Acp {
            assert_eq!(
                g.resume_session(ResumeSessionRequest::new(a.clone(), dir.path()))
                    .await
                    .unwrap_err(),
                Error::RestoreUnsupported
            );
            g.load_session(LoadSessionRequest::new(a.clone(), dir.path()))
                .await
                .unwrap();
        } else {
            assert_eq!(
                g.load_session(LoadSessionRequest::new(a.clone(), dir.path()))
                    .await
                    .unwrap_err(),
                Error::MethodNotFound
            );
            g.resume_session(ResumeSessionRequest::new(a.clone(), dir.path()))
                .await
                .unwrap();
        }
        g.prompt(prompt(&a, "restored")).await.unwrap();
        g.disconnect().await.unwrap();
    }
}

#[tokio::test]
async fn sdk_cancellation_is_scoped_and_does_not_affect_the_next_prompt() {
    for name in ["opencode", "codex", "pi", "claude"] {
        let tmp = tempdir().unwrap();
        let mut g = group(name, tmp.path());
        let a = g
            .new_session(NewSessionRequest::new(tmp.path()))
            .await
            .unwrap()
            .session_id;
        let b = g
            .new_session(NewSessionRequest::new(tmp.path()))
            .await
            .unwrap()
            .session_id;
        let handle = g.cancellation();
        let target = a.clone();
        assert!(!handle.cancel(CancelNotification::new(a.clone())).unwrap());
        g.on_update(move |notification| {
            if notification.session_id == target
                && matches!(notification.update, SessionUpdate::AgentMessageChunk(_))
            {
                assert!(
                    handle
                        .cancel(CancelNotification::new(target.clone()))
                        .unwrap()
                );
                assert!(
                    !handle
                        .cancel(CancelNotification::new(target.clone()))
                        .unwrap()
                );
            }
        });
        let [left, right] = g
            .prompt_many([prompt(&a, "hold"), prompt(&b, "continue")])
            .await
            .unwrap();
        assert_eq!(left.unwrap().stop_reason, StopReason::Cancelled, "{name}");
        assert_ne!(right.unwrap().stop_reason, StopReason::Cancelled);
        g.prompt(prompt(&b, "next")).await.unwrap();
        g.disconnect().await.unwrap();
    }
}

#[tokio::test]
async fn acp_session_snapshots_metadata_and_workspace_are_preserved() {
    let tmp = tempdir().unwrap();
    let cwd = tmp.path();
    let mut g = group("opencode", cwd);
    let tag = serde_json::Map::from_iter([("test".to_owned(), serde_json::json!("echo"))]);
    assert_eq!(
        g.new_session(NewSessionRequest::new(cwd.join("other")))
            .await
            .unwrap_err(),
        Error::Configuration
    );
    assert_eq!(
        g.new_session(NewSessionRequest::new(cwd).additional_directories(vec![cwd.to_owned()]))
            .await
            .unwrap_err(),
        Error::MethodNotFound
    );
    let r = g
        .new_session(NewSessionRequest::new(cwd).meta(tag.clone()))
        .await
        .unwrap();
    assert_eq!(r.meta.as_ref(), Some(&tag));
    assert_eq!(r.config_options.unwrap().len(), 1);
    let id = r.session_id;
    let reply = g.prompt(prompt(&id, "child")).await.unwrap();
    assert_eq!(reply.meta.unwrap()["scope"], "turn");
    assert_eq!(g.children(&id).unwrap()[0].id, "worker");
    assert_eq!(
        g.prompt(prompt(&id, "unused").meta(tag.clone()))
            .await
            .unwrap_err(),
        Error::Configuration
    );
    let closed = g
        .close_session(CloseSessionRequest::new(id.clone()).meta(tag.clone()))
        .await
        .unwrap();
    assert_eq!(closed.meta.as_ref(), Some(&tag));
    let restored = g
        .load_session(LoadSessionRequest::new(id.clone(), cwd).meta(tag.clone()))
        .await
        .unwrap();
    assert_eq!(restored.meta.as_ref(), Some(&tag));
    assert!(g.children(&id).unwrap().is_empty());
    g.disconnect().await.unwrap();
}

#[tokio::test]
async fn listing_without_opening_does_not_create_an_empty_session() {
    for agent in ["opencode", "codex"] {
        let tmp = tempdir().unwrap();
        let mut g = group(agent, tmp.path());
        assert_eq!(
            g.list_sessions(ListSessionsRequest::new().cwd(tmp.path().join("elsewhere")))
                .await
                .unwrap_err(),
            Error::Configuration
        );
        let response = g.list_sessions(ListSessionsRequest::new()).await.unwrap();
        assert_eq!(response.sessions[0].title.as_deref(), Some("saved"));
        assert!(g.session_ids().is_empty());
        if agent == "codex" {
            let trace = fs::read_to_string(tmp.path().join("log")).unwrap();
            assert!(!trace.contains("thread/start"));
        }
        g.disconnect().await.unwrap();
    }
}

#[tokio::test]
async fn malformed_pi_turn_does_not_discard_the_other_result() {
    let tmp = tempdir().unwrap();
    let mut g = group("pi", tmp.path());
    let a = g
        .new_session(NewSessionRequest::new(tmp.path()))
        .await
        .unwrap()
        .session_id;
    let b = g
        .new_session(NewSessionRequest::new(tmp.path()))
        .await
        .unwrap()
        .session_id;
    let [bad, ok] = g
        .prompt_many([prompt(&a, "wrong"), prompt(&b, "fine")])
        .await
        .unwrap();
    assert!(bad.is_err());
    assert_eq!(ok.unwrap().stop_reason, StopReason::MaxTokens);
    g.prompt(prompt(&b, "again")).await.unwrap();
    g.disconnect().await.unwrap();
}

#[tokio::test]
async fn initial_option_and_system_prompt_require_advertised_capabilities() {
    use agent_client_protocol::v1::schema::{
        InitialSessionConfigOption, SessionConfigOptionValue, SystemPrompt, SystemPromptMode,
    };
    let tmp = tempdir().unwrap();
    let cwd = tmp.path();
    let mut g = group("opencode", cwd);
    let id = g
        .new_session(NewSessionRequest::new(cwd))
        .await
        .unwrap()
        .session_id;
    let system = SystemPrompt::new(vec!["instructions".into()]).mode(SystemPromptMode::Override);
    assert_eq!(
        g.new_session(NewSessionRequest::new(cwd).system_prompt(system))
            .await
            .unwrap_err(),
        Error::MethodNotFound
    );
    let option =
        InitialSessionConfigOption::new("llm", SessionConfigOptionValue::value_id("a".to_owned()));
    assert_eq!(
        g.new_session(NewSessionRequest::new(cwd).config_options(vec![option.clone(), option]))
            .await
            .unwrap_err(),
        Error::Configuration
    );
    assert_eq!(g.session_ids(), [id]);
    g.disconnect().await.unwrap();
}

#[tokio::test]
async fn unarchive_checks_archived_workspace_and_correlates_the_reply() {
    let tmp = tempdir().unwrap();
    let cwd = tmp.path();
    let launch = Launch::new(
        lookup("codex").unwrap(),
        Path::new(env!("CARGO_BIN_EXE_codex-test-server")),
    );
    let req = || UnarchiveSessionRequest::new("second");
    let tag: agent_client_protocol::v1::schema::Meta =
        serde_json::from_str(r#"{"test":"archive"}"#).unwrap();
    assert_eq!(
        launch
            .unarchive_session(cwd, req().meta(Some(tag.clone())))
            .await
            .unwrap_err(),
        Error::Configuration
    );
    assert_eq!(
        launch
            .unarchive_session(cwd, UnarchiveSessionRequest::new(" "))
            .await
            .unwrap_err(),
        Error::EmptySessionId
    );
    assert!(!cwd.join("log").exists());
    fs::write(cwd.join("mode"), "unarchive").unwrap();
    assert_eq!(
        launch
            .unarchive_session(cwd, UnarchiveSessionRequest::new("missing"))
            .await
            .unwrap_err(),
        Error::ResourceNotFound
    );
    assert!(
        !fs::read_to_string(cwd.join("log"))
            .unwrap()
            .contains("thread/unarchive")
    );
    launch.unarchive_session(cwd, req()).await.unwrap();
    for mode in ["unarchive-wrong-id", "unarchive-wrong-cwd"] {
        fs::write(cwd.join("mode"), mode).unwrap();
        assert_eq!(
            launch.unarchive_session(cwd, req()).await.unwrap_err(),
            Error::SessionMismatch
        );
    }
    let log = fs::read_to_string(cwd.join("log")).unwrap();
    assert_eq!(log.matches("thread/unarchive").count(), 3);
    assert!(!log.contains("thread/start") && !log.contains("thread/resume"));
    let program = Path::new(env!("CARGO_BIN_EXE_runtime-test-agent"));
    let acp = Launch::new(lookup("opencode").unwrap(), program);
    let response = acp
        .unarchive_session(
            cwd,
            UnarchiveSessionRequest::new("persisted").meta(Some(tag.clone())),
        )
        .await
        .unwrap();
    assert_eq!(response.meta, Some(tag));
    assert_eq!(
        acp.unarchive_session(cwd, req()).await.unwrap_err(),
        Error::ResourceNotFound
    );
    for name in ["claude", "pi"] {
        assert_eq!(
            Launch::new(lookup(name).unwrap(), program)
                .unarchive_session(cwd, req())
                .await
                .unwrap_err(),
            Error::MethodNotFound
        );
    }
}

#[tokio::test]
async fn group_queries_use_only_the_selected_attached_session() {
    use agent_client_protocol::v1::schema::AuthState;
    for name in ["opencode", "codex"] {
        let dir = tempdir().unwrap();
        let mut g = group(name, dir.path());
        let open = || NewSessionRequest::new(dir.path());
        g.new_session(open()).await.unwrap();
        let id = g.new_session(open()).await.unwrap().session_id;
        assert_eq!(
            g.quota_status(&SessionId::new("missing"), QuotaStatusRequest::new())
                .await
                .err(),
            Some(Error::ResourceNotFound)
        );
        let auth = g.auth_status(&id, AuthStatusRequest::new()).await.unwrap();
        let quota = g
            .quota_status(&id, QuotaStatusRequest::new())
            .await
            .unwrap();
        if name == "codex" {
            assert_eq!(auth.state, AuthState::Unknown);
            assert_eq!(quota.pools[0].meters[0].used_percent, Some(10.0));
        } else {
            assert_eq!(auth.state, AuthState::Authenticated);
            assert!(quota.pools.is_empty());
        }
        assert_eq!(g.session_ids().len(), 2);
        g.disconnect().await.unwrap();
    }
}

async fn wait_for_activity(handle: &mut TurnHandle) {
    while !handle.snapshot().running {
        handle
            .changed()
            .await
            .expect("turn ended before first output");
    }
}
#[tokio::test]
async fn preflight_checks_the_selected_route_without_starting_a_turn() {
    use agent_client_protocol::v1::schema::AudioContent;
    for name in ["pi", "claude", "codex", "opencode"] {
        let tmp = tempdir().unwrap();
        let mut g = group(name, tmp.path());
        assert_eq!(g.workspace(), tmp.path());
        let id = g
            .new_session(NewSessionRequest::new(tmp.path()))
            .await
            .unwrap()
            .session_id;
        g.preflight(&prompt(&id, "hold")).await.unwrap();
        if name == "pi" || name == "claude" {
            let audio = ContentBlock::Audio(AudioContent::new("eA==", "audio/wav"));
            let req = PromptRequest::new(id.clone(), vec!["sample".into(), audio]);
            assert_eq!(
                g.preflight(&req).await,
                Err(Error::UnsupportedBlock("audio"))
            );
        }
        assert_eq!(g.session_state(&id), SessionState::Ready);
        let (_, run) = g.start_turn(prompt(&id, "ok")).unwrap();
        run.await.unwrap();
        g.disconnect().await.unwrap();
    }
}

#[tokio::test]
async fn identical_thread_ids_on_separate_connections_do_not_share_turn_controls() {
    let left = tempdir().unwrap();
    let right = tempdir().unwrap();
    let mut a = group("codex", left.path());
    let mut b = group("codex", right.path());
    let id = a
        .new_session(NewSessionRequest::new(left.path()))
        .await
        .unwrap()
        .session_id;
    let other = b
        .new_session(NewSessionRequest::new(right.path()))
        .await
        .unwrap()
        .session_id;
    assert_eq!(id, other);
    let (mut ha, first) = a.start_turn(prompt(&id, "hold")).unwrap();
    let (mut hb, second) = b.start_turn(prompt(&other, "hold")).unwrap();
    let (cancelled, completed, ()) = tokio::join!(first, second, async {
        tokio::join!(wait_for_activity(&mut ha), wait_for_activity(&mut hb));
        assert!(ha.cancel());
        while ha.snapshot().outcome == Outcome::Pending {
            ha.changed().await.unwrap();
        }
        assert_eq!(hb.snapshot().outcome, Outcome::Pending);
        hb.steer("continue").await.unwrap();
    });
    assert_eq!(cancelled.err(), Some(Error::Cancelled));
    assert_eq!(ha.snapshot().outcome, Outcome::Cancelled);
    assert_eq!(completed.unwrap().execution.outcome, Outcome::Completed);
    a.disconnect().await.unwrap();
    b.disconnect().await.unwrap();
}

#[tokio::test]
async fn submit_during_an_existing_turn_then_release_just_one_route() {
    for name in ["codex", "pi", "opencode", "claude"] {
        let tmp = tempdir().unwrap();
        let mut g = group(name, tmp.path());
        let a = g
            .new_session(NewSessionRequest::new(tmp.path()))
            .await
            .unwrap()
            .session_id;
        let (mut ha, first) = g.start_turn(prompt(&a, "hold")).unwrap();
        let other = async {
            wait_for_activity(&mut ha).await;
            assert_eq!(g.session_state(&a), SessionState::Busy);
            assert!(matches!(
                g.start_turn(prompt(&a, "duplicate")),
                Err(Error::SessionAlreadyOpen)
            ));
            let b = g
                .new_session(NewSessionRequest::new(tmp.path()))
                .await
                .unwrap()
                .session_id;
            assert_eq!(g.session_state(&b), SessionState::Ready);
            assert_eq!(g.session_ids().len(), 2);
            if name == "codex" || name == "pi" {
                let (mut hb, second) = g.start_turn(prompt(&b, "hold")).unwrap();
                let (result, ()) = tokio::join!(second, async {
                    wait_for_activity(&mut hb).await;
                    assert!(hb.cancel());
                });
                assert_eq!(result.err(), Some(Error::Cancelled));
                assert_eq!(hb.snapshot().outcome, Outcome::Cancelled);
                assert!(!hb.cancel());
                g.release(&b).await.unwrap();
                assert_eq!(g.session_state(&b), SessionState::Missing);
                ha.steer(if name == "pi" { "append" } else { "continue" })
                    .await
                    .unwrap();
            } else {
                let (_, second) = g.start_turn(prompt(&b, "independent")).unwrap();
                second.await.unwrap();
                g.release(&b).await.unwrap();
                assert!(ha.cancel());
            }
        };
        let (result, ()) =
            tokio::time::timeout(Duration::from_secs(6), async { tokio::join!(first, other) })
                .await
                .unwrap();
        if name == "codex" || name == "pi" {
            assert_eq!(result.unwrap().execution.outcome, Outcome::Completed);
            let (_, next) = g.start_turn(prompt(&a, "next")).unwrap();
            assert!(!ha.cancel());
            assert_eq!(ha.steer("expired").await, Err(Error::SessionClosed));
            next.await.unwrap();
        } else {
            assert_eq!(result.err(), Some(Error::Cancelled));
        }
        g.release(&a).await.unwrap();
        g.disconnect().await.unwrap();
    }
}

#[tokio::test]
async fn acp_diffs_are_opt_in_session_scoped_replacements() {
    use acp_client::adapters::stdio::ClientServices;
    let tmp = tempdir().unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut first = true;
    let mut g = group("opencode", tmp.path())
        .with_acp_services(move || {
            let mut services = ClientServices::default();
            if first {
                first = false;
                let tx = tx.clone();
                services = services.on_tool_diffs(move |snapshot| {
                    assert_eq!(snapshot.tool_call_id.to_string(), "edit");
                    let texts = snapshot
                        .diffs
                        .iter()
                        .map(|d| (d.old_text.clone(), d.new_text.clone()))
                        .collect::<Vec<_>>();
                    tx.send((snapshot.session_id.clone(), texts)).unwrap();
                });
            }
            (Default::default(), services)
        })
        .unwrap();
    g.on_update(|note| {
        let encoded = serde_json::to_string(&note).unwrap();
        for private in ["private", "secret", "before", "next.txt"] {
            assert!(!encoded.contains(private));
        }
    });
    let a = g
        .new_session(NewSessionRequest::new(tmp.path()))
        .await
        .unwrap()
        .session_id;
    let b = g
        .new_session(NewSessionRequest::new(tmp.path()))
        .await
        .unwrap()
        .session_id;
    assert_eq!(
        g.capabilities(&a)
            .unwrap()
            .get(Feature::ToolDiffs)
            .available,
        Support::Yes
    );
    assert_eq!(
        g.capabilities(&b)
            .unwrap()
            .get(Feature::ToolDiffs)
            .available,
        Support::No
    );
    let (_, left) = g.start_turn(prompt(&a, "patch")).unwrap();
    let (_, right) = g.start_turn(prompt(&b, "patch")).unwrap();
    let (left, right) = tokio::join!(left, right);
    left.unwrap();
    right.unwrap();
    assert_eq!(
        rx.try_recv().unwrap(),
        (
            a.clone(),
            vec![
                (Some("before".into()), "secret".into()),
                (None, "new".into())
            ]
        )
    );
    assert_eq!(rx.try_recv().unwrap(), (a, vec![]));
    assert!(rx.try_recv().is_err());
    g.disconnect().await.unwrap();
}

#[tokio::test]
async fn native_codex_events_scope_child_and_interaction_data_even_with_same_turn_id() {
    use acp_client::adapters::{codex::Detail, events::SessionEvent};
    let tmp = tempdir().unwrap();
    let mut g = group("codex", tmp.path());
    let a = g
        .new_session(NewSessionRequest::new(tmp.path()))
        .await
        .unwrap()
        .session_id;
    let b = g
        .new_session(NewSessionRequest::new(tmp.path()))
        .await
        .unwrap()
        .session_id;
    let (send, recv) = std::sync::mpsc::channel();
    g.on_native_event(move |e| {
        let kind = match e.payload {
            NativePayload::Tool(tool) => {
                let ToolPayload::Codex { item: None, .. } = tool.source else {
                    panic!("collaboration item leaked");
                };
                "collab"
            }
            NativePayload::CodexDetail(d) => {
                let Detail::Interaction { request_id, .. } = d.detail else {
                    panic!()
                };
                assert_eq!(request_id, e.session_id);
                "interaction"
            }
            NativePayload::Activity(SessionEvent::Child { id, .. }) => {
                assert_eq!(id, "child");
                "child"
            }
            NativePayload::Update(u) => {
                assert!(!serde_json::to_string(u).unwrap().contains("private"));
                return;
            }
            NativePayload::Finished { .. } => "finished",
            _ => return,
        };
        assert_eq!(e.turn_id, Some("same-turn"));
        send.send((e.session_id.to_owned(), kind)).unwrap();
    });
    let (_, left) = g.start_turn(prompt(&a, "pair")).unwrap();
    let (_, right) = g.start_turn(prompt(&b, "pair")).unwrap();
    tokio::try_join!(left, right).unwrap();
    let rows = recv.try_iter().collect::<Vec<_>>();
    for sid in ["c1", "c2"] {
        for kind in ["interaction", "finished"] {
            assert_eq!(
                rows.iter().filter(|(s, k)| s == sid && *k == kind).count(),
                1
            );
        }
    }
    for kind in ["child", "collab"] {
        assert!(rows.contains(&("c1".into(), kind)));
        assert!(!rows.contains(&("c2".into(), kind)));
    }
    g.disconnect().await.unwrap();
}

#[tokio::test]
async fn native_acp_tools_preserve_sparse_updates_and_isolate_observers() {
    let tmp = tempdir().unwrap();
    let mut g = group("opencode", tmp.path());
    let a = g
        .new_session(NewSessionRequest::new(tmp.path()))
        .await
        .unwrap()
        .session_id;
    let b = g
        .new_session(NewSessionRequest::new(tmp.path()))
        .await
        .unwrap()
        .session_id;
    let install = |g: &mut SessionGroup<'_>| {
        let (send, recv) = std::sync::mpsc::channel();
        g.on_native_event(move |event| {
            assert_eq!(event.protocol, Protocol::Acp);
            assert!(event.turn_id.is_none());
            let phase = match event.payload {
                NativePayload::Tool(tool) => {
                    assert_eq!(tool.id, "edit");
                    match tool.source {
                        ToolPayload::Acp(SessionUpdate::ToolCall(call)) => {
                            assert!(tool.start);
                            assert_eq!(call.raw_input.as_ref().unwrap()["token"], "secret");
                            assert_eq!(call.content.len(), 3);
                            "start"
                        }
                        ToolPayload::Acp(SessionUpdate::ToolCallUpdate(update)) => {
                            match &update.fields.content {
                                None => "keep",
                                Some(c) if c.is_empty() => "clear",
                                _ => panic!("unexpected diff replacement"),
                            }
                        }
                        _ => panic!("unexpected raw tool"),
                    }
                }
                NativePayload::Finished { result, .. } => {
                    assert!(result.is_ok());
                    "finished"
                }
                NativePayload::Update(
                    SessionUpdate::ToolCall(_) | SessionUpdate::ToolCallUpdate(_),
                ) => panic!("duplicate tool"),
                _ => return,
            };
            send.send((event.session_id.to_owned(), phase)).unwrap();
        });
        recv
    };
    let first = install(&mut g);
    assert_eq!(
        g.capabilities(&a)
            .unwrap()
            .get(Feature::ToolDiffs)
            .available,
        Support::Yes
    );
    let (_, left) = g.start_turn(prompt(&a, "patch")).unwrap();
    let second = install(&mut g);
    let (_, right) = g.start_turn(prompt(&b, "patch")).unwrap();
    let (l, r) = tokio::join!(left, right);
    l.unwrap();
    r.unwrap();
    let expected = |id: &SessionId| {
        ["start", "keep", "clear", "finished"].map(|phase| (id.to_string(), phase))
    };
    assert_eq!(first.try_iter().collect::<Vec<_>>(), expected(&a));
    assert_eq!(second.try_iter().collect::<Vec<_>>(), expected(&b));
    for result in g
        .prompt_many([prompt(&a, "patch"), prompt(&b, "patch")])
        .await
        .unwrap()
    {
        result.unwrap();
    }
    let batch = second.try_iter().collect::<Vec<_>>();
    assert_eq!(batch.len(), 6);
    for id in [a, b] {
        assert!(
            batch
                .iter()
                .filter(|(sid, _)| *sid == id.to_string())
                .eq(expected(&id)[..3].iter())
        );
    }
    g.disconnect().await.unwrap();
}

#[tokio::test]
async fn claude_tasks_are_scoped_by_session_and_run_even_after_result() {
    use acp_client::adapters::events::SessionEvent;
    let tmp = tempdir().unwrap();
    let mut g = group("claude", tmp.path());
    let a = g
        .new_session(NewSessionRequest::new(tmp.path()))
        .await
        .unwrap()
        .session_id;
    let b = g
        .new_session(NewSessionRequest::new(tmp.path()))
        .await
        .unwrap()
        .session_id;
    let mut events = g.subscribe(&a).unwrap();
    let (send, recv) = std::sync::mpsc::channel();
    g.on_native_event(move |event| {
        if let NativePayload::Activity(SessionEvent::Task(task)) = event.payload {
            assert_eq!(task.task_id, "same-task");
            send.send(event.session_id.to_owned()).unwrap();
        }
    });
    let (mut handle, run) = g.start_turn(prompt(&a, "hold-tasks")).unwrap();
    let (result, ()) = tokio::join!(run, async {
        wait_for_activity(&mut handle).await;
        assert!(g.tasks(&b).unwrap().is_empty());
        let (_, next) = g.start_turn(prompt(&b, "tasks")).unwrap();
        next.await.unwrap();
        g.set_thinking(&b, "4096").await.unwrap();
        assert_eq!(g.tasks(&b).unwrap()[0].status.as_deref(), Some("completed"));
        let tasks = g.tasks(&a).unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].run_id.as_deref(), Some("002"));
        assert_eq!(tasks[0].tool_use_id.as_deref(), Some("tool"));
        assert_eq!(tasks[0].parent_task_id.as_deref(), Some("parent"));
        assert_eq!(tasks[0].task_type.as_deref(), Some("local_agent"));
        assert_eq!(tasks[0].status.as_deref(), Some("running"));
        assert_eq!(tasks[0].background, Some(true));
        assert_eq!(tasks[0].progress, 1);
        assert!(g.children(&a).unwrap().is_empty());
        let mut count = 0;
        while let Ok(event) = events.try_recv() {
            assert!(!format!("{event:?}").contains("secret"));
            if let SessionEvent::Task(task) = event {
                assert_eq!(task.task_id, "same-task");
                count += 1;
            }
        }
        assert_eq!(count, 4);
        let live = recv.try_iter().collect::<Vec<_>>();
        assert_eq!(live.iter().filter(|sid| **sid == a.to_string()).count(), 4);
        assert!(live.contains(&b.to_string()));
        handle.cancel();
    });
    assert_eq!(result.err(), Some(Error::Cancelled));
    g.release(&a).await.unwrap();
    assert_eq!(g.tasks(&a), Err(Error::ResourceNotFound));
    g.disconnect().await.unwrap();
}

#[tokio::test]
async fn repeated_group_shutdown_signals_are_turn_local_and_never_replayed() {
    let tmp = tempdir().unwrap();
    let mut g = group("codex", tmp.path());
    let a = g
        .new_session(NewSessionRequest::new(tmp.path()))
        .await
        .unwrap()
        .session_id;
    let b = g
        .new_session(NewSessionRequest::new(tmp.path()))
        .await
        .unwrap()
        .session_id;
    for _ in 0..32 {
        let (mut ha, first) = g.start_turn(prompt(&a, "hold")).unwrap();
        let (mut hb, second) = g.start_turn(prompt(&b, "hold")).unwrap();
        let reserved = g.active_turns();
        assert_eq!(reserved.len(), 2);
        assert!(reserved.iter().all(|t| t.delivery == Delivery::NotSent));
        let (ra, rb, ()) = tokio::join!(first, second, async {
            tokio::join!(wait_for_activity(&mut ha), wait_for_activity(&mut hb));
            let busy = g.active_turns();
            assert!(
                busy.iter()
                    .all(|s| s.running && s.outcome == Outcome::Pending)
            );
            assert_eq!(g.cancel_active(), 2);
            assert_eq!(g.cancel_active(), 0);
        });
        assert_eq!(ra.err(), Some(Error::Cancelled));
        assert_eq!(rb.err(), Some(Error::Cancelled));
        assert_eq!(ha.snapshot().outcome, Outcome::Cancelled);
        assert_eq!(hb.snapshot().outcome, Outcome::Cancelled);
        assert!(g.active_turns().is_empty());
        assert_eq!(g.session_state(&a), SessionState::Ready);
        assert_eq!(g.session_state(&b), SessionState::Ready);
    }
    let (_, next) = g.start_turn(prompt(&b, "next")).unwrap();
    assert_eq!(next.await.unwrap().execution.outcome, Outcome::Completed);
    g.release(&a).await.unwrap();
    g.release(&b).await.unwrap();
    g.disconnect().await.unwrap();
    let log = fs::read_to_string(tmp.path().join("log")).unwrap();
    assert_eq!(log.matches("thread/start").count(), 2);
    assert_eq!(log.matches("turn/start").count(), 65);
    assert_eq!(log.matches("turn/interrupt").count(), 64);
}

#[tokio::test]
async fn dropped_or_disconnected_dynamic_turn_is_not_replayed() {
    for name in ["codex", "opencode", "pi"] {
        let tmp = tempdir().unwrap();
        let mut g = group(name, tmp.path());
        let a = g
            .new_session(NewSessionRequest::new(tmp.path()))
            .await
            .unwrap()
            .session_id;
        let (unsent, run) = g.start_turn(prompt(&a, "drop")).unwrap();
        drop(run);
        assert_eq!(unsent.snapshot().outcome, Outcome::NotSent);
        assert_eq!(g.session_state(&a), SessionState::Ready);
        let (mut started, mut run) = g.start_turn(prompt(&a, "hold")).unwrap();
        tokio::select! {
            _=wait_for_activity(&mut started)=>(),
            reply=&mut run=>panic!("unexpected reply {reply:?}"),
        }
        drop(run);
        assert_eq!(started.snapshot().outcome, Outcome::Unknown);
        assert_eq!(g.session_state(&a), SessionState::Invalid);
        assert!(matches!(
            g.start_turn(prompt(&a, "resend")),
            Err(Error::SessionClosed)
        ));
        g.release(&a).await.unwrap();
        // Dropping an ACP turn sends a best-effort cancellation. Its orphaned
        // terminal response can close the SDK driver before our stop signal.
        let shutdown = g.disconnect().await;
        if name == "opencode" {
            assert!(matches!(shutdown, Ok(()) | Err(Error::Disconnected)));
        } else {
            shutdown.unwrap();
        }
    }
    let tmp = tempdir().unwrap();
    let mut g = group("codex", tmp.path());
    let a = g
        .new_session(NewSessionRequest::new(tmp.path()))
        .await
        .unwrap()
        .session_id;
    let b = g
        .new_session(NewSessionRequest::new(tmp.path()))
        .await
        .unwrap()
        .session_id;
    let (lost, run) = g.start_turn(prompt(&a, "exit")).unwrap();
    assert!(run.await.is_err());
    assert_eq!(lost.snapshot().outcome, Outcome::Unknown);
    assert_eq!(g.session_state(&b), SessionState::Invalid);
    // Local release is still possible. It cannot confirm a remote close.
    assert!(matches!(
        g.close_session(CloseSessionRequest::new(b.clone())).await,
        Err(Error::SessionClosed)
    ));
    g.release(&b).await.unwrap();
    g.release(&a).await.unwrap();
    assert!(g.session_ids().is_empty());
    let _ = g.disconnect().await;
}
#[tokio::test]
async fn strict_resume_checks_saved_status_by_thread_without_replaying_a_turn() {
    let tmp = tempdir().unwrap();
    let mut g = group("codex", tmp.path());
    let a = g
        .new_session(NewSessionRequest::new(tmp.path()))
        .await
        .unwrap()
        .session_id;
    let b = g
        .new_session(NewSessionRequest::new(tmp.path()))
        .await
        .unwrap()
        .session_id;
    let (mut handle, mut run) = g.start_turn(prompt(&a, "hold")).unwrap();
    tokio::select! {
        _ = wait_for_activity(&mut handle) => (),
        reply = &mut run => panic!("unexpected reply {reply:?}"),
    }
    let turn = handle.snapshot().turn_id.unwrap();
    assert_eq!(
        g.saved_turn(&a, &turn).await,
        Err(Error::SessionAlreadyOpen)
    );
    drop(run);
    assert_eq!(handle.snapshot().outcome, Outcome::Unknown);
    g.disconnect().await.unwrap();

    let mut restored = group("codex", tmp.path());
    for (id, expected) in [(&a, "completed"), (&b, "interrupted")] {
        restored
            .resume_session(ResumeSessionRequest::new(id.clone(), tmp.path()))
            .await
            .unwrap();
        let record = restored.saved_turn(id, &turn).await.unwrap().unwrap();
        assert_eq!(record.id, turn);
        assert_eq!(record.status, expected);
        assert_eq!(restored.saved_turn(id, "missing").await.unwrap(), None);
    }
    assert_eq!(handle.snapshot().outcome, Outcome::Unknown);
    restored.disconnect().await.unwrap();
    let log = fs::read_to_string(tmp.path().join("log")).unwrap();
    assert_eq!(log.matches("turn/start").count(), 1);
    assert_eq!(log.matches("thread/start").count(), 2);
    assert_eq!(log.matches("thread/resume").count(), 2);
    assert!(!log.contains("thread/read"));
}

#[tokio::test]
async fn config_is_scoped_to_the_idle_route_while_a_sibling_runs() {
    let tmp = tempdir().unwrap();
    let mut g = group("opencode", tmp.path());
    let a = g
        .new_session(NewSessionRequest::new(tmp.path()))
        .await
        .unwrap()
        .session_id;
    let b = g
        .new_session(NewSessionRequest::new(tmp.path()))
        .await
        .unwrap()
        .session_id;
    let (mut handle, run) = g.start_turn(prompt(&a, "hold")).unwrap();
    let (result, ()) = tokio::join!(run, async {
        wait_for_activity(&mut handle).await;
        assert_eq!(g.set_mode(&a, "plan").await, Err(Error::SessionAlreadyOpen));
        assert_eq!(
            g.set_config_option(&a, "llm", "b").await,
            Err(Error::SessionAlreadyOpen)
        );
        g.set_config_option(&b, "llm", "b").await.unwrap();
        assert_eq!(g.capabilities(&b).unwrap().model.as_deref(), Some("b"));
        assert_eq!(g.capabilities(&a).unwrap().model.as_deref(), Some("a"));
        handle.cancel();
    });
    assert_eq!(result.err(), Some(Error::Cancelled));
    g.disconnect().await.unwrap();
}

#[tokio::test]
async fn pi_model_refresh_only_updates_the_requested_route() {
    use acp_client::adapters::events::SessionEvent;
    let tmp = tempdir().unwrap();
    let mut g = group("pi", tmp.path());
    let a = g
        .new_session(NewSessionRequest::new(tmp.path()))
        .await
        .unwrap()
        .session_id;
    let b = g
        .new_session(NewSessionRequest::new(tmp.path()))
        .await
        .unwrap()
        .session_id;
    for id in [&a, &b] {
        assert_eq!(g.model_ids(id).await.unwrap(), ["org/b"]);
    }
    let mut first = g.subscribe(&a).unwrap();
    let mut second = g.subscribe(&b).unwrap();
    fs::write(tmp.path().join("new-model"), "").unwrap();
    assert_eq!(g.refresh_model_ids(&a).await.unwrap(), ["org/c"]);
    assert_eq!(first.try_recv().unwrap(), SessionEvent::ModelsChanged);
    assert_eq!(g.refresh_model_ids(&a).await.unwrap(), ["org/c"]);
    assert_eq!(g.select_model(&a, "org/b").await, Err(Error::Configuration));
    assert_eq!(g.model_ids(&b).await.unwrap(), ["org/b"]);
    assert_eq!(g.command_names(&a).await.unwrap().unwrap(), ["fixture"]);
    assert_eq!(
        first.try_recv().unwrap(),
        SessionEvent::CommandsChanged { count: 1 }
    );
    assert_eq!(g.command_names(&a).await.unwrap().unwrap(), ["fixture"]);
    assert!(first.try_recv().is_err());
    assert!(second.try_recv().is_err());
    g.disconnect().await.unwrap();
}

#[tokio::test]
async fn group_controls_share_model_and_thinking_validation() {
    for (name, target) in [("opencode", "b"), ("claude", "b"), ("pi", "org/b")] {
        let tmp = tempdir().unwrap();
        let mut g = group(name, tmp.path());
        let a = g
            .new_session(NewSessionRequest::new(tmp.path()))
            .await
            .unwrap()
            .session_id;
        assert!(g.model_ids(&a).await.unwrap().iter().any(|x| x == target));
        if matches!(name, "opencode" | "claude") {
            assert_eq!(g.refresh_model_ids(&a).await, Err(Error::MethodNotFound));
        }
        g.select_model(&a, target).await.unwrap();
        assert_eq!(g.capabilities(&a).unwrap().model.as_deref(), Some(target));
        if name != "opencode" {
            let value = if name == "pi" { "high" } else { "4096" };
            g.set_thinking(&a, value).await.unwrap();
            assert_eq!(g.capabilities(&a).unwrap().thinking.as_deref(), Some(value));
            assert_eq!(g.command_names(&a).await.unwrap().unwrap(), ["fixture"]);
        }
        g.disconnect().await.unwrap();
    }
}
