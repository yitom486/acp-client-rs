//! Scripted ACP peer for integration tests only. Does not contact a provider.
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufRead, Write},
    path::PathBuf,
};

fn send(message: Value) {
    let mut out = io::stdout().lock();
    writeln!(out, "{message}").unwrap();
    out.flush().unwrap();
}
fn respond(id: &Value, result: Value) {
    send(json!({"jsonrpc":"2.0","id":id,"result":result}));
}
fn chunk(session: &str, kind: &str, text: &str) {
    send(json!({"jsonrpc":"2.0","method":"session/update","params":{
        "sessionId":session,"update":{"sessionUpdate":kind,"content":{"type":"text","text":text}}
    }}));
}
fn options(big: bool) -> Vec<Value> {
    let mut out = vec![
        json!({"id":"llm","name":"Model","type":"select","category":"model","currentValue":if big{"big"}else{"small"},"options":[{"value":"small","name":"Small"},{"value":"big","name":"Big"}]}),
    ];
    if big {
        out.push(json!({"id":"depth","name":"Effort","type":"select","category":"thought_level","currentValue":"high","options":[{"group":"group","name":"Main","options":[{"value":"high","name":"High"}]}]}));
    }
    out
}
fn mode_options(current: &str) -> Value {
    json!([{"id":"work-style","name":"Mode","category":"mode","type":"select","currentValue":current,
          "options":[{"value":"read","name":"Read"},{"value":"plan","name":"Plan"}]}])
}
fn main() {
    let dir = PathBuf::from(std::env::args_os().nth(1).unwrap());
    let mode = std::env::args().nth(2).unwrap();
    if mode == "mcp-handshake" {
        let mut lines = io::stdin().lock().lines();
        let request: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(request["method"], "initialize");
        assert_eq!(std::env::var("PROJECT_PROBE").unwrap(), "server");
        assert_eq!(std::env::var("PROJECT_ONLY").unwrap(), "project");
        respond(
            &request["id"],
            json!({"protocolVersion":"2025-06-18","capabilities":{},"serverInfo":{"name":"fixture","version":"1"}}),
        );
        let ack: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(ack["method"], "notifications/initialized");
        fs::write(dir.join("probe-ok"), "ok").unwrap();
        return;
    }
    let lock = File::create(dir.join("alive")).unwrap();
    lock.try_lock().unwrap();
    let mut log = OpenOptions::new()
        .append(true)
        .create(true)
        .open(dir.join("events"))
        .unwrap();
    let mut pending = None;
    let mut created = 0;
    let mut turns = std::collections::HashMap::<String, Value>::new();
    let session = "fixture-1";
    for line in io::stdin().lock().lines() {
        let msg: Value = serde_json::from_str(&line.unwrap()).unwrap();
        let id = &msg["id"];
        let params = &msg["params"];
        let method = msg["method"].as_str().unwrap_or("answer");
        writeln!(log, "{method}").unwrap();
        if mode == "group" {
            let key = params["sessionId"].as_str().unwrap_or_default();
            match method {
                "initialize" => respond(
                    id,
                    json!({"protocolVersion":1,"agentCapabilities":{"loadSession": true,"quota":{},"sessionCapabilities":{"close":{}}}}),
                ),
                "session/new" => {
                    assert_eq!(params["cwd"], json!(dir));
                    created += 1;
                    if dir.join("duplicate").exists() {
                        created = 1;
                    }
                    respond(id, json!({"sessionId":format!("s{created}")}));
                }
                "session/load" if key == "missing" => send(
                    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32002,"message":"missing"}}),
                ),
                "session/load" if key == "stall" => (),
                "session/load" => {
                    chunk(key, "agent_message_chunk", "history");
                    respond(id, json!({}));
                }
                "session/close" => respond(id, json!({})),
                "session/prompt" => match params["prompt"][0]["text"].as_str().unwrap() {
                    "exit" => return,
                    "hold" => {
                        turns.insert(key.into(), id.clone());
                        chunk(key, "agent_message_chunk", "ready");
                    }
                    "check" => {
                        turns.insert(key.into(), id.clone());
                        if turns.len() == 2 {
                            send(
                                json!({"jsonrpc":"2.0","method":"quota/status_update","params":{"pools":[]}}),
                            );
                            for s in ["s2", "s1"] {
                                chunk(s, "agent_message_chunk", s);
                                send(
                                    json!({"jsonrpc":"2.0","method":"opencode/session/child_update","params":{"rootSessionId":s,"childSessionId":format!("child-{s}"),"type":"status","status":"running"}}),
                                );
                                send(
                                    json!({"jsonrpc":"2.0","id":s,"method":"session/request_permission","params":{
                                        "sessionId":s, "toolCall":{"toolCallId":"same","title":"test"},
                                        "options":[{"optionId":"yes","name":"Permit","kind":"allow_once"}]
                                    }}),
                                );
                            }
                        }
                    }
                    "unscoped" => {
                        turns.insert(key.into(), id.clone());
                        send(
                            json!({"jsonrpc":"2.0","id":key,"method":"cursor/create_plan","params":{"plan":"unscoped"}}),
                        );
                    }
                    _ => {
                        chunk(key, "agent_message_chunk", key);
                        respond(id, json!({"stopReason":"end_turn"}));
                    }
                },
                "answer" => {
                    let s = id.as_str().unwrap();
                    let answer = if msg.get("error").is_some() {
                        "rejected"
                    } else {
                        msg["result"]["outcome"]["optionId"]
                            .as_str()
                            .unwrap_or("cancelled")
                    };
                    chunk(s, "agent_message_chunk", answer);
                    respond(&turns.remove(s).unwrap(), json!({"stopReason":"end_turn"}));
                }
                "session/cancel" => respond(
                    &turns.remove(key).unwrap(),
                    json!({"stopReason":"cancelled"}),
                ),
                "$/cancel_request" => (),
                _ => panic!("unexpected method {method}"),
            }
            continue;
        }
        match method {
            "$/cancel_request" if mode == "stall-open" => continue,
            "initialize" if mode == "stall-open" => continue,
            "initialize" if mode == "life" || mode == "life-mcp" => respond(
                id,
                json!({"protocolVersion":1,"agentCapabilities":{"sessionCapabilities":{"list":{},"fork":{},"archive":{},"close":{},"delete":{}}}}),
            ),
            "session/list" if mode == "life" => {
                assert_eq!(params["cwd"], json!(dir));
                let first = params["cursor"].is_null();
                respond(
                    id,
                    json!({"sessions":[{"cwd":dir,"sessionId":if first{"first"}else{"second"},
                        "title":dir.join("titled").exists().then_some(if first{"other"}else{"found"})}],"nextCursor":first.then_some("next")}),
                );
            }
            "session/fork" if mode == "life" => {
                if dir.join("empty").exists() {
                    send(
                        json!({"jsonrpc":"2.0","id":id,"error":{"code":-32602,"message":"empty parent"}}),
                    );
                    continue;
                }
                assert_eq!(params["sessionId"], session);
                assert_eq!(params["cwd"], json!(dir));
                respond(id, json!({"sessionId":"branch"}));
            }
            "session/delete" if dir.join("referenced").exists() => send(
                json!({"jsonrpc":"2.0","id":id,"error":{"code":-32600,"message":"referenced parent"}}),
            ),
            "session/close" | "session/archive" | "session/delete"
                if mode == "life" || mode == "life-mcp" =>
            {
                assert_eq!(params["sessionId"], session);
                respond(id, json!({}));
            }
            "initialize" if mode == "forms" || mode == "no-forms" => {
                assert_eq!(
                    params["clientCapabilities"]["elicitation"]["form"].is_object(),
                    mode == "forms"
                );
                assert!(params["clientCapabilities"]["elicitation"]["url"].is_null());
                respond(id, json!({"protocolVersion":1,"agentCapabilities":{}}));
            }
            "initialize" if matches!(mode.as_str(), "url" | "no-url") => {
                let caps = &params["clientCapabilities"]["elicitation"];
                assert_eq!(caps["url"].is_object(), mode == "url");
                assert!(caps["form"].is_null());
                respond(id, json!({"protocolVersion":1,"agentCapabilities":{}}));
            }
            "initialize" if mode == "catalog" => respond(
                id,
                json!({"protocolVersion":1,"agentInfo":{"name":"fixture","version":"1.2.3"},"authMethods":[{"id":"cli","name":"Login"}],"agentCapabilities":{}}),
            ),
            "session/new" if mode == "catalog" => {
                respond(id, json!({"sessionId":session}));
                send(
                    json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":session,"update":{"sessionUpdate":"available_commands_update","availableCommands":[{"name":"review","description":"Review changes","input":{"hint":"branch"}}]}}}),
                );
            }
            "initialize" if mode == "media" => respond(
                id,
                json!({"protocolVersion":1,"agentCapabilities":{"promptCapabilities":{"image":true,"audio":true,"embeddedContext":true}}}),
            ),
            "initialize" => respond(
                id,
                json!({"protocolVersion":1,"agentCapabilities":{"loadSession":true}}),
            ),
            "session/new" | "session/load" if matches!(mode.as_str(), "legacy" | "dual") => {
                let mut result = json!({"modes":{"currentModeId":"read","availableModes":[{"id":"read","name":"Read"},{"id":"plan","name":"Plan"}]}});
                if method == "session/new" {
                    result["sessionId"] = json!(session);
                }
                if mode == "dual" {
                    result["configOptions"] = mode_options("read");
                }
                respond(id, result);
            }
            "session/set_mode" if mode == "legacy" => {
                assert_eq!(params["sessionId"], session);
                assert_eq!(params["modeId"], "plan");
                respond(id, json!({}));
            }
            "session/set_config_option" if mode == "dual" => {
                assert_eq!(params["configId"], "work-style");
                assert_eq!(params["value"], "plan");
                respond(id, json!({"configOptions":mode_options("plan")}));
            }
            "session/prompt" if mode == "legacy" => {
                send(
                    json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":session,
                    "update":{"sessionUpdate":"current_mode_update","currentModeId":"read"}}}),
                );
                respond(id, json!({"stopReason":"end_turn"}));
            }
            "session/new" if mode == "controls" => respond(
                id,
                json!({"sessionId":session,"configOptions":options(false)}),
            ),
            "session/set_config_option" if mode == "controls" => {
                assert_eq!(params["sessionId"], session);
                assert!(params["value"] == "big" || params["value"] == "high");
                respond(
                    id,
                    json!({"configOptions":options(!dir.join("mismatch").exists())}),
                );
            }
            "session/prompt" if mode == "controls" || mode == "catalog" => {
                let update = |u: Value| {
                    send(
                        json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":session,"update":u}}),
                    )
                };
                if mode == "catalog" {
                    update(
                        json!({"sessionUpdate":"available_commands_update","availableCommands":[]}),
                    );
                }
                if params["prompt"][0]["text"] == "title-test" {
                    update(json!({"sessionUpdate":"session_info_update","title":"Title\n   demo"}));
                    update(
                        json!({"sessionUpdate":"session_info_update","updatedAt":"2026-12-01T12:00:00Z"}),
                    );
                }
                if params["prompt"][0]["text"] == "timeline" {
                    for text in ["公开", "摘要"] {
                        update(
                            json!({"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":text}}),
                        );
                    }
                    update(
                        json!({"sessionUpdate":"tool_call","toolCallId":"edit","kind":"edit","title":"hidden title",
                        "status":"in_progress","rawInput":{"command":"secret input"},
                        "content":[{"type":"diff","path":dir.join("src/demo.rs"),"oldText":"secret old","newText":"secret new"}]}),
                    );
                    update(
                        json!({"sessionUpdate":"tool_call_update","toolCallId":"edit","status":"completed"}),
                    );
                    update(
                        json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"public reply"}}),
                    );
                }
                update(json!({"sessionUpdate":"usage_update","used":20,"size":128}));
                update(
                    json!({"sessionUpdate":"tool_call","toolCallId":"call","title":"math","status":"in_progress","rawInput":{"private":true}}),
                );
                update(
                    json!({"sessionUpdate":"tool_call_update","toolCallId":"call","status":"completed"}),
                );
                update(
                    json!({"sessionUpdate":"config_option_update","configOptions":options(false)}),
                );
                fs::write(dir.join("mismatch"), "").unwrap();
                respond(
                    id,
                    json!({"stopReason":"end_turn","usage":{"inputTokens":20,"outputTokens":5,"totalTokens":25}}),
                );
            }
            "session/new" => {
                if mode == "recover" || mode == "life-mcp" {
                    assert_eq!(params["mcpServers"][0]["name"], "math");
                } else if mode != "policy" {
                    assert!(params["mcpServers"].as_array().is_none_or(Vec::is_empty));
                }
                fs::write(dir.join("session"), session).unwrap();
                respond(id, json!({"sessionId":session}));
            }
            "session/load" if mode == "controls" => {
                respond(id, json!({"configOptions":options(false)}))
            }
            "session/load" => {
                if mode == "recover" {
                    assert_eq!(params["mcpServers"][0]["name"], "math");
                }
                if params["sessionId"] != session || !dir.join("session").exists() {
                    send(
                        json!({"jsonrpc":"2.0","id":id,"error":{"code":-32002,"message":"unknown session"}}),
                    );
                    continue;
                }
                chunk(session, "agent_message_chunk", "old history");
                respond(id, json!({}));
            }
            "session/prompt" => {
                assert_eq!(params["sessionId"], session);
                assert!(pending.is_none());
                if mode == "media" || mode == "links" {
                    chunk(
                        session,
                        "agent_message_chunk",
                        &params["prompt"].to_string(),
                    );
                    respond(id, json!({"stopReason":"end_turn"}));
                    continue;
                }
                let text = params["prompt"][0]["text"].as_str().unwrap();
                if mode == "url" || mode == "no-url" {
                    pending = Some(id.clone());
                    let mut p = json!({
                        "sessionId":session,"mode":"url","message":text,"elicitationId":"url-1",
                        "url": if text=="unsafe" {"file:///tmp/path"}else{"https://example.test/approve"}
                    });
                    if text == "mixed" {
                        p["requestedSchema"] = json!({"type":"object","properties":{}});
                    }
                    send(
                        json!({"jsonrpc":"2.0","id":"url","method":"elicitation/create","params":p}),
                    );
                    continue;
                }
                if mode == "forms" || mode == "no-forms" {
                    pending = Some(id.clone());
                    let mut field = json!({"type":"string"});
                    if text == "unmapped" {
                        field["const"] = json!("en");
                    }
                    send(
                        json!({"jsonrpc":"2.0","id":"form","method":"elicitation/create","params":{
                            "sessionId":session,"mode":"form","message":text,
                            "requestedSchema":{"type":"object","properties":{"language":field},"required":["language"]}
                        }}),
                    );
                    continue;
                }
                if mode == "review-ended" && !dir.join("review-started").exists() {
                    let mut request: Value = serde_json::from_str(text).unwrap();
                    request["sessionId"] = json!(session);
                    send(
                        json!({"jsonrpc":"2.0","id":"expired","method":"session/request_permission","params":request}),
                    );
                    while !dir.join("review-started").exists() {
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                    send(
                        json!({"jsonrpc":"2.0","id":"waiting","method":"session/request_permission","params":request}),
                    );
                    send(
                        json!({"jsonrpc":"2.0","id":"waiting-form","method":"elicitation/create","params":{
                            "sessionId":session,"mode":"form","message":"pending",
                            "requestedSchema":{"type":"object","properties":{}}
                        }}),
                    );
                    chunk(session, "agent_message_chunk", "before");
                    chunk(session, "agent_message_chunk", "finish");
                    respond(id, json!({"stopReason":"end_turn"}));
                    continue;
                }
                if matches!(mode.as_str(), "policy" | "review-cancel" | "review-ended") {
                    let mut request: Value = serde_json::from_str(text).unwrap();
                    request["sessionId"] = json!(session);
                    pending = Some(id.clone());
                    send(
                        json!({"jsonrpc":"2.0","id":"allow","method":"session/request_permission","params":request}),
                    );
                    continue;
                }
                match text {
                    "rpc-error" => send(
                        json!({"jsonrpc":"2.0","id":id,"error":{"code":-32603,"message":"test error"}}),
                    ),
                    "disconnect" => {
                        chunk(session, "agent_message_chunk", "partial");
                        eprintln!("private child diagnostic");
                        std::process::exit(17);
                    }
                    "stream" => {
                        for s in ["a", "b", "c", "d", "e", "f"] {
                            std::thread::sleep(std::time::Duration::from_millis(50));
                            chunk(session, "agent_message_chunk", s);
                        }
                        respond(id, json!({"stopReason":"end_turn"}));
                    }
                    "hold" | "too big" => {
                        pending = Some(id.clone());
                        chunk(
                            session,
                            "agent_message_chunk",
                            if text == "hold" { "ready" } else { "你好" },
                        );
                    }
                    "permission" => {
                        pending = Some(id.clone());
                        send(
                            json!({"jsonrpc":"2.0","id":"allow","method":"session/request_permission","params":{
                                "sessionId":session, "toolCall":{"toolCallId":"a","title":"test"},
                                "options":[{"optionId":"yes","name":"Permit","kind":"allow_once"}]
                            }}),
                        );
                    }
                    "refuse" => respond(id, json!({"stopReason":"refusal"})),
                    _ => {
                        chunk("different", "agent_message_chunk", "not for you");
                        chunk(session, "agent_thought_chunk", "private");
                        chunk(session, "agent_message_chunk", "你好");
                        chunk(session, "agent_message_chunk", text);
                        respond(id, json!({"stopReason":"end_turn"}));
                    }
                }
            }
            "session/cancel" => {
                assert_eq!(params["sessionId"], session);
                if mode == "ignore" {
                    continue;
                }
                chunk(session, "agent_message_chunk", "late");
                let prompt = pending.take().unwrap();
                match mode.as_str() {
                    "rpc-cancel" => send(
                        json!({"jsonrpc":"2.0","id":prompt,"error":{"code":-32800,"message":"cancelled"}}),
                    ),
                    "finished" => respond(&prompt, json!({"stopReason":"end_turn"})),
                    _ => respond(&prompt, json!({"stopReason":"cancelled"})),
                }
            }
            "answer" => {
                if id == "waiting-form" {
                    assert_eq!(msg["result"]["action"], "cancel");
                    continue;
                }
                if id == "expired" || id == "waiting" {
                    assert_eq!(msg["result"]["outcome"]["outcome"], "cancelled");
                    continue;
                }
                if id == "url" {
                    for key in ["unknown", "url-1", "url-1"] {
                        send(
                            json!({"jsonrpc":"2.0","method":"elicitation/complete","params":{"elicitationId":key}}),
                        );
                    }
                    assert!(msg["result"]["content"].is_null());
                    chunk(
                        session,
                        "agent_message_chunk",
                        msg["result"]["action"].as_str().unwrap(),
                    );
                    respond(&pending.take().unwrap(), json!({"stopReason":"end_turn"}));
                    continue;
                }
                if id == "form" {
                    let action = msg["result"]["action"].as_str().unwrap();
                    if action == "accept" {
                        assert_eq!(msg["result"]["content"], json!({"language":"ja"}));
                    } else {
                        assert!(msg["result"]["content"].is_null());
                    }
                    chunk(session, "agent_message_chunk", action);
                    respond(&pending.take().unwrap(), json!({"stopReason":"end_turn"}));
                    continue;
                }
                assert_eq!(id, "allow");
                if mode == "policy" || mode == "review-ended" {
                    let outcome = &msg["result"]["outcome"];
                    let value = match outcome["outcome"].as_str().unwrap() {
                        "cancelled" => "cancelled",
                        "selected" => outcome["optionId"].as_str().unwrap(),
                        _ => panic!("unexpected outcome"),
                    };
                    chunk(session, "agent_message_chunk", value);
                    respond(&pending.take().unwrap(), json!({"stopReason":"end_turn"}));
                    continue;
                }
                if mode == "review-cancel" {
                    assert_eq!(msg["result"]["outcome"]["outcome"], "cancelled");
                    continue;
                }
                assert_eq!(msg["result"]["outcome"]["outcome"], "cancelled");
                respond(&pending.take().unwrap(), json!({"stopReason":"refusal"}));
            }
            other => panic!("unexpected {other}"),
        }
    }
    writeln!(log, "eof").unwrap();
    if mode == "linger" {
        std::thread::sleep(std::time::Duration::from_secs(15));
    }
}
