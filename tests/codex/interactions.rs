use super::{fixture, log, released};
use acp_client::{Error, OpenMode, adapters::codex::*};
use serde_json::{Value, json};
use std::{
    future::pending,
    path::Path,
    sync::{Arc, Mutex},
};
use tempfile::tempdir;

fn plan(dir: &Path) -> Config {
    let mut config = fixture(dir, "plan");
    config.collaboration_mode = Some(CollaborationMode::Plan);
    config.effort = Some("high".into());
    config
}
async fn reply(chat: &mut Conversation, prompt: &str) -> Value {
    let mut text = String::new();
    chat.prompt(prompt, |s| text.push_str(s)).await.unwrap();
    serde_json::from_str(&text).unwrap()
}

#[tokio::test]
async fn questions_validate_choices_and_never_use_the_approval_callback() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let config = plan(dir)
        .with_reviewer(|_| async { panic!("question treated as approval") })
        .with_user_input(|input| async move {
            assert_eq!(input.thread_id, "saved");
            assert!(!input.is_blocking);
            assert_eq!(input.questions.len(), 2);
            assert!(input.questions[1].is_secret);
            match input.item_id.as_str() {
                "valid" => [
                    ("lang".into(), vec!["Japanese".into()]),
                    ("note".into(), vec!["test".into()]),
                ]
                .into(),
                "bad-label" => [("lang".into(), vec!["invented".into()])].into(),
                "bad-id" => [("invented".into(), vec!["Japanese".into()])].into(),
                other => panic!("unexpected input {other}"),
            }
        });
    with_session(config, dir, OpenMode::New, async |chat| {
        let result = reply(chat, "valid").await;
        assert_eq!(
            result,
            json!({"answers":{"lang":{"answers":["Japanese"]},"note":{"answers":["test"]}}})
        );
        for prompt in ["foreign-input", "duplicate", "bad-label", "bad-id"] {
            assert_eq!(reply(chat, prompt).await, json!({"answers":{}}));
        }
        Ok(())
    })
    .await
    .unwrap();
    released(dir).await;
}

#[tokio::test]
async fn mcp_forms_are_independent_and_only_submit_requested_fields() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let config = plan(dir).with_mcp_form(|request| async move {
        assert_eq!(request.server_name, "math");
        assert!(request.turn_id.is_none());
        match request.message.as_str() {
            "form" => FormAnswer::Submit([("n".into(), Field::Integer(17))].into()),
            "extra" => FormAnswer::Submit(
                [
                    ("n".into(), Field::Integer(17)),
                    ("extra".into(), Field::Integer(10)),
                ]
                .into(),
            ),
            "decline" => FormAnswer::Decline,
            _ => panic!("unsupported form sent to host"),
        }
    });
    with_session(config, dir, OpenMode::New, async |chat| {
        assert_eq!(
            reply(chat, "form").await,
            json!({"action":"accept","content":{"n":17}})
        );
        assert_eq!(reply(chat, "decline").await, json!({"action":"decline"}));
        for q in ["extra", "url"] {
            assert_eq!(reply(chat, q).await, json!({"action":"cancel"}));
        }
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn another_request_can_resolve_while_a_nonblocking_question_is_pending() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let (tx, mut rx) = tokio::sync::oneshot::channel::<()>();
    let marker = Mutex::new(Some(tx));
    let config = plan(dir).with_user_input(move |input| {
        let guard = if input.item_id == "pending" {
            marker.lock().unwrap().take()
        } else {
            None
        };
        async move {
            if let Some(_guard) = guard {
                return pending().await;
            }
            [("lang".into(), vec!["Japanese".into()])].into()
        }
    });
    with_session(config, dir, OpenMode::New, async move |chat| {
        let mut answer = String::new();
        chat.prompt("multi", |s| {
            // The peer resolved request 91 before this delta. Waiting until
            // turn/completed to discard the pending handler would be too late.
            assert_eq!(
                rx.try_recv(),
                Err(tokio::sync::oneshot::error::TryRecvError::Closed)
            );
            answer.push_str(s);
        })
        .await?;
        assert_eq!(
            serde_json::from_str::<Value>(&answer).unwrap(),
            json!({"answers":{"lang":{"answers":["Japanese"]}}})
        );
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(log(dir).iter().filter(|s| *s == "reply").count(), 1);
}

#[tokio::test]
async fn interrupt_abandons_host_input_and_cannot_send_a_late_answer() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let (tx, rx) = tokio::sync::oneshot::channel();
    let tx = Mutex::new(Some(tx));
    let config = plan(dir).with_user_input(move |_| {
        tx.lock().unwrap().take().unwrap().send(()).unwrap();
        pending()
    });
    with_session(config, dir, OpenMode::New, async move |chat| {
        let result = chat
            .prompt_until("valid", async { rx.await.unwrap() }, |_| panic!())
            .await;
        assert_eq!(result, Err(Error::Cancelled));
        chat.prompt("events", |s| assert_eq!(s, "visible")).await?;
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(
        log(dir),
        [
            "initialize",
            "initialized",
            "thread/start",
            "turn/start",
            "turn/interrupt",
            "turn/start",
            "eof"
        ]
    );
}

#[tokio::test]
async fn tool_events_follow_wire_order_and_stay_out_of_assistant_text() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let events = Arc::new(Mutex::new(vec![]));
    let sink = events.clone();
    let config = plan(dir).with_tool_events(move |event| {
        assert_eq!(event.thread_id, "saved");
        assert_eq!(event.turn_id, "t1");
        sink.lock().unwrap().push(match event.activity {
            ToolActivity::Started(info) => {
                assert_eq!(event.item_id, "m");
                info.tool.unwrap()
            }
            ToolActivity::Progress(s) | ToolActivity::Output(s) => s,
            ToolActivity::Completed(info) => info.status.unwrap(),
            ToolActivity::PatchUpdated(n) => format!("changed {n}"),
        });
    });
    with_session(config, dir, OpenMode::New, async |chat| {
        let mut text = String::new();
        chat.prompt("events", |s| text.push_str(s)).await?;
        assert_eq!(text, "visible");
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(
        *events.lock().unwrap(),
        ["add", "running", "completed", "log", "changed 1"]
    );
}

#[tokio::test]
async fn history_pages_preserve_order_filter_private_items_and_leave_prompts_clean() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    with_session(fixture(dir,"normal"),dir,OpenMode::RestoreOnly("saved"),async |chat|{
        assert!(chat.turns(0).is_err());
        assert!(chat.items(Some(" "),1).is_err());
        let mut turns=chat.turns(1)?;
        assert_eq!(turns.next_page().await?.unwrap()[0].id,"b");
        assert_eq!(turns.next_page().await?.unwrap()[0].id,"a");
        assert!(turns.next_page().await?.is_none());
        let mut items=chat.items(Some("a"),1)?;
        let first=items.next_page().await?.unwrap();
        assert!(first[0].content==HistoryContent::User(vec!["ask".into()]));
        assert!(items.next_page().await?.unwrap().is_empty());
        let tools=items.next_page().await?.unwrap();
        assert!(matches!(&tools[0].content,HistoryContent::Tool(info) if info.server.as_deref()==Some("math")));
        let last=items.next_page().await?.unwrap();
        assert!(last[0].content==HistoryContent::Assistant("17".into()));
        assert!(items.next_page().await?.is_none());
        chat.prompt("fresh",|s|assert_eq!(s,"fresh")).await?;
        Ok(())
    }).await.unwrap();
}

#[tokio::test]
async fn invalid_history_cursors_and_wrong_turns_stop_the_reader() {
    for mode in ["cycle", "wrong-turn", "wrong-thread", "unsupported"] {
        let tmp = tempdir().unwrap();
        let dir = tmp.path();
        with_session(fixture(dir, mode), dir, OpenMode::New, async |chat| {
            if mode == "wrong-thread" {
                let mut turns = chat.turns(1)?;
                assert_eq!(turns.next_page().await, Err(Error::SessionMismatch));
            } else if mode == "unsupported" {
                let mut turns = chat.turns(1)?;
                assert_eq!(turns.next_page().await, Err(Error::MethodNotFound));
            } else {
                let mut items = chat.items(Some("a"), 1)?;
                if mode == "cycle" {
                    items.next_page().await?;
                    items.next_page().await?;
                }
                assert!(matches!(
                    items.next_page().await,
                    Err(Error::InvalidResponse)
                ));
                assert!(items.next_page().await?.is_none());
            }
            chat.prompt("fresh", |s| assert_eq!(s, "fresh")).await?;
            Ok(())
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn a_form_submission_cannot_approve_an_mcp_tool() {
    let tmp = tempdir().unwrap();
    let config =
        plan(tmp.path()).with_mcp_form(|_| async { FormAnswer::Submit(Default::default()) });
    with_session(config, tmp.path(), OpenMode::New, async |chat| {
        for q in [
            "tool-add",
            "tool-unknown-kind",
            "tool-no-turn",
            "tool-bad-schema",
        ] {
            assert_eq!(reply(chat, q).await, json!({"action":"cancel"}), "{q}");
        }
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn native_mcp_approval_checks_scope_and_never_persists() {
    use acp_client::adapters::mcp::{McpServer, McpServerStdio};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let tmp = tempdir().unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    let mut config = plan(tmp.path())
        .with_mcp_form(|_| async { panic!("approval leaked to form") })
        .with_mcp_approval(move |r| {
            seen.fetch_add(1, Ordering::SeqCst);
            async move {
                assert_eq!(r.thread_id, "saved");
                assert_eq!(r.server_name, "math");
                assert_eq!(r.arguments, Some(json!({"a":12,"b":5})));
                r.tool_name == "add"
            }
        });
    config
        .mcp_servers
        .push(McpServer::Stdio(McpServerStdio::new("math", "fake")));
    with_session(config, tmp.path(), OpenMode::New, async |chat| {
        for _ in 0..2 {
            assert_eq!(
                reply(chat, "tool-add").await,
                json!({"action":"accept","content":{}})
            );
        }
        for q in [
            "tool-deny",
            "tool-wrong-server",
            "tool-unknown-kind",
            "tool-no-turn",
            "tool-other-turn",
            "tool-bad-name",
            "tool-bad-schema",
        ] {
            assert_eq!(reply(chat, q).await, json!({"action":"cancel"}), "{q}");
        }
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn native_policy_switch_changes_the_next_turn_and_host_reviewer_together() {
    let tmp = tempdir().unwrap();
    let config = fixture(tmp.path(), "policy-switch").with_reviewer(|_| async { true });
    with_session(config, tmp.path(), OpenMode::New, async |chat| {
        for (policy, expected) in [
            (ApprovalPolicy::Never, "decline"),
            (ApprovalPolicy::OnRequest, "accept"),
        ] {
            chat.set_approval_policy(policy)?;
            let mut out = String::new();
            chat.prompt("approval", |s| out.push_str(s)).await?;
            assert_eq!(out, expected);
        }
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn url_and_openai_form_require_their_own_handlers_and_valid_scope() {
    use acp_client::adapters::{
        elicitation::UrlDecision,
        mcp::{McpServer, McpServerStdio},
    };
    for enabled in [false, true] {
        let tmp = tempdir().unwrap();
        let mut config = plan(tmp.path()).with_mcp_form(|_| async { panic!("wrong handler") });
        config
            .mcp_servers
            .push(McpServer::Stdio(McpServerStdio::new("math", "fake")));
        if enabled {
            config = config
                .with_mcp_url(|req| async move {
                    assert_eq!(req.message, "link");
                    assert_eq!(req.server_name.as_deref(), Some("math"));
                    assert_eq!(req.url.host_str(), Some("example.test"));
                    UrlDecision::Accept
                })
                .with_openai_form(|req| async move {
                    assert!(matches!(
                        req.message.as_str(),
                        "extended" | "extended-invalid"
                    ));
                    let n = if req.message == "extended" { 1 } else { 2 };
                    FormAnswer::Submit([("n".into(), Field::Integer(n))].into())
                });
        }
        with_session(config, tmp.path(), OpenMode::New, async |chat| {
            let cancel = json!({"action":"cancel"});
            for s in [
                "link-other",
                "link-server",
                "link-mixed",
                "link-approval",
                "extended-invalid",
                "extended-extra",
                "extended-object",
            ] {
                assert_eq!(reply(chat, s).await, cancel);
            }
            assert_eq!(
                reply(chat, "link").await,
                if enabled {
                    json!({"action":"accept"})
                } else {
                    cancel.clone()
                }
            );
            assert_eq!(
                reply(chat, "extended").await,
                if enabled {
                    json!({"action":"accept","content":{"n":1}})
                } else {
                    cancel
                }
            );
            Ok(())
        })
        .await
        .unwrap();
    }
}

#[cfg(feature = "structured-forms")]
#[tokio::test]
async fn nested_forms_reject_lossy_schemas_out_of_scope_requests_and_invalid_answers() {
    use acp_client::adapters::mcp::{McpServer, McpServerStdio};
    let tmp = tempdir().unwrap();
    let mut config = plan(tmp.path()).with_structured_form(|r| async move {
        assert_eq!(r.server_name, "math");
        assert_eq!(
            r.requested_schema["properties"]["lessons"]["items"]["additionalProperties"],
            false
        );
        let mut value = json!({"lessons":[{"lang":"ja","count":4}]});
        match r.message.as_str() {
            "nested-ok" => {}
            "nested-wrong" => value["lessons"][0]["count"] = json!(3),
            "nested-field" => value["lessons"][0]["secret"] = json!("unexpected"),
            "nested-empty" => value["lessons"] = json!([]),
            "nested-decline" => return StructuredAnswer::Decline,
            "nested-dismiss" => return StructuredAnswer::Cancel,
            _ => panic!("unsupported request reached form handler"),
        }
        StructuredAnswer::Submit(value)
    });
    config
        .mcp_servers
        .push(McpServer::Stdio(McpServerStdio::new("math", "fake")));
    with_session(config, tmp.path(), OpenMode::New, async |chat| {
        assert_eq!(
            reply(chat, "nested-ok").await,
            json!({"action":"accept","content":{"lessons":[{"lang":"ja","count":4}]}})
        );
        assert_eq!(
            reply(chat, "nested-decline").await,
            json!({"action":"decline"})
        );
        for q in [
            "nested-wrong",
            "nested-field",
            "nested-empty",
            "nested-dismiss",
            "nested-ref",
            "nested-extension",
            "nested-schema",
            "nested-deep",
            "nested-large",
            "nested-server",
            "nested-turn",
            "nested-approval",
        ] {
            assert_eq!(reply(chat, q).await, json!({"action":"cancel"}), "{q}");
        }
        Ok(())
    })
    .await
    .unwrap();
}

#[cfg(feature = "structured-forms")]
#[tokio::test]
async fn conflicting_openai_form_handlers_fail_before_launch() {
    let tmp = tempdir().unwrap();
    let config = plan(tmp.path())
        .with_openai_form(|_| async { FormAnswer::Cancel })
        .with_structured_form(|_| async { StructuredAnswer::Cancel });
    assert!(matches!(
        Conversation::open(config, tmp.path(), OpenMode::New).await,
        Err(Error::Configuration)
    ));
    assert!(!tmp.path().join("log").exists());
}

#[tokio::test]
async fn legacy_history_is_opt_in_scoped_and_paged_locally() {
    for mode in ["legacy-wrapped", "legacy-bare"] {
        let tmp = tempdir().unwrap();
        let dir = tmp.path();
        with_session(
            fixture(dir, mode),
            dir,
            OpenMode::RestoreOnly("saved"),
            async |chat| {
                if mode == "legacy-bare" {
                    assert_eq!(chat.turns(1)?.next_page().await, Err(Error::Rpc(-32602)));
                }
                let mut turns = chat.turns(1)?.with_legacy_fallback();
                assert_eq!(turns.next_page().await?.unwrap()[0].id, "b");
                assert_eq!(turns.next_page().await?.unwrap()[0].id, "a");
                assert!(turns.next_page().await?.is_none());
                let mut items = chat.items(Some("a"), 1)?.with_legacy_fallback();
                assert!(
                    items.next_page().await?.unwrap()[0].content
                        == HistoryContent::User(vec!["ask".into()])
                );
                assert!(items.next_page().await?.unwrap().is_empty());
                assert!(
                    items.next_page().await?.unwrap()[0].content
                        == HistoryContent::Assistant("answer".into())
                );
                assert!(items.next_page().await?.is_none());
                chat.prompt("fresh", |s| assert_eq!(s, "fresh")).await?;
                Ok(())
            },
        )
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn legacy_history_stops_on_foreign_data_bad_params_or_late_refusal() {
    for (mode, expected) in [
        ("legacy-foreign", Error::SessionMismatch),
        ("legacy-params", Error::Rpc(-32602)),
        ("legacy-late", Error::MethodNotFound),
    ] {
        let tmp = tempdir().unwrap();
        let dir = tmp.path();
        with_session(fixture(dir, mode), dir, OpenMode::New, async |chat| {
            let mut turns = chat.turns(1)?.with_legacy_fallback();
            if mode == "legacy-late" {
                turns.next_page().await?;
            }
            assert_eq!(turns.next_page().await, Err(expected));
            assert!(turns.next_page().await?.is_none());
            Ok(())
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn native_skills_and_experimental_queue_keep_scope_and_real_receipts() {
    for mode in ["queue", "foreign-skills"] {
        let tmp = tempdir().unwrap();
        let dir = tmp.path();
        let mut config = fixture(dir, mode);
        config.experimental_queue = mode == "queue";
        with_session(config, dir, OpenMode::New, async |chat| {
            let mut events = chat.subscribe();
            let skills = chat.skills(true).await;
            if mode == "queue" {
                let skills = skills?;
                assert_eq!(skills.skills[0].name, "review");
                assert_eq!(skills.error_count, 1);
                assert_eq!(
                    events.try_recv().unwrap(),
                    acp_client::adapters::events::SessionEvent::SkillsChanged
                );
                assert_eq!(
                    chat.queue_page(None, 0).await.err(),
                    Some(Error::Configuration)
                );
                let page = chat.queue_page(None, 2).await?;
                assert_eq!(page.next_cursor.as_deref(), Some("page2"));
                assert_eq!(page.entries[0].client_message_id, "m");
                assert!(!chat.cancel_queued(&page.entries[0].id).await?);
            } else {
                assert_eq!(skills.err(), Some(Error::SessionMismatch));
                assert_eq!(
                    chat.queue_page(None, 2).await.err(),
                    Some(Error::MethodNotFound)
                );
                assert_eq!(chat.cancel_queued("q").await, Err(Error::MethodNotFound));
            }
            Ok(())
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn details_keep_early_public_summary_and_diff_separate_from_text() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let (tx, rx) = std::sync::mpsc::channel();
    let cfg = fixture(dir, "normal").with_turn_details(move |e| {
        assert_eq!((e.thread_id, e.turn_id), ("saved", "t1"));
        let value = match e.detail {
            Detail::FileChanges {
                item_id: "edit",
                changes,
            } => match changes.as_slice() {
                [edit, removed] => {
                    assert_eq!(edit.path, "a");
                    assert!(matches!(
                        edit.kind,
                        PatchKind::Update {
                            move_path: Some("b")
                        }
                    ));
                    assert!(matches!(removed.kind, PatchKind::Delete));
                    assert_eq!(removed.path, "c");
                    edit.diff
                }
                [add] if matches!(add.kind, PatchKind::Add) => add.diff,
                [] => "cleared",
                _ => panic!("incomplete change list"),
            },
            Detail::Diff { diff } => diff,
            Detail::Summary {
                item_id: "reason",
                index: 1,
                delta,
            } => delta,
            _ => panic!("unexpected event"),
        };
        tx.send(value.to_owned()).unwrap();
    });
    with_session(cfg, dir, OpenMode::New, async |chat| {
        let mut text = String::new();
        chat.prompt("details", |s| text.push_str(s)).await?;
        assert_eq!(text, "details");
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(
        rx.try_iter().collect::<Vec<_>>(),
        ["private edit", "cleared", "private add", "patch", "summary"]
    );
}
