//! Offline protocol peers for registry integration tests.
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};

const ID: &str = "12345678-1234-4321-8321-123456789012";
fn send(msg: Value) {
    let mut out = io::stdout().lock();
    writeln!(out, "{msg}").unwrap();
    out.flush().unwrap();
}
fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let mut pending = Value::Null;
    for line in io::stdin().lock().lines() {
        let msg: Value = serde_json::from_str(&line.unwrap()).unwrap();
        match args.first().map(String::as_str) {
            Some("--mode") => {
                if args[2] == "--tools" {
                    assert_eq!(
                        &args[3..],
                        ["read,grep", "--no-extensions", "--no-mcp", "--no-approve"]
                    );
                    pi(&msg);
                    continue;
                }
                assert_eq!(
                    &args[..6],
                    [
                        "--mode",
                        "rpc",
                        "--no-tools",
                        "--no-extensions",
                        "--no-mcp",
                        "--no-approve"
                    ]
                );
                if args.len() > 6 {
                    assert_eq!(args[6], "--session");
                }
                pi(&msg);
            }
            Some("--print") => {
                assert!(
                    args.windows(2)
                        .any(|a| a == ["--tools", ""] || a == ["--tools", "Read"])
                );
                assert!(
                    args.windows(2)
                        .any(|a| a == ["--input-format", "stream-json"])
                );
                if std::path::Path::new("expect-fork").exists() {
                    let parent = std::fs::read_to_string("expect-fork").unwrap();
                    assert!(args.windows(2).any(|p| p == ["--resume", &parent]));
                    assert!(args.iter().any(|s| s == "--fork-session"));
                    assert_eq!(args[args.len() - 2], "--session-id");
                    assert_ne!(args.last().unwrap(), &parent);
                    if std::path::Path::new("wrong-branch").exists() {
                        send(json!({"type":"system","session_id":parent}));
                        continue;
                    }
                }
                claude(&msg, args.last().unwrap());
            }
            _ => acp(&msg, &mut pending),
        }
    }
}
fn options(model: &str) -> Value {
    json!([{"id":"llm","name":"Model","type":"select","category":"model","currentValue":model,"options":[{"value":"a","name":"A"},{"value":"b","name":"B"}]}])
}
fn host_call(index: usize) {
    let (method, mut params) = match index {
        0 => ("fs/read_text_file", json!({"path":"/virtual"})),
        1 => (
            "fs/write_text_file",
            json!({"path":"/virtual","content":"value"}),
        ),
        2 => ("terminal/create", json!({"command":"virtual"})),
        3 => ("terminal/output", json!({"terminalId":"owned"})),
        4 => ("terminal/kill", json!({"terminalId":"owned"})),
        5 => ("terminal/wait_for_exit", json!({"terminalId":"owned"})),
        6 => ("terminal/release", json!({"terminalId":"owned"})),
        _ => panic!(),
    };
    params["sessionId"] = json!(ID);
    send(json!({"jsonrpc":"2.0","id":index+401,"method":method,"params":params}));
}
fn acp(msg: &Value, pending: &mut Value) {
    if msg.get("method").is_none() {
        if let Some(id @ 394..=397) = msg["id"].as_u64() {
            match id {
                394 => assert_eq!(msg["result"]["outcome"]["outcome"], "accepted"),
                395 => assert_eq!(msg["result"]["outcome"]["outcome"], "cancelled"),
                396 => assert_eq!(msg["error"]["code"], -32602),
                397 => assert_eq!(msg["error"]["code"], -32601),
                _ => unreachable!(),
            }
            return send(json!({"jsonrpc":"2.0","id":pending,"result":{"stopReason":"end_turn"}}));
        }
        if msg["id"] == 399 {
            assert_eq!(
                msg["result"]["outcome"],
                json!({"outcome":"answered","answers":[{"questionId":"q","selectedOptionIds":["a","b"]}]})
            );
            return send(json!({"jsonrpc":"2.0","id":pending,"result":{"stopReason":"end_turn"}}));
        }
        let index = msg["id"].as_u64().unwrap() as usize - 401;
        assert!(msg["result"].is_object(), "{msg}");
        match index {
            0 => assert_eq!(msg["result"]["content"], "in-memory"),
            2 => assert_eq!(msg["result"]["terminalId"], "owned"),
            3 => assert_eq!(msg["result"]["output"], "mock"),
            6 => {
                return send(
                    json!({"jsonrpc":"2.0","id":pending,"result":{"stopReason":"end_turn"}}),
                );
            }
            _ => {}
        }
        return host_call(index + 1);
    }
    let id = &msg["id"];
    let result = match msg["method"].as_str().unwrap() {
        "initialize" => {
            *pending = msg["params"]["clientCapabilities"].clone();
            json!({"protocolVersion":1,"authMethods":[{"id":"local","name":"Local"}],"agentCapabilities":{"loadSession":true,
        "auth":{"status":{},"logout":{}},"quota":{},"providers":{},"sessionCapabilities":{"fork":{},"status":{},"title":{},"options":{},"archive":{},"close":{},"list":{}}}})
        }
        "session/list" if msg["params"]["cursor"] == "page2" => json!({"sessions":[]}),
        "session/list" => {
            json!({"sessions":[{"sessionId":"persisted","cwd":msg["params"]["cwd"],"title":"saved","_meta":{"kept":true}}],"nextCursor":"page2"})
        }
        "authenticate" => {
            assert_eq!(msg["params"]["methodId"], "local");
            json!({})
        }
        "providers/list" => {
            json!({"providers":[{"providerId":"main","supported":["openai"],"required":true}]})
        }
        "providers/set" => {
            assert_eq!(msg["params"]["providerId"], "main");
            assert_eq!(msg["params"]["baseUrl"], "http://127.0.0.1:1");
            pending["configured"] = json!(true);
            json!({})
        }
        "session/fork" => {
            if msg["params"]["cursorId"] != "live" {
                return send(
                    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"no tip fork"}}),
                );
            }
            json!({"sessionId":"branch"})
        }
        "session/rewind" => {
            if msg["params"]["cursorId"] == "live" {
                send(
                    json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":ID,"update":{"sessionUpdate":"session_rewound","cursorId":"live"}}}),
                );
            }
            json!({})
        }
        "auth/status" => json!({"state":"authenticated","_meta":msg["params"]["_meta"]}),
        "logout" => json!({}),
        "session/unarchive" => json!({"_meta":msg["params"]["_meta"]}),
        "quota/status" => json!({"pools":[],"_meta":msg["params"]["_meta"]}),
        "session/options" => json!({"configOptions":options("a")}),
        "session/status" => json!({"status":"open"}),
        "session/set_title" => json!({"title":msg["params"]["title"]}),
        "session/set_config_option" => {
            assert_eq!(msg["params"]["configId"], "llm");
            json!({"configOptions":options("b")})
        }
        "session/new" => {
            let expected = std::path::Path::new(msg["params"]["cwd"].as_str().unwrap())
                .join("services")
                .exists();
            assert_eq!(pending["terminal"] == true, expected);
            assert_eq!(pending["fs"]["readTextFile"] == true, expected);
            assert_eq!(pending["fs"]["writeTextFile"] == true, expected);
            let index = pending["opened"].as_u64().unwrap_or(0) + 1;
            pending["opened"] = json!(index);
            json!({"sessionId":if index==1{ID}else{"other"},"configOptions":options("a"),"_meta":msg["params"]["_meta"]})
        }
        "session/close" => json!({"_meta":msg["params"]["_meta"]}),
        "session/cancel" => {
            assert_eq!(msg["params"]["sessionId"], ID);
            return send(
                json!({"jsonrpc":"2.0","id":pending["holding"],"result":{"stopReason":"cancelled"}}),
            );
        }
        "session/load" => {
            assert_eq!(msg["params"]["sessionId"], ID);
            json!({"_meta":msg["params"]["_meta"]})
        }
        "session/prompt" => {
            let text = &msg["params"]["prompt"][0]["text"];
            if text == "hold" {
                pending["holding"] = id.clone();
                return send(
                    json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":msg["params"]["sessionId"],"update":{"sessionUpdate":"agent_message_chunk","content":msg["params"]["prompt"][0]}}}),
                );
            }
            if let Some(command) = text.as_str().and_then(|s| s.strip_prefix("cursor-plan-")) {
                *pending = id.clone();
                let (request_id, plan) = match command {
                    "yes" => (394, json!("proceed")),
                    "no" => (395, json!("stop")),
                    "bad" => (396, json!(false)),
                    "foreign" => (397, json!("proceed")),
                    _ => unreachable!(),
                };
                return send(
                    json!({"jsonrpc":"2.0","method":"cursor/create_plan","id":request_id,"params":{"plan":plan}}),
                );
            }
            if text == "patch" {
                for update in [
                    json!({"sessionUpdate":"tool_call","toolCallId":"edit","title":"secret","kind":"edit","rawInput":{"token":"secret"},"content":[
                        {"type":"diff","path":"/private.txt","oldText":"before","newText":"secret"},
                        {"type":"content","content":{"type":"text","text":"private output"}},
                        {"type":"diff","path":"/next.txt","newText":"new"}
                    ]}),
                    json!({"sessionUpdate":"tool_call_update","toolCallId":"edit","status":"in_progress"}),
                    json!({"sessionUpdate":"tool_call_update","toolCallId":"edit","content":[]}),
                ] {
                    send(
                        json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":msg["params"]["sessionId"],"update":update}}),
                    );
                }
            }
            if text == "notice-on" || text == "notice-off" {
                assert_eq!(
                    pending["session"]["notices"].is_object(),
                    text == "notice-on"
                );
                if text == "notice-on" {
                    send(
                        json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":ID,"update":{"sessionUpdate":"notice","title":"warning text","severity":"warning"}}}),
                    );
                }
            }
            if text == "hi" {
                for update in [
                    json!({"sessionUpdate":"tool_call","toolCallId":"action","title":"private","name":"read","kind":"read","status":"in_progress","rawInput":{"private":"secret"}}),
                    json!({"sessionUpdate":"usage_update","used":9,"size":128,"cost":{"amount":0.25,"currency":"USD"}}),
                ] {
                    send(
                        json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":ID,"update":update}}),
                    );
                }
            }
            if text == "auth-push" || text == "clear-quota" {
                let pools = if text == "auth-push" {
                    json!([{"poolId":"main","meters":[]}])
                } else {
                    json!([])
                };
                for _ in 0..2 {
                    send(
                        json!({"jsonrpc":"2.0","method":"auth/status_update","params":{"state":"authenticated"}}),
                    );
                    send(
                        json!({"jsonrpc":"2.0","method":"quota/status_update","params":{"pools":pools}}),
                    );
                }
            }
            if msg["params"]["prompt"][0]["text"] == "question" {
                *pending = id.clone();
                return send(
                    json!({"jsonrpc":"2.0","method":"cursor/ask_question","id":399,"params":{"questions":[{"id":"q","allowMultiple":true,"prompt":"Pick","options":[{"id":"a","label":"A"},{"id":"b","label":"B"}]}]}}),
                );
            }
            if msg["params"]["prompt"][0]["text"] == "compact-markers" {
                for status in ["started", "completed", "started", "failed"] {
                    send(
                        json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":ID,"update":{
                            "sessionUpdate":"agent_message_chunk","_meta":{"opencode/compaction":{"status":status,"error":{"message":"private details"}}},
                            "content":{"type":"text","text":"progress"}
                        }}}),
                    );
                }
            }
            if msg["params"]["prompt"][0]["text"] == "child" {
                assert_eq!(pending["_meta"]["opencode/child-session-updates"], true);
                send(
                    json!({"jsonrpc":"2.0","method":"opencode/session/child_update","params":{"rootSessionId":ID,"childSessionId":"worker","type":"status","status":"running"}}),
                );
                send(
                    json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":ID,"update":{"sessionUpdate":"agent_message_chunk","_meta":{"opencode/retry":{"attempt":1}},"content":{"type":"text","text":"retrying"}}}}),
                );
            }
            if msg["params"]["prompt"][0]["text"] == "positions" {
                assert_eq!(pending["configured"], true);
                for key in ["live", "no-ack", "removed"] {
                    send(
                        json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":ID,"update":{
                            "sessionUpdate":"cursor_update","cursorId":key,"capabilities":{"rewind":{},"fork":{}},
                            "anchor":{"type":"user_message","messageId":"m1","position":"before"}
                        }}}),
                    );
                }
                send(
                    json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":ID,"update":{"sessionUpdate":"cursor_update","cursorId":"removed","capabilities":null}}}),
                );
            }
            if msg["params"]["prompt"][0]["text"] == "host-calls" {
                *pending = id.clone();
                return host_call(0);
            }
            send(
                json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":msg["params"]["sessionId"],"update":{
                "sessionUpdate":"agent_message_chunk","messageId":"answer","content":msg["params"]["prompt"][0]}}}),
            );
            if text == "hi" {
                json!({"stopReason":"end_turn","usage":{"totalTokens":100,"inputTokens":80,"outputTokens":20,"cachedReadTokens":30},"_meta":{"scope":"turn"}})
            } else {
                json!({"stopReason":"end_turn","_meta":{"scope":"turn"}})
            }
        }
        _ => return,
    };
    send(json!({"jsonrpc":"2.0","id":id,"result":result}));
    if msg["method"] == "session/new"
        && std::path::Path::new(msg["params"]["cwd"].as_str().unwrap())
            .join("initial-commands")
            .exists()
    {
        for update in [
            json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"old"}}),
            json!({"sessionUpdate":"config_option_update","configOptions":options("b")}),
            json!({"sessionUpdate":"usage_update","used":7,"size":100}),
            json!({"sessionUpdate":"available_commands_update","availableCommands":[{"name":"compact","description":"Compact"}]}),
        ] {
            send(
                json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":ID,"update":update}}),
            );
        }
    }
}
fn pi(msg: &Value) {
    let id = &msg["id"];
    if msg["type"] == "get_state" {
        let mut session = ID.to_owned();
        if std::path::Path::new("group").exists() {
            let args: Vec<_> = std::env::args().collect();
            session = if args.iter().any(|s| s == "--session") {
                args.last().unwrap().clone()
            } else {
                format!("12345678-1234-4321-8321-{:012}", std::process::id())
            };
        }
        return send(
            json!({"type":"response","command":"get_state","id":id,"success":true,"data":{"sessionId":session}}),
        );
    }
    if msg["type"] != "prompt" {
        let data = match msg["type"].as_str().unwrap() {
            "get_available_models" if std::path::Path::new("new-model").exists() => {
                json!({"models":[{"id":"c","provider":"org"}]})
            }
            "get_available_models" => json!({"models":[{"id":"b","provider":"org"}]}),
            "set_model" => json!({"provider":msg["provider"],"id":msg["modelId"]}),
            "get_commands" => json!({"commands":[{"name":"fixture"}]}),
            "set_thinking_level" => {
                assert_eq!(msg["level"], "high");
                json!({})
            }
            "compact" => match msg.get("customInstructions") {
                None => json!({}),
                Some(text) if text == "preserve tests" => json!({"summary":"kept tests"}),
                Some(text) if text == "fail" => {
                    return send(
                        json!({"type":"response","id":id,"command":"compact","success":false,"error":"sensitive"}),
                    );
                }
                _ => panic!("unexpected compaction instructions"),
            },
            "steer" => {
                if msg["message"] == "image" {
                    assert_eq!(
                        msg["images"],
                        json!([{"type":"image","mimeType":"image/png","data":"eA=="}])
                    );
                } else {
                    assert_eq!(msg["message"], "append");
                }
                send(json!({"type":"agent_settled","aborted":false}));
                json!({})
            }
            "abort" => {
                if std::path::Path::new("confirm").exists() {
                    send(json!({"type":"agent_settled","aborted":true}));
                }
                json!({})
            }
            _ => panic!(),
        };
        return send(
            json!({"type":"response","id":id,"command":msg["type"],"success":true,"data":data}),
        );
    }
    let text = &msg["message"];
    if text == "image" {
        assert_eq!(
            msg["images"][0],
            json!({"type":"image","data":"eA==","mimeType":"image/png"})
        );
    }
    assert_eq!(msg["type"], "prompt");
    let ack = if text == "wrong" {
        json!("invalid")
    } else {
        id.clone()
    };
    send(
        json!({"type":"response","id":ack,"command":"prompt","success":true,"data":{"disposition":"started"}}),
    );
    if text == "stall" {
        return;
    }
    send(
        json!({"type":"message_update","assistantMessageEvent":{"type":"thinking_delta","delta":"private"}}),
    );
    send(json!({"type":"agent_end"}));
    send(
        json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":text}}),
    );
    if text == "hold" {
        return;
    }
    send(
        json!({"type":"tool_execution_start","toolCallId":"t","toolName":"read","args":{"private":"secret"}}),
    );
    if text == "activity" {
        send(
            json!({"type":"tool_execution_update","toolCallId":"t","toolName":"read",
            "partialResult":{"text":"secret"},"args":{"token":"secret"}}),
        );
    }
    send(
        json!({"type":"tool_execution_end","toolCallId":"t","toolName":"read","isError":text=="activity","result":{"details":{"diff":"private diff"}}}),
    );
    send(
        json!({"type":"message_end","message":{"role":"assistant","usage":{"input":4,"output":2,"cacheRead":3},"stopReason":"length"}}),
    );
    send(json!({"type":"agent_settled","aborted":false}));
}
fn claude(msg: &Value, id: &str) {
    match msg["type"].as_str().unwrap() {
        "control_request" => {
            let subtype = &msg["request"]["subtype"];
            if subtype == "mcp_set_servers" || subtype == "mcp_status" {
                let mode = std::fs::read_to_string("mcp-mode").unwrap_or_default();
                let reply = if subtype == "mcp_set_servers" {
                    assert!(!std::env::args().any(|arg| arg.contains("fixture-secret")));
                    assert_eq!(
                        msg["request"]["servers"]["math"],
                        json!({
                            "type":"http","url":"https://example.test/mcp",
                            "headers":{"Authorization":"fixture-secret"}
                        })
                    );
                    let errors = if mode == "failed" {
                        json!({"math":"fixture-secret"})
                    } else {
                        json!({})
                    };
                    json!({"added":["math"],"removed":[],"errors":errors})
                } else {
                    let status = if mode == "login" {
                        "needs-auth"
                    } else {
                        "connected"
                    };
                    let tool = if mode == "missing" { "subtract" } else { "add" };
                    json!({"mcpServers":[{"name":"math","status":status,"tools":[{"name":tool}]}]})
                };
                return send(json!({"type":"control_response","response":{
                    "request_id":msg["request_id"],"subtype":"success","response":reply
                }}));
            }
            if msg["request"]["subtype"] == "rewind_files" {
                assert_eq!(
                    msg["request"]["user_message_id"],
                    std::fs::read_to_string("checkpoint").unwrap()
                );
                let data = if msg["request"]["dry_run"].as_bool().unwrap() {
                    json!({"canRewind":true,"filesChanged":["demo.txt"],"insertions":2,"deletions":1})
                } else {
                    std::fs::write("applied", "").unwrap();
                    json!({"canRewind":true,"skippedLinks":1})
                };
                return send(
                    json!({"type":"control_response","response":{"request_id":msg["request_id"],"subtype":"success","response":data}}),
                );
            }
            if msg["request"]["subtype"] == "interrupt" {
                if let Ok(reason) = std::fs::read_to_string("terminal-reason") {
                    if reason != "missing-ack" {
                        send(
                            json!({"type":"control_response","response":{"request_id":msg["request_id"],"subtype":"success"}}),
                        );
                    }
                    let (subtype, is_error, reason) = match reason.as_str() {
                        "completed" => ("success", false, "completed"),
                        "missing-ack" => ("error_during_execution", true, "aborted_streaming"),
                        other => ("error_during_execution", true, other),
                    };
                    return send(json!({"type":"result","session_id":id,"subtype":subtype,
                        "is_error":is_error,"terminal_reason":reason}));
                }
                send(json!({"type":"result","session_id":id,"subtype":"interrupted"}));
                return send(
                    json!({"type":"control_response","response":{"request_id":msg["request_id"],"subtype":"success"}}),
                );
            }
            assert!(matches!(
                msg["request"]["subtype"].as_str(),
                Some("initialize" | "set_model" | "set_max_thinking_tokens")
            ));
            let command = if std::path::Path::new("allow-compact").exists() {
                "compact"
            } else {
                "fixture"
            };
            if std::path::Path::new("unknown-catalog").exists() {
                return send(
                    json!({"type":"control_response","response":{"request_id":msg["request_id"],"subtype":"success","response":{"models":[{}],"commands":[{}]}}}),
                );
            }
            if std::path::Path::new("missing-commands").exists() {
                return send(
                    json!({"type":"control_response","response":{"request_id":msg["request_id"],"subtype":"success","response":{"models":[]}}}),
                );
            }
            send(
                json!({"type":"control_response","response":{"request_id":msg["request_id"],"subtype":"success","response":{"models":[{"value":"b"}],"commands":[{"name":command}]}}}),
            );
        }
        "user" => {
            assert_eq!(msg["session_id"], id);
            let text = &msg["message"]["content"][0]["text"];
            if text == "checkpoint" || text == "unconfirmed" {
                assert_eq!(
                    std::env::var("CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING").unwrap(),
                    "1"
                );
                let key = msg["uuid"].as_str().unwrap();
                std::fs::write("checkpoint", key).unwrap();
                send(
                    json!({"type":"result","session_id":id,"subtype":"success","user_message_uuid":if text=="checkpoint"{key}else{ID}}),
                );
                return send(
                    json!({"type":"command_lifecycle","state":"completed","command_uuid":key,"session_id":id}),
                );
            }
            if std::path::Path::new("allow-compact").exists() {
                assert!(matches!(
                    text.as_str(),
                    Some("/compact" | "/compact preserve tests" | "/compact refuse")
                ));
                send(json!({"type":"system","session_id":id,"status":"compacting"}));
                if text == "/compact refuse" {
                    return send(
                        json!({"type":"result","session_id":id,"subtype":"success","stop_reason":"refusal"}),
                    );
                }
                send(json!({"type":"system","session_id":id,"subtype":"compact_boundary"}));
                return send(json!({"type":"result","session_id":id,"subtype":"success"}));
            }
            if text == "hold" {
                return send(
                    json!({"type":"stream_event","session_id":id,"event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"hold"}}}),
                );
            }
            if text == "image" {
                assert_eq!(
                    msg["message"]["content"][1]["source"],
                    json!({"type":"base64","media_type":"image/png","data":"eA=="})
                );
            }
            if text == "wrong" {
                return send(json!({"type":"result","session_id":"wrong","subtype":"success"}));
            }
            if text == "rescinded" {
                send(
                    json!({"type":"control_request","request_id":"expired","request":{"subtype":"can_use_tool","tool_name":"Read","input":{"file_path":"/virtual"}}}),
                );
                send(json!({"type":"control_cancel_request","request_id":"expired"}));
                return send(
                    json!({"type":"result","session_id":id,"subtype":"success","result":"withdrawn"}),
                );
            }
            if let Some(task) = text.as_str().and_then(|s| s.strip_prefix("task-")) {
                send(
                    json!({"type":"system","session_id":id,"subtype":"task_notification",
                    "task_id":task,"status":"completed","summary":"secret"}),
                );
                return send(json!({"type":"result","session_id":id,"subtype":"success"}));
            }
            if matches!(text.as_str(), Some("tasks" | "hold-tasks")) {
                for event in [
                    json!({"subtype":"task_started","run_id":"001","tool_use_id":"old"}),
                    json!({"subtype":"task_started","run_id":"002","task_type":"local_agent","parent_task_id":"parent","tool_use_id":"tool","prompt":"secret"}),
                    json!({"subtype":"task_progress","run_id":"002","summary":"secret"}),
                    json!({"subtype":"task_updated","run_id":"002","patch":{"status":"running","is_backgrounded":true,"description":"secret"}}),
                    json!({"subtype":"task_notification","run_id":"001","status":"failed"}),
                    json!({"subtype":"task_notification","status":"stopped"}),
                ] {
                    let mut msg = event;
                    msg["type"] = json!("system");
                    msg["task_id"] = json!("same-task");
                    msg["session_id"] = json!(id);
                    send(msg);
                }
                if text == "hold-tasks" {
                    return send(
                        json!({"type":"stream_event","session_id":id,"event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"hold"}}}),
                    );
                }
                send(json!({"type":"result","session_id":id,"subtype":"success","result":"done"}));
                return send(
                    json!({"type":"system","session_id":id,"subtype":"task_notification","run_id":"002","status":"completed","task_id":"same-task","output_file":"secret"}),
                );
            }
            if text == "activity" {
                send(
                    json!({"type":"system","session_id":id,"subtype":"api_retry","attempt":1,"error":"secret"}),
                );
                for _ in 0..2 {
                    send(
                        json!({"type":"system","session_id":id,"subtype":"commands_changed",
                        "commands":[{"name":"compact","description":"secret"}]}),
                    );
                }
                send(
                    json!({"type":"assistant","session_id":id,"uuid":"u1","message":{"id":"m1","content":[{"type":"thinking","thinking":"hidden"},{"type":"tool_use","id":"t","name":"Read","input":{"secret":true}}]}}),
                );
                for parent in [json!("other"), Value::Null] {
                    send(
                        json!({"type":"tool_progress","session_id":id,"tool_use_id":"t","tool_name":"Read","parent_tool_use_id":parent,"elapsed_time_seconds":1}),
                    );
                }
                send(
                    json!({"type":"user","session_id":id,"tool_use_result":{"structuredPatch":["private diff"]},"message":{"content":[{"type":"tool_result","tool_use_id":"t","is_error":true,"content":"secret"}]}}),
                );
                return send(
                    json!({"type":"result","session_id":id,"subtype":"success","result":"activity"}),
                );
            }
            if text == "clear-commands" {
                send(
                    json!({"type":"system","session_id":id,"subtype":"commands_changed","commands":[]}),
                );
                return send(json!({"type":"result","session_id":id,"subtype":"success"}));
            }
            if text == "read" {
                return send(
                    json!({"type":"control_request","request_id":"check","request":{"subtype":"can_use_tool","tool_name":"Read","input":{"file_path":"/virtual"}}}),
                );
            }
            send(
                json!({"type":"control_request","request_id":"approval","request":{"subtype":"can_use_tool"}}),
            );
            send(
                json!({"type":"stream_event","session_id":id,"parent_tool_use_id":"sub","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"hidden"}}}),
            );
            if text != "fallback" {
                send(
                    json!({"type":"stream_event","session_id":id,"event":{"type":"content_block_delta","delta":{"type":"text_delta","text":text}}}),
                );
            }
            send(
                json!({"type":"assistant","session_id":id,"message":{"content":[{"type":"text","text":text}]}}),
            );
        }
        "control_response" => {
            assert_ne!(msg["response"]["request_id"], "expired");
            if msg["response"]["request_id"] == "check" {
                assert_eq!(
                    msg["response"]["response"],
                    json!({"behavior":"allow","updatedInput":{"file_path":"/virtual"}})
                );
                return send(
                    json!({"type":"result","session_id":id,"subtype":"success","result":"approved"}),
                );
            }
            assert_eq!(msg["response"]["response"]["behavior"], "deny");
            send(
                json!({"type":"assistant","session_id":id,"message":{"content":[{"type":"tool_use","name":"Read","id":"t","input":{"private":"secret"}}]}}),
            );
            send(
                json!({"type":"user","session_id":id,"message":{"content":[{"type":"tool_result","tool_use_id":"t"}]}}),
            );
            send(
                json!({"type":"result","session_id":id,"subtype":"success","result":"duplicate","total_cost_usd":0.125,"stop_reason":"max_tokens","usage":{"input_tokens":4,"output_tokens":2,"cache_read_input_tokens":3}}),
            );
        }
        _ => panic!(),
    }
}
