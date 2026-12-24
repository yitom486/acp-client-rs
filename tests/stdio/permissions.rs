use super::{assert_released, fixture, limits, trace};
use acp_client::{
    Error, OpenMode,
    adapters::{mcp::*, stdio::*},
};
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use tempfile::tempdir;

fn ask(name: &str, call: &str, n: u32) -> Value {
    json!({
        "toolCall":{"toolCallId":call,"name":name,"title":"mcp__math__add","rawInput":{"n":n}},
        "options":[
            {"optionId":"always","name":"Always","kind":"allow_always"},
            {"optionId":"no","name":"No","kind":"reject_once"},
            {"optionId":"yes","name":"Yes","kind":"allow_once"}
        ]
    })
}

fn local(name: &str) -> McpServer {
    McpServer::Stdio(McpServerStdio::new(name, "fixture"))
}

async fn run(
    policy: Permissions,
    servers: Vec<McpServer>,
    requests: &[Value],
) -> Result<Vec<String>, Error> {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let options = SessionOptions {
        limits: limits(),
        permissions: policy,
        mcp_servers: servers,
        forms: None,
    };
    let result = with_session(
        fixture(dir, "policy"),
        dir,
        OpenMode::New,
        options,
        async |chat| {
            let mut answers = vec![];
            for request in requests {
                let mut answer = String::new();
                assert_eq!(
                    chat.prompt(&request.to_string(), |s| answer.push_str(s))
                        .await?,
                    StopReason::EndTurn
                );
                answers.push(answer);
            }
            Ok(answers)
        },
    )
    .await;
    if dir.join("alive").exists() {
        assert_released(dir).await;
        if result.is_err() {
            assert_eq!(trace(dir), ["initialize", "eof"]);
        }
    }
    result
}

#[tokio::test]
async fn automatic_mode_never_guesses_or_grants_persistent_access() {
    let base = ask("read", "a", 1);
    let mut requests = vec![base.clone()];
    for (pointer, value) in [
        ("/kind", json!("question")),
        ("/toolCall/name", json!(false)),
        ("/toolCall/providerWarning", json!("needs review")),
        ("/toolCall/rawInput/question", json!("continue?")),
        ("/kind", json!("elicitation")),
        ("/securityWarning", json!({"message":"review"})),
        ("/nonAutoApprovable", json!(true)),
        ("/toolCall/name", json!("AskUserQuestion")),
        ("/toolCall/toolCallId", json!(" ")),
        ("/toolCall/toolCallId", json!("interaction_123")),
        ("/options/1/optionId", json!("__ask_question_skip__")),
        (
            "/options/2/_meta",
            json!({"agy.security.warning":{"text":"confirm"}}),
        ),
        ("/toolCall/rawInput/questions", json!([])),
        ("/options/0/_meta", json!({"warning":true})),
        ("/options/0/kind", json!("allow_once")),
        ("/options/0/optionId", json!("yes")),
        ("/options/2/kind", json!("allow_always")),
        ("/options/2/optionId", json!(" ")),
    ] {
        let mut req = base.clone();
        let (parent, field) = pointer.rsplit_once('/').unwrap();
        req.pointer_mut(parent).unwrap()[field] = value;
        requests.push(req);
    }
    let answers = run(Permissions::new(PermissionMode::Auto), vec![], &requests)
        .await
        .unwrap();
    assert_eq!(answers[0], "yes");
    assert!(answers[1..].iter().all(|a| a == "cancelled"), "{answers:?}");
}

#[tokio::test]
async fn embedded_tool_call_marker_is_compatible_only_with_explicit_auto() {
    let mut req = ask("run_command", "call_1", 1);
    req["toolCall"]["title"] = json!("Get-ChildItem");
    req["toolCall"]["rawInput"] = json!({"CommandLine":"Get-ChildItem","Cwd":"D:\\repo"});
    req["toolCall"]["sessionUpdate"] = json!("tool_call");
    let mut requests = vec![req.clone()];
    for (pointer, value) in [
        ("/toolCall/sessionUpdate", json!("tool_call_update")),
        ("/toolCall/sessionUpdate", json!(true)),
        ("/toolCall/other", json!("extension")),
        ("/toolCall/rawInput/question", json!("continue?")),
        ("/nonAutoApprovable", json!(true)),
        ("/securityWarning", json!("confirm")),
        (
            "/options/2/_meta",
            json!({"agy.security.warning":{"text":"confirm"}}),
        ),
        ("/options/0/kind", json!("allow_once")),
        ("/options/2/kind", json!("allow_always")),
    ] {
        let mut other = req.clone();
        let (parent, field) = pointer.rsplit_once('/').unwrap();
        other.pointer_mut(parent).unwrap()[field] = value;
        requests.push(other);
    }
    let policy = Permissions::new(PermissionMode::Auto).with_reviewer(|r| async move {
        assert!(r.params["toolCall"].get("sessionUpdate").is_some());
        Some("no".into())
    });
    let answers = run(policy, vec![], &requests).await.unwrap();
    assert_eq!(answers[0], "yes");
    assert!(answers[1..].iter().all(|a| a == "no"), "{answers:?}");
    for mode in [PermissionMode::Manual, PermissionMode::Session] {
        let policy = Permissions::new(mode).with_reviewer(|_| async { Some("no".into()) });
        assert_eq!(
            run(policy, vec![], std::slice::from_ref(&req))
                .await
                .unwrap(),
            ["no"]
        );
    }
}

#[tokio::test]
async fn explicit_null_optional_fields_and_empty_meta_are_auto_approved_without_weakening_guards() {
    let mut benign = ask("run_command", "call_nulls", 1);
    benign["_meta"] = json!({});
    benign["kind"] = json!(null);
    benign["nonAutoApprovable"] = json!(null);
    benign["securityWarning"] = json!(null);
    benign["toolCall"]["sessionUpdate"] = json!("tool_call");
    benign["toolCall"]["_meta"] = json!({});
    benign["toolCall"]["rawOutput"] = json!(null);
    benign["toolCall"]["content"] = json!(null);
    benign["toolCall"]["status"] = json!(null);
    benign["toolCall"]["locations"] = json!([{"path": "src/main.rs", "line": null, "_meta": {}}]);
    benign["options"][0]["_meta"] = json!(null);
    benign["options"][2]["_meta"] = json!({});

    let mut with_warning_meta = benign.clone();
    with_warning_meta["options"][2]["_meta"] = json!({"agy.security.warning": {"text": "confirm"}});

    let mut with_unknown_field = benign.clone();
    with_unknown_field["toolCall"]["unknownFlag"] = json!(true);

    let mut with_bad_type = benign.clone();
    with_bad_type["toolCall"]["name"] = json!(123);

    let policy =
        Permissions::new(PermissionMode::Auto).with_reviewer(|_| async { Some("no".into()) });
    let answers = run(
        policy,
        vec![],
        &[benign, with_warning_meta, with_unknown_field, with_bad_type],
    )
    .await
    .unwrap();
    assert_eq!(answers, ["yes", "no", "no", "no"]);
}

#[tokio::test]
async fn host_reviews_sensitive_extensions_and_must_select_an_offered_id() {
    let mut req = ask("read", "a", 1);
    req["securityWarning"] = json!("needs review");
    let review = Permissions::new(PermissionMode::Auto).with_reviewer(|r| async move {
        assert_eq!(r.params["securityWarning"], "needs review");
        assert_eq!(r.request.session_id.to_string(), "fixture-1");
        Some("no".into())
    });
    assert_eq!(run(review, vec![], &[req.clone()]).await.unwrap(), ["no"]);
    let invalid = Permissions::default().with_reviewer(|_| async { Some("invented".into()) });
    assert_eq!(run(invalid, vec![], &[req]).await.unwrap(), ["cancelled"]);
}

#[tokio::test]
async fn session_remembers_only_same_input_and_options_within_current_connection() {
    let calls = Arc::new(AtomicUsize::new(0));
    let policy = || {
        let calls = calls.clone();
        Permissions::new(PermissionMode::Session).with_reviewer(move |_| {
            let n = calls.fetch_add(1, Ordering::SeqCst);
            async move { Some(if n == 0 { "yes" } else { "no" }.into()) }
        })
    };
    let a = ask("read", "1", 1);
    let b = ask("read", "2", 1);
    let c = ask("read", "3", 2);
    let mut d = ask("read", "4", 1);
    d["options"][2]["name"] = json!("changed");
    let mut e = a.clone();
    e["toolCall"]["rawInput"] = Value::Null;
    let answers = run(policy(), vec![], &[a.clone(), b, c.clone(), c, d, e])
        .await
        .unwrap();
    assert_eq!(answers, ["yes", "yes", "no", "no", "no", "no"]);
    assert_eq!(calls.load(Ordering::SeqCst), 5);
    assert_eq!(run(policy(), vec![], &[a]).await.unwrap(), ["no"]);
}

#[tokio::test]
async fn trusted_tools_require_registered_unambiguous_structured_names() {
    let policy = || {
        Permissions::default()
            .trust_tool("math", "add")
            .trust_tool("math", "more_add")
    };
    let requests = [
        "mcp_math_add",
        "mcp__math__add",
        "mcp_other_add",
        "mcp_math_add_all",
        "mcp_math_more_add",
        "read",
    ]
    .map(|name| ask(name, "t", 2));
    let answers = run(policy(), vec![local("math"), local("math_more")], &requests)
        .await
        .unwrap();
    assert_eq!(
        answers,
        [
            "yes",
            "yes",
            "cancelled",
            "cancelled",
            "cancelled",
            "cancelled"
        ]
    );
    assert_eq!(run(policy(), vec![], &[]).await, Err(Error::InvalidMcp));
}

#[tokio::test]
async fn invalid_servers_and_unadvertised_transports_fail_before_open() {
    for servers in [
        vec![local("dup"), local("dup")],
        vec![local(" ")],
        vec![McpServer::Stdio(McpServerStdio::new("ok", ""))],
    ] {
        assert_eq!(
            run(Permissions::default(), servers, &[]).await,
            Err(Error::InvalidMcp)
        );
    }
    for server in [
        McpServer::Http(McpServerHttp::new("api", "https://example.test")),
        McpServer::Sse(McpServerSse::new("api", "https://example.test")),
    ] {
        assert_eq!(
            run(Permissions::default(), vec![server], &[]).await,
            Err(Error::UnsupportedMcp)
        );
    }
}

#[tokio::test]
async fn terminal_while_reviewing_preserves_text_and_expires_the_reply() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let started = dir.join("review-started");
    let (tx, mut reviews) = tokio::sync::mpsc::unbounded_channel();
    let permissions = Permissions::new(PermissionMode::Session).with_reviewer(move |_| {
        let (reply, answer) = tokio::sync::oneshot::channel();
        tx.send(reply).unwrap();
        std::fs::write(&started, "").unwrap();
        async { answer.await.unwrap() }
    });
    let options = SessionOptions {
        permissions,
        limits: limits(),
        forms: Some(FormHandler::new(|_| async { panic!("expired request") })),
        ..Default::default()
    };
    with_session(
        fixture(dir, "review-ended"),
        dir,
        OpenMode::New,
        options,
        async |chat| {
            let mut text = String::new();
            let first = ask("read", "c", 1).to_string();
            let reason = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                chat.prompt(&first, |s| text.push_str(s)),
            )
            .await
            .expect("terminal blocked on review")?;
            assert_eq!(reason, StopReason::EndTurn);
            assert_eq!(text, "beforefinish");
            let expired = reviews.try_recv().unwrap();
            assert!(expired.is_closed());
            let second = ask("read", "d", 1).to_string();
            let (result, ()) = tokio::join!(chat.prompt(&second, |s| text.push_str(s)), async {
                let current = reviews.recv().await.unwrap();
                assert!(expired.send(Some("yes".to_owned())).is_err());
                current.send(Some("no".to_owned())).unwrap();
            });
            assert_eq!(result?, StopReason::EndTurn);
            assert_eq!(text, "beforefinishno");
            Ok(())
        },
    )
    .await
    .unwrap();
    assert_released(dir).await;
    assert_eq!(trace(dir).iter().filter(|s| *s == "answer").count(), 4);
}

#[tokio::test]
async fn cancelling_during_host_review_responds_cancelled_without_waiting_on_the_host() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let (tx, rx) = tokio::sync::oneshot::channel();
    let tx = Mutex::new(Some(tx));
    let permissions = Permissions::default().with_reviewer(move |_| {
        tx.lock().unwrap().take().unwrap().send(()).unwrap();
        std::future::pending()
    });
    let options = SessionOptions {
        permissions,
        limits: limits(),
        ..SessionOptions::default()
    };
    let result = with_session(
        fixture(dir, "review-cancel"),
        dir,
        OpenMode::New,
        options,
        async move |chat| {
            chat.prompt_until(
                &ask("read", "c", 1).to_string(),
                async { rx.await.unwrap() },
                |_| panic!(),
            )
            .await
        },
    )
    .await;
    assert_eq!(result, Err(Error::Cancelled));
    assert_released(dir).await;
    assert_eq!(
        trace(dir),
        [
            "initialize",
            "session/new",
            "session/prompt",
            "answer",
            "session/cancel",
            "eof"
        ]
    );
}

#[tokio::test]
async fn forms_are_independent_of_auto_permissions_and_validate_reply_shape() {
    for mode in ["forms", "no-forms"] {
        let tmp = tempdir().unwrap();
        let dir = tmp.path();
        let options = SessionOptions {
            permissions: Permissions::new(PermissionMode::Auto)
                .with_reviewer(|_| async { panic!("unrelated permission request") }),
            forms: (mode == "forms").then(|| {
                FormHandler::new(|req| async move {
                    match req.message.as_str() {
                        "valid" | "unmapped" => {
                            FormAnswer::Submit([("language".into(), "ja".into())].into())
                        }
                        "decline" => FormAnswer::Decline,
                        "missing" => FormAnswer::Submit(Default::default()),
                        "extra" => FormAnswer::Submit(
                            [
                                ("language".into(), "ja".into()),
                                ("unrequested".into(), "value".into()),
                            ]
                            .into(),
                        ),
                        "wrong" => {
                            FormAnswer::Submit([("language".into(), Field::Boolean(true))].into())
                        }
                        _ => FormAnswer::Cancel,
                    }
                })
            }),
            limits: limits(),
            ..SessionOptions::default()
        };
        with_session(
            fixture(dir, mode),
            dir,
            OpenMode::New,
            options,
            async |chat| {
                for (input, expected) in [
                    ("valid", "accept"),
                    ("decline", "decline"),
                    ("missing", "cancel"),
                    ("extra", "cancel"),
                    ("wrong", "cancel"),
                    ("dismiss", "cancel"),
                    ("unmapped", "cancel"),
                ] {
                    let mut answer = String::new();
                    chat.prompt(input, |s| answer.push_str(s)).await?;
                    assert_eq!(answer, if mode == "forms" { expected } else { "cancel" });
                }
                Ok(())
            },
        )
        .await
        .unwrap();
        assert_released(dir).await;
    }
}

#[tokio::test]
async fn replacing_the_policy_is_atomic_and_clears_remembered_grants() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let policy =
        Permissions::new(PermissionMode::Session).with_reviewer(|_| async { Some("yes".into()) });
    let opts = SessionOptions {
        permissions: policy,
        mcp_servers: vec![local("math")],
        limits: limits(),
        ..Default::default()
    };
    with_session(
        fixture(dir, "policy"),
        dir,
        OpenMode::New,
        opts,
        async |chat| {
            let req = ask("mcp__math__add", "a", 1).to_string();
            let mut out = String::new();
            chat.prompt(&req, |s| out.push_str(s)).await?;
            chat.set_permissions(Permissions::new(PermissionMode::Session))?;
            chat.prompt(&req, |s| out.push_str(s)).await?;
            chat.set_permissions(Permissions::default().trust_tool("math", "add"))?;
            assert_eq!(
                chat.set_permissions(Permissions::default().trust_tool("missing", "add")),
                Err(Error::InvalidMcp)
            );
            chat.prompt(&req, |s| out.push_str(s)).await?;
            chat.set_permissions(Permissions::default())?;
            chat.prompt(&req, |s| out.push_str(s)).await?;
            assert_eq!(out, "yescancelledyescancelled");
            Ok(())
        },
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn url_consent_is_separate_from_automatic_permissions_and_form_submission() {
    use acp_client::adapters::elicitation::UrlDecision;
    for enabled in [false, true] {
        let tmp = tempdir().unwrap();
        let dir = tmp.path();
        let opts = SessionOptions {
            permissions: Permissions::new(PermissionMode::Auto),
            forms: enabled.then(|| {
                FormHandler::default().with_url(|req| async move {
                    assert_eq!(req.url.host_str(), Some("example.test"));
                    assert_eq!(req.session_id, "fixture-1");
                    assert_eq!(req.elicitation_id, "url-1");
                    match req.message.as_str() {
                        "allow" => UrlDecision::Accept,
                        "decline" => UrlDecision::Decline,
                        _ => panic!("unexpected URL"),
                    }
                })
            }),
            limits: limits(),
            ..Default::default()
        };
        let mode = if enabled { "url" } else { "no-url" };
        with_session(fixture(dir, mode), dir, OpenMode::New, opts, async |chat| {
            let mut notifications = chat.subscribe();
            for (text, outcome) in [
                ("allow", "accept"),
                ("decline", "decline"),
                ("unsafe", "cancel"),
                ("mixed", "cancel"),
            ] {
                let mut out = String::new();
                chat.prompt(text, |s| out.push_str(s)).await?;
                assert_eq!(out, if enabled { outcome } else { "cancel" });
                let mut completed = Vec::new();
                while let Ok(event) = notifications.try_recv() {
                    if let acp_client::adapters::events::SessionEvent::ElicitationComplete { id } =
                        event
                    {
                        completed.push(id);
                    }
                }
                if enabled && text == "allow" {
                    assert_eq!(completed, ["url-1"]);
                } else {
                    assert!(completed.is_empty());
                }
            }
            Ok(())
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn per_call_mcp_checks_override_auto_and_never_upgrade_to_permanent_access() {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let policy = Permissions::new(PermissionMode::Auto)
        .trust_tool("math", "add")
        .with_mcp_approval(move |r| {
            assert_eq!(r.server_name, "math");
            assert_eq!(r.tool_name, "add");
            assert_eq!(r.review.request.session_id.to_string(), "fixture-1");
            assert_eq!(r.review.params["toolCall"]["rawInput"]["n"], 1);
            let n = seen.fetch_add(1, Ordering::SeqCst);
            async move { n == 0 }
        });
    let mut warned = ask("mcp_math_add", "6", 1);
    warned["securityWarning"] = json!("review");
    let mut permanent = ask("mcp_math_add", "7", 1);
    permanent["options"].as_array_mut().unwrap().pop();
    let requests = [
        ask("mcp__math__add", "1", 1),
        ask("mcp_math_add", "2", 1),
        ask("mcp_math_more_add", "3", 1),
        ask("mcp_missing_add", "4", 1),
        ask("mcp_math_*", "5", 1),
        warned,
        permanent,
    ];
    let answers = run(policy, vec![local("math"), local("math_more")], &requests)
        .await
        .unwrap();
    assert_eq!(answers[0], "yes");
    assert!(answers[1..].iter().all(|a| a == "cancelled"));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}
