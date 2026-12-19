//! Exercise TurnForge's actual MCP server from a native CLI. Temporary data only.
use acp_client::adapters::{
    codex,
    mcp::{McpServer, McpServerHttp, McpServerStdio},
    runtime::{
        Launch, NativePayload, NewSessionRequest, PromptRequest, SessionUpdate, ToolPayload, lookup,
    },
    stdio,
};
use std::{
    env,
    path::Path,
    sync::{Arc, Mutex},
};
use turnforge::{
    Channel, Harness, Key, Start,
    memory::{SEARCH, SERVER},
};

// A separate official client verifies the current protocol revision. Its observations
// must never be used to mark a CLI's independent MCP connection as ready.
async fn sdk_check(
    path: &Path,
    reader: &Key,
    db: &mut Harness,
) -> Result<(), Box<dyn std::error::Error>> {
    use rmcp::{
        ClientLifecycleMode, ClientServiceExt, ServiceExt,
        model::{CallToolRequestParams, ProtocolVersion},
    };
    let memory = turnforge::mcp::MemoryServer::open(path, reader.clone())?;
    let (server, client) = tokio::io::duplex(16384);
    let task =
        tokio::spawn(async move { memory.serve(server).await.unwrap().waiting().await.unwrap() });
    let client = ()
        .serve_with_lifecycle(
            client,
            ClientLifecycleMode::Discover {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
            },
        )
        .await?;
    let tools = client.list_all_tools().await?;
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name, SEARCH);
    let search = || {
        CallToolRequestParams::new(SEARCH).with_arguments(
            serde_json::json!({"query":"fixture"})
                .as_object()
                .unwrap()
                .clone(),
        )
    };
    let records = client
        .call_tool(search())
        .await?
        .structured_content
        .unwrap();
    assert_eq!(records["memories"][0]["text"], "fixture note marker-7391");
    db.set_tool_access(reader, SERVER, SEARCH, false)?;
    assert!(client.list_all_tools().await?.is_empty());
    assert!(client.call_tool(search()).await.is_err());
    client.cancel().await?;
    task.await?;
    db.set_tool_access(reader, SERVER, SEARCH, true)?;
    println!("rmcp 2026-07-28 discover, list, call and grant revocation passed");
    Ok(())
}

#[tokio::test]
#[ignore = "run through check-cli.py --case mcp"]
async fn mcp() -> Result<(), Box<dyn std::error::Error>> {
    let runtime = env::var("ACP_TEST_RUNTIME")?;
    let program = env::var("ACP_TEST_PROGRAM")?;
    let cwd = env::current_dir()?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("fixture.sqlite");
    let mut db = Harness::open(&path)?;
    let owner = Key::new("org", "reader", Channel::Main, "desk");
    let source = Key::new("org", "reader", Channel::Topic, "example");
    let Start::Ready { ticket, .. } = db.begin(&source, "r", "req", "private-input")? else {
        panic!("unexpected existing turn")
    };
    db.bind(&ticket, "thread")?;
    db.complete(&ticket, "private-output")?;
    db.remember(&source, "req", "fixture note marker-7391")?;
    db.set_memory_access(&owner, &source, true)?;
    db.set_tool_access(&owner, SERVER, SEARCH, true)?;
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        sdk_check(&path, &owner, &mut db),
    )
    .await??;
    let server = if runtime == "copilot" || env::var_os("ACP_TEST_MCP_HTTP").is_some() {
        use rmcp::transport::streamable_http_server::{
            StreamableHttpService, session::local::LocalSessionManager,
        };
        let memory = turnforge::mcp::MemoryServer::open(&path, owner.clone())?;
        let service = StreamableHttpService::new(
            move || Ok(memory.clone()),
            Arc::new(LocalSessionManager::default()),
            Default::default(),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let route = format!("/{}", uuid::Uuid::new_v4());
        let url = format!("http://{}{route}", listener.local_addr()?);
        let app = axum::Router::new().route_service(&route, service);
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        McpServer::Http(McpServerHttp::new(SERVER, url))
    } else {
        McpServer::Stdio(
            McpServerStdio::new(SERVER, env!("CARGO_BIN_EXE_turnforge-memory")).args(vec![
                path.to_str().unwrap().into(),
                "org".into(),
                "reader".into(),
                "main".into(),
                "desk".into(),
            ]),
        )
    };

    let mut group = Launch::new(lookup(&runtime).unwrap(), Path::new(&program)).sessions(&cwd)?;
    let native = Arc::new(Mutex::new(Vec::new()));
    let trace = native.clone();
    let evidence = Arc::new(Mutex::new((false, false)));
    let seen = evidence.clone();
    let protocol = lookup(&runtime).unwrap().protocol;
    group.on_native_event(move |event| {
        assert_eq!(event.protocol, protocol);
        let kind = match event.payload {
            NativePayload::Tool(tool) => {
                assert!(!tool.id.is_empty());
                let data = match tool.source {
                    ToolPayload::Acp(SessionUpdate::ToolCall(call)) => {
                        assert_eq!(call.tool_call_id.to_string(), tool.id);
                        serde_json::to_value(call).unwrap()
                    }
                    ToolPayload::Acp(SessionUpdate::ToolCallUpdate(call)) => {
                        assert_eq!(call.tool_call_id.to_string(), tool.id);
                        serde_json::to_value(call).unwrap()
                    }
                    ToolPayload::Codex {
                        event: activity,
                        item,
                    } => {
                        assert_eq!(event.turn_id, Some(activity.turn_id.as_str()));
                        assert_eq!(activity.item_id, tool.id);
                        item.cloned().unwrap_or_default()
                    }
                    ToolPayload::Claude { block, .. } => {
                        assert!(block["id"] == tool.id || block["tool_use_id"] == tool.id);
                        block.clone()
                    }
                    ToolPayload::ClaudeProgress(frame) => {
                        assert_eq!(frame["tool_use_id"], tool.id);
                        frame.clone()
                    }
                    ToolPayload::Pi(frame) => {
                        assert_eq!(frame["toolCallId"], tool.id);
                        frame.clone()
                    }
                    _ => panic!("unexpected tool frame"),
                };
                let mut seen = seen.lock().unwrap();
                seen.0 |= ["args", "arguments", "input", "rawInput"]
                    .iter()
                    .any(|field| data[*field]["query"] == "fixture");
                seen.1 |= data.to_string().contains("marker-7391");
                if tool.start { "start" } else { "update" }
            }
            NativePayload::Finished { execution, result } => {
                assert_eq!(execution.session_id.to_string(), event.session_id);
                assert!(result.is_ok());
                "finished"
            }
            _ => return,
        };
        trace
            .lock()
            .unwrap()
            .push((event.session_id.to_owned(), kind));
    });
    let events = Arc::new(Mutex::new(Vec::new()));
    let log = events.clone();
    group.on_update(move |note| {
        let kind = match note.update {
            SessionUpdate::ToolCall(_) => "start",
            SessionUpdate::ToolCallUpdate(_) => "update",
            _ => return,
        };
        log.lock().unwrap().push((note.session_id, kind));
    });
    let reader = owner.clone();
    let approved = Arc::new(Mutex::new(Vec::new()));
    let reviewed = approved.clone();
    let check = move |server: String, tool: String| {
        let db = path.clone();
        let key = owner.clone();
        async move {
            let allowed = server == SERVER
                && tool == SEARCH
                && Harness::open(db)
                    .unwrap()
                    .tool_allowed(&key, &server, &tool)
                    .unwrap();
            println!("host approval allowed={allowed}");
            allowed
        }
    };
    use acp_client::adapters::runtime::NativeTools;
    let mut servers = vec![server];
    group = if runtime == "pi-native" {
        let mut entry = match servers.pop().unwrap() {
            McpServer::Stdio(s) => serde_json::json!({"command":s.command, "args":s.args}),
            McpServer::Http(s) => serde_json::json!({"url":s.url}),
            _ => unreachable!(),
        };
        let profile = dir.path().join("pi-profile");
        std::fs::create_dir(&profile)?;
        for file in ["models.json", "settings.json"] {
            std::fs::copy(cwd.parent().unwrap().join(file), profile.join(file))?;
        }
        entry["protocol"] = "2026-07-28".into();
        entry["exposure"] = "direct".into();
        let config = serde_json::json!({"autoEnableCodemode":false,"mcpServers":{(SERVER):entry}});
        std::fs::write(profile.join("mcp.json"), config.to_string())?;
        group.with_native_tools(move || {
            NativeTools::default()
                .with_pi_mcp(&profile, &["mcp__turnforge_memory__memory_search"])
                .unwrap()
        })?
    } else if runtime == "claude-native" {
        group.with_native_tools(move || {
            let check = check.clone();
            let reviewed = reviewed.clone();
            NativeTools::default().with_claude_reviewer(move |r| {
                assert_eq!(r.tool, "mcp__turnforge-memory__memory_search");
                assert_eq!(r.input, serde_json::json!({"query":"fixture"}));
                reviewed.lock().unwrap().push(r.session_id);
                check(SERVER.into(), SEARCH.into())
            })
        })?
    } else if runtime == "codex-native" {
        group.with_codex_config(move || {
            let check = check.clone();
            let reviewed = reviewed.clone();
            codex::Config::default().with_mcp_approval(move |r| {
                reviewed.lock().unwrap().push(r.thread_id);
                assert_eq!(r.arguments, Some(serde_json::json!({"query":"fixture"})));
                check(r.server_name, r.tool_name)
            })
        })?
    } else {
        let copilot = runtime == "copilot";
        group.with_acp_services(move || {
            let check = check.clone();
            let reviewed = reviewed.clone();
            let grant = check.clone();
            let permissions = stdio::Permissions::default()
                .with_reviewer(move |r| {
                    // Simulate the human's single-use decision for these two synthetic calls.
                    // Copilot supplies a display title but no structured server identity.
                    let reviewed = reviewed.clone();
                    let grant = grant.clone();
                    async move {
                        let p = &r.params;
                        let call = &p["toolCall"];
                        if !copilot
                            || r.is_question()
                            || !p["securityWarning"].is_null()
                            || !p["nonAutoApprovable"].is_null()
                            || !matches!(
                                call["toolCallId"].as_str(),
                                Some("call_memory" | "call_revoked")
                            )
                            || call["rawInput"] != serde_json::json!({"query":"fixture"})
                            || call["title"] != SEARCH
                            || !grant(SERVER.into(), SEARCH.into()).await
                        {
                            return None;
                        }
                        let once = p["options"]
                            .as_array()?
                            .iter()
                            .find(|o| o["kind"] == "allow_once")?;
                        reviewed
                            .lock()
                            .unwrap()
                            .push(r.request.session_id.to_string());
                        Some(once["optionId"].as_str()?.to_owned())
                    }
                })
                .with_mcp_approval(move |r| check(r.server_name, r.tool_name));
            (
                stdio::SessionOptions {
                    permissions,
                    ..Default::default()
                },
                Default::default(),
            )
        })?
    };
    let id = group
        .new_session(NewSessionRequest::new(&cwd).mcp_servers(servers))
        .await?
        .session_id;
    if matches!(runtime.as_str(), "codex-native" | "claude-native") {
        group.require_mcp_tool(&id, SERVER, SEARCH).await?;
        group.ensure_mcp(&id).await?;
    }
    for key in ["memory", "revoked"] {
        if key == "revoked" {
            // Keep the catalog and the CLI alive. The service must check the
            // source grant on each call, even if the CLI never asks for approval.
            db.set_memory_access(&reader, &source, false)?;
        }
        let (_, run) = group.start_turn(PromptRequest::new(
            id.clone(),
            vec![format!("acpcheck-{key}").into()],
        ))?;
        let report = run.await?;
        let (args, note) = std::mem::take(&mut *evidence.lock().unwrap());
        println!("native tool {key} query={args} marker={note}");
        assert!(args, "missing native tool input");
        assert_eq!(note, key == "memory", "unexpected native tool result");
        assert_eq!(
            report.response.stop_reason,
            acp_client::adapters::runtime::StopReason::EndTurn
        );
    }
    group.disconnect().await?;
    if !matches!(runtime.as_str(), "opencode" | "pi-native") {
        assert_eq!(*approved.lock().unwrap(), [id.to_string(), id.to_string()]);
    }
    let events = events.lock().unwrap();
    assert!(events.iter().all(|(sid, _)| *sid == id));
    assert!(events.iter().filter(|(_, k)| *k == "start").count() >= 2);
    let native = native.lock().unwrap();
    assert!(native.iter().all(|(sid, _)| sid == &id.to_string()));
    assert_eq!(
        native
            .iter()
            .filter(|(_, kind)| *kind == "finished")
            .count(),
        2
    );
    assert!(
        native
            .iter()
            .filter(|(_, kind)| *kind != "finished")
            .map(|(_, kind)| kind)
            .eq(events.iter().map(|(_, kind)| kind))
    );
    Ok(())
}
