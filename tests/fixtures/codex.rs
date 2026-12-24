//! Scripted local peer. Fails on unexpected operations, including thread deletion.
mod codex_ext;
mod codex_group;
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufRead, Write},
    time::Duration,
};

fn send(v: Value) {
    let mut out = io::stdout().lock();
    writeln!(out, "{v}").unwrap();
    out.flush().unwrap();
}
fn ok(id: &Value, result: Value) {
    send(json!({"id":id,"result":result}));
}
fn end(turn: &str, status: &str) {
    send(
        json!({"method":"turn/completed","params":{"threadId":"saved","turn":{"id":turn,"status":status}}}),
    );
}
fn delta(thread: &str, turn: &str, text: &str) {
    send(
        json!({"method":"item/agentMessage/delta","params":{"threadId":thread,"turnId":turn,"itemId":"i","delta":text}}),
    );
}
fn main() {
    assert_eq!(
        std::env::args().skip(1).collect::<Vec<_>>(),
        ["app-server", "--listen", "stdio://"]
    );
    let lock = File::create("alive").unwrap();
    lock.try_lock().unwrap();
    let mode = fs::read_to_string("mode").unwrap();
    if let Ok(value) = std::env::var("FORGE_TEST_CHILD_MARKER") {
        fs::write("child-marker", value).unwrap();
    }
    let mut log = OpenOptions::new()
        .append(true)
        .create(true)
        .open("log")
        .unwrap();
    let mut n = 0;
    let mut turn = String::new();
    let mut shared = codex_group::Peer::default();
    for line in io::stdin().lock().lines() {
        let msg: Value = serde_json::from_str(&line.unwrap()).unwrap();
        let id = &msg["id"];
        let p = &msg["params"];
        let method = msg["method"].as_str().unwrap_or("reply");
        writeln!(log, "{method}").unwrap();
        if mode == "group" && !matches!(method, "initialize" | "initialized") {
            shared.handle(method, id, p, &msg);
            continue;
        }
        match method {
            "initialize" => {
                assert!(p["clientInfo"]["name"].is_string());
                assert_eq!(
                    p["capabilities"]["experimentalApi"] == true,
                    matches!(mode.as_str(), "plan" | "queue")
                );
                if mode == "stall" {
                    std::thread::sleep(Duration::from_secs(20));
                }
                ok(id, json!({"userAgent":"codex-test"}));
            }
            "initialized" => assert!(id.is_null()),
            "skills/list" => {
                assert_eq!(p["forceReload"], true);
                assert_eq!(p["cwds"].as_array().unwrap().len(), 1);
                let cwd = if mode == "foreign-skills" {
                    json!("/other")
                } else {
                    p["cwds"][0].clone()
                };
                send(json!({"method":"skills/changed","params":{}}));
                ok(
                    id,
                    json!({"data":[{"cwd":cwd,"skills":[{"name":"review","scope":"repo","path":"/fixture/SKILL.md","description":"Review","enabled":true}],"errors":[{"message":"private"}]}]}),
                );
            }
            "thread/queue/list" => {
                assert_eq!(mode, "queue");
                assert_eq!(p["threadId"], "saved");
                assert_eq!(p["limit"], 2);
                ok(
                    id,
                    json!({"data":[{"id":"q","clientUserMessageId":"m","input":[{"text":"private"}]}],"nextCursor":"page2"}),
                );
            }
            "thread/queue/delete" => {
                assert_eq!(*p, json!({"threadId":"saved","queuedSubmissionId":"q"}));
                ok(id, json!({"deleted":false}));
            }
            "account/read" => {
                assert_eq!(p, &json!({"refreshToken":false}));
                let account = if mode == "signed-out" {
                    Value::Null
                } else {
                    json!({"type":"chatgpt","email":"sensitive","planType":"pro"})
                };
                if mode == "catalog" {
                    send(json!({"method":"account/updated","params":{"email":"sensitive"}}));
                }
                ok(
                    id,
                    json!({"account":account,"requiresOpenaiAuth":true,"userId":"sensitive"}),
                );
            }
            "account/rateLimits/read" => {
                assert_eq!(p, &json!({"threadId":"saved"}));
                if mode == "quota-mapping" {
                    ok(
                        id,
                        json!({"rateLimits":{"primary":{"usedPercent":20}},"rateLimitsByLimitId":{
                            "api":{"limitId":"api","primary":{"usedPercent":123,"windowDurationMins":300,"resetsAt":1700000000},"secondary":{"usedPercent":0}},
                            "other":{"limitId":"other","spendControlReached":true}
                        }}),
                    );
                } else if mode == "compat-quota" {
                    ok(id, json!({"rateLimits":{"primary":{"usedPercent":7}}}));
                } else if mode == "bad-quota" {
                    ok(id, json!({"rateLimits":{"primary":{}}}));
                } else {
                    ok(
                        id,
                        json!({"rateLimits":{"primary":{"usedPercent":39,"windowDurationMins":300}},"rateLimitsByLimitId":{"extra":{"limitId":"extra","primary":null}}}),
                    );
                }
            }
            "thread/unarchive" => {
                assert_eq!(p, &json!({"threadId":"second"}));
                let mut cwd = std::env::current_dir().unwrap();
                if mode == "unarchive-wrong-cwd" {
                    cwd.push("other");
                }
                let tid = if mode == "unarchive-wrong-id" {
                    "other"
                } else {
                    "second"
                };
                ok(id, json!({"thread":{"id":tid,"cwd":cwd}}));
            }
            "thread/list" => {
                if mode.starts_with("unarchive") {
                    assert_eq!(p["archived"], true);
                }
                assert_eq!(p["cwd"], json!(std::env::current_dir().unwrap()));
                let first = p["cursor"].is_null();
                ok(
                    id,
                    json!({"data":[{"cwd":p["cwd"],"id":if first{"first"}else{"second"}}],"nextCursor":first.then_some("next")}),
                );
            }
            "thread/fork" => {
                assert_eq!(p["threadId"], "saved");
                assert_eq!(p["lastTurnId"], "t1");
                assert!(p.get("beforeTurnId").is_none());
                assert_eq!(p["sandbox"], "read-only");
                ok(
                    id,
                    json!({"thread":{"id":"branch","forkedFromId":if mode=="wrong-parent"{"bad"}else{"saved"},"cwd":p["cwd"]},"model":p["model"],"sandbox":{"type":"readOnly"},"approvalPolicy":p["approvalPolicy"]}),
                );
            }
            "thread/delete" if std::path::Path::new("referenced").exists() => {
                send(json!({"id":id,"error":{"code":-32600,"message":"referenced parent"}}))
            }
            "thread/unsubscribe" if mode == "ephemeral" => {
                assert_eq!(p["threadId"], "saved");
                ok(id, json!({"status": "unsubscribed"}));
            }
            "thread/unsubscribe" | "thread/archive" | "thread/delete" if mode == "life" => {
                assert_eq!(p["threadId"], "saved");
                ok(
                    id,
                    if method == "thread/unsubscribe" {
                        json!({"status":"unsubscribed"})
                    } else {
                        json!({})
                    },
                );
            }
            "thread/compact/start" => {
                assert_eq!(p["threadId"], "saved");
                if mode != "early-compact" {
                    ok(id, json!({}));
                }
                if mode == "stalled-compact" {
                    continue;
                }
                send(
                    json!({"method":"turn/started","params":{"threadId":"saved","turn":{"id":"compact"}}}),
                );
                end("other", "completed");
                let item_turn = if mode == "no-item" {
                    "other"
                } else {
                    "compact"
                };
                send(
                    json!({"method":"item/completed","params":{"threadId":"saved","turnId":item_turn,"item":{"type":"contextCompaction","id":"item"}}}),
                );
                end(
                    "compact",
                    if mode == "bad-compact" {
                        "failed"
                    } else {
                        "completed"
                    },
                );
                if mode == "early-compact" {
                    ok(id, json!({}));
                }
            }
            "turn/steer" => {
                assert_eq!(p["expectedTurnId"], turn);
                assert_eq!(p["threadId"], "saved");
                if mode == "steer-media" {
                    assert_eq!(
                        p["input"],
                        json!([
                            {"type":"text","text":"clarify"},
                            {"type":"image","url":"data:image/png;base64,eA=="},
                            {"type":"audio","url":"data:audio/wav;base64,UklGRg=="}
                        ])
                    );
                } else {
                    assert_eq!(p["input"], json!([{"type":"text","text":"clarify"}]));
                }
                delta("saved", &turn, "continued");
                if mode == "late-steer" {
                    end(&turn, "completed");
                }
                if mode == "steer-rejected" {
                    send(json!({"id":id,"error":{"code":-32602,"message":"closed"}}));
                } else if mode == "cancel-steer" {
                    fs::write("steer-id", id.to_string()).unwrap();
                    continue;
                } else {
                    ok(
                        id,
                        json!({"turnId":if mode=="wrong-steer"{"other"}else{turn.as_str()}}),
                    );
                }
                if mode != "late-steer" {
                    end(&turn, "completed");
                }
            }
            "thread/start" | "thread/resume" => {
                if method == "thread/start" {
                    assert_eq!(p["ephemeral"], mode == "ephemeral");
                    if mode != "ephemeral" {
                        fs::write("saved", "thread").unwrap();
                    }
                } else {
                    assert_eq!(p["excludeTurns"], true);
                    assert!(p.get("ephemeral").is_none());
                    if p["threadId"] == "missing" {
                        send(
                            json!({"id":id,"error":{"code":-32600,"message":"sensitive details"}}),
                        );
                        continue;
                    }
                }
                if mode == "configured" {
                    assert_eq!(p["model"], "fixture-model");
                    assert_eq!(p["sandbox"], "workspace-write");
                    assert_eq!(p["approvalPolicy"], "never");
                    assert_eq!(
                        p["config"]["mcp_servers"]["math"],
                        json!({"command":"calc","env":{"LANG":"ja"},"args":["--stdio"],"tools":{"add":{"approval_mode":"approve"}}})
                    );
                    assert_eq!(
                        p["config"]["mcp_servers"]["docs"],
                        json!({"url":"https://example.test/mcp","http_headers":{"X-Test":"ok"}})
                    );
                } else if matches!(mode.as_str(), "desk-read" | "desk-write" | "desk-ignore") {
                    let expected = if mode == "desk-write" {
                        "workspace-write"
                    } else {
                        "read-only"
                    };
                    assert_eq!(p["sandbox"], expected);
                    assert_eq!(p["approvalPolicy"], "never");
                } else {
                    assert_eq!(p["sandbox"], "read-only");
                    assert_eq!(p["approvalPolicy"], "on-request");
                }
                let sandbox = match mode.as_str() {
                    "mismatch" => "dangerFullAccess",
                    "configured" | "desk-write" => "workspaceWrite",
                    _ => "readOnly",
                };
                let model = if mode == "desk-read" && p["model"] == "big" {
                    "big"
                } else {
                    "fixture-model"
                };
                let thread = if mode == "windows-headless" {
                    #[cfg(windows)]
                    {
                        use windows::Win32::{
                            System::Console::GetConsoleWindow,
                            UI::WindowsAndMessaging::IsWindowVisible,
                        };
                        // SAFETY: only query our own console. No handle is retained or closed.
                        let visible = unsafe {
                            let window = GetConsoleWindow();
                            !window.is_invalid() && IsWindowVisible(window).as_bool()
                        };
                        assert!(!visible, "App Server has a visible console");
                    }
                    let cwd = p["cwd"].as_str().unwrap().strip_prefix(r"\\?\").unwrap();
                    json!({"id":"saved","cwd":cwd})
                } else {
                    json!({"id":"saved"})
                };
                ok(
                    id,
                    json!({"thread":thread,"model":model,"sandbox":{"type":sandbox},"approvalPolicy":p["approvalPolicy"]}),
                );
            }
            "model/list" if mode == "unlisted" => ok(id, json!({"data":[]})),
            "model/list" if mode == "missing-caps" => {
                ok(id, json!({"data":[{"model":"fixture-model"}]}))
            }
            "model/list" if mode == "no-catalog" => {
                send(json!({"id":id,"error":{"code":-32601,"message":"no catalog"}}))
            }
            "model/list" if matches!(mode.as_str(), "media" | "vision" | "steer-media") => {
                assert_eq!(p["includeHidden"], true);
                if p["cursor"].is_null() {
                    ok(
                        id,
                        json!({"data":[{"model":"different","inputModalities":["text"]}],"nextCursor":"next"}),
                    );
                } else {
                    assert_eq!(p["cursor"], "next");
                    let mut caps = vec!["text", "image"];
                    if mode == "media" || mode == "steer-media" {
                        caps.push("audio");
                    }
                    ok(
                        id,
                        json!({"data":[{"model":"fixture-model","inputModalities":caps}]}),
                    );
                }
            }
            "model/list" if mode == "desk-read" => ok(
                id,
                json!({"data":[
                    {"model":"hidden","hidden":true},
                    {"model":"big","supportedReasoningEfforts":[{"reasoningEffort":"high"}]}
                ]}),
            ),
            "thread/read" if mode.starts_with("legacy-") => {
                assert_eq!(*p, json!({"threadId":"saved","includeTurns":true}));
                let owner = if mode == "legacy-foreign" {
                    "other"
                } else {
                    "saved"
                };
                let turns = json!([
                    {"id":"a","status":"completed","items":[
                        {"type":"userMessage","id":"q","text":"ask"},
                        {"type":"reasoning","id":"hidden","text":"private"},
                        {"type":"agentMessage","id":"r","text":"answer"}
                    ]},
                    {"id":"b","status":"interrupted","items":[{"type":"agentMessage","id":"z","text":"second"}]}
                ]);
                if mode == "legacy-bare" {
                    ok(id, json!({"turns":turns}));
                } else {
                    ok(id, json!({"thread":{"id":owner,"turns":turns}}));
                }
            }
            "thread/read" if mode == "desk-read" => {
                let model = if std::path::Path::new("wrong-selection").exists() {
                    "different"
                } else {
                    "big"
                };
                ok(
                    id,
                    json!({"thread":{"id":"saved","model":model,"reasoningEffort":"high"}}),
                );
            }
            "model/list"
                if mode == "controls" && std::path::Path::new("catalog-error").exists() =>
            {
                if p["cursor"].is_null() {
                    ok(
                        id,
                        json!({"data":[{"model":"partial"}],"nextCursor":"more"}),
                    );
                } else {
                    ok(id, json!({"data":[{}]}));
                }
            }
            "model/list" if mode == "controls" && std::path::Path::new("new-model").exists() => {
                ok(
                    id,
                    json!({"data":[{"model":"fixture-model","inputModalities":["text","image"]}]}),
                );
            }
            "model/list" if mode == "controls" => ok(
                id,
                json!({"data":[
                  {"model":"fixture-model","inputModalities":["text"]},
                  {"model":"big","inputModalities":["text","audio"],"supportedReasoningEfforts":[{"reasoningEffort":"high"}]}
                ]}),
            ),
            "thread/read" if mode == "controls" => ok(
                id,
                json!({"thread":{"id":"saved","model":"big","reasoningEffort":"high"}}),
            ),
            "mcpServerStatus/list" if mode == "health" => {
                assert_eq!(p["serverName"], "math");
                assert_eq!(p["threadId"], "saved");
                let status = if n == 1 { "failed" } else { "connected" };
                ok(
                    id,
                    json!({"data":[{"name":"math","runtimeStatus":status,"tools":{"add":{"name":"add"}}}]}),
                );
            }
            "thread/turns/list" if mode == "boundary" => {
                assert_eq!(p["threadId"], "saved");
                assert_eq!(p["sortDirection"], "desc");
                if std::path::Path::new("ambiguous").exists() {
                    ok(
                        id,
                        json!({"data":[{"id":"t1","status":"completed"},{"id":"t1","status":"failed"}]}),
                    );
                    continue;
                }
                if std::path::Path::new("foreign").exists() {
                    ok(
                        id,
                        json!({"threadId":"other","data":[{"id":"t1","status":"completed"}]}),
                    );
                    continue;
                }
                let (turns, next) = match p["cursor"].as_str() {
                    None if p["limit"] == 1 => (vec!["t3"], Some("middle")),
                    None => (vec!["t3", "t2"], Some("older")),
                    Some("middle") => (vec!["t2"], Some("older")),
                    Some("older") => (vec!["t1"], None),
                    _ => panic!("unexpected cursor"),
                };
                let data = turns
                    .into_iter()
                    .map(|t| json!({"id":t,"status":"completed"}))
                    .collect::<Vec<_>>();
                ok(id, json!({"data":data,"nextCursor":next}));
            }
            "thread/items/list" | "thread/turns/list" => codex_ext::history(method, id, p, &mode),
            "thread/revert" => {
                assert_eq!(p, &json!({"threadId":"saved","beforeTurnId":"t2"}));
                ok(id, json!({"thread":{"id":"saved"}}));
            }
            "turn/start" => {
                assert_eq!(p["threadId"], "saved");
                if mode == "configured" {
                    assert_eq!(p["effort"], "high");
                }
                n += 1;
                turn = format!("t{n}");
                if mode == "steer-media" && p["input"].as_array().unwrap().len() > 1 {
                    assert_eq!(
                        p["input"],
                        json!([{"type":"text","text":"hold"},{"type":"image","url":"data:image/png;base64,eA=="},{"type":"audio","url":"data:audio/wav;base64,UklGRg=="}])
                    );
                }
                if mode == "policy-switch" {
                    assert_eq!(
                        p["approvalPolicy"],
                        if n == 1 { "never" } else { "on-request" }
                    );
                }
                if matches!(
                    mode.as_str(),
                    "media" | "vision" | "unlisted" | "missing-caps" | "no-catalog"
                ) {
                    ok(id, json!({"turn":{"id":turn,"status":"inProgress"}}));
                    delta("saved", &turn, &p["input"].to_string());
                    end(&turn, "completed");
                    continue;
                }
                if mode == "controls" || mode == "health" {
                    if mode == "controls" {
                        assert_eq!(p["model"], "big");
                        assert_eq!(p["effort"], "high");
                        let usage = |total: u64| json!({"totalTokens":total,"inputTokens":total-5,"outputTokens":5,"cachedInputTokens":5,"reasoningOutputTokens":1});
                        let snapshot = if n == 1 { 60 } else { 85 };
                        for (t, total) in [
                            (turn.as_str(), snapshot),
                            (turn.as_str(), snapshot),
                            ("foreign", 90),
                        ] {
                            send(
                                json!({"method":"thread/tokenUsage/updated","params":{"threadId":"saved","turnId":t,"tokenUsage":{"total":usage(total),"last":usage(25),"modelContextWindow":128}}}),
                            );
                        }
                    }
                    ok(id, json!({"turn":{"id":turn,"status":"inProgress"}}));
                    end(&turn, "completed");
                    continue;
                }
                let text = p["input"][0]["text"].as_str().unwrap();
                if mode == "plan" {
                    assert_eq!(p["collaborationMode"]["mode"], "plan");
                    assert_eq!(p["collaborationMode"]["settings"]["model"], "fixture-model");
                    assert_eq!(
                        p["collaborationMode"]["settings"]["reasoning_effort"],
                        "high"
                    );
                    if text == "events" {
                        send(
                            json!({"method":"item/started","params":{"threadId":"saved","turnId":turn,
                            "item":{"type":"mcpToolCall","id":"m","server":"math","tool":"add","status":"inProgress"}}}),
                        );
                    }
                }
                if mode == "catalog" {
                    send(
                        json!({"method":"account/rateLimits/updated","params":{"rateLimits":{"primary":{"usedPercent":41}}}}),
                    );
                }
                if text == "early" {
                    delta("saved", &turn, "a");
                }
                if text == "delayed" {
                    std::thread::sleep(Duration::from_millis(180));
                }
                if text == "details" {
                    for key in ["other", "saved"] {
                        let edit = json!({"path":"a","kind":{"type":"update","move_path":"b"},"diff":"private edit"});
                        for changes in [
                            json!([edit, {}]),
                            json!([edit,{"path":"c","kind":{"type":"delete"},"diff":"removed"}]),
                            json!([]),
                        ] {
                            send(
                                json!({"method":"item/fileChange/patchUpdated","params":{"threadId":key,"turnId":turn,"itemId":"edit","changes":changes}}),
                            );
                        }
                        send(
                            json!({"method":"item/completed","params":{"threadId":key,"turnId":turn,"item":{"type":"fileChange","id":"edit","status":"completed","changes":[{"path":"d","kind":{"type":"add"},"diff":"private add"}]}}}),
                        );
                        send(
                            json!({"method":"turn/diff/updated","params":{"threadId":key,"turnId":turn,"diff":"patch"}}),
                        );
                        send(
                            json!({"method":"item/reasoning/summaryTextDelta","params":{"threadId":key,"turnId":turn,"itemId":"reason","summaryIndex":1,"delta":"summary"}}),
                        );
                        send(
                            json!({"method":"item/reasoning/textDelta","params":{"threadId":key,"turnId":turn,"delta":"private"}}),
                        );
                    }
                }
                if text == "bad" {
                    ok(&json!(999), json!({}));
                    continue;
                }
                ok(id, json!({"turn":{"id":turn,"status":"inProgress"}}));
                if mode == "desk-read" && p["model"] == "big" {
                    assert_eq!(p["effort"], "high");
                    let usage = |tokens: u64| json!({"totalTokens":tokens,"inputTokens":20,"cachedInputTokens":0,"outputTokens":5,"reasoningOutputTokens":0});
                    send(
                        json!({"method":"thread/tokenUsage/updated","params":{"threadId":"saved","turnId":turn,"tokenUsage":{"last":usage(25),"total":usage(500),"modelContextWindow":200}}}),
                    );
                    for (key, kind, status) in [
                        ("cmd", "commandExecution", "failed"),
                        ("file", "fileChange", "completed"),
                    ] {
                        let event = |method: &str, state: &str| json!({"method":method,"params":{"threadId":"saved","turnId":turn,"item":{"id":key,"type":kind,"status":state}}});
                        send(event("item/started", "inProgress"));
                        if key == "file" {
                            send(
                                json!({"method":"item/fileChange/patchUpdated","params":{"threadId":"saved","turnId":turn,"itemId":key,"changes":[{},{}]}}),
                            );
                        }
                        send(event("item/completed", status));
                    }
                }
                if mode == "plan" {
                    codex_ext::start(text, &turn);
                    continue;
                }
                match text {
                    "retry" => {
                        delta("saved", &turn, "draft");
                        send(
                            json!({"method":"error","params":{"threadId":"saved","turnId":turn,"willRetry":true,"message":"transient"}}),
                        );
                        send(
                            json!({"method":"item/agentMessage/delta","params":{"threadId":"saved","turnId":turn,"itemId":"final","delta":"final"}}),
                        );
                        send(
                            json!({"method":"item/completed","params":{"threadId":"saved","turnId":turn,"item":{"type":"agentMessage","id":"final","text":"final"}}}),
                        );
                        end(&turn, "completed");
                    }
                    "early" => {
                        delta("different", &turn, "private");
                        delta("saved", "wrong", "private");
                        end("wrong", "completed");
                        send(
                            json!({"method":"item/reasoning/textDelta","params":{"threadId":"saved","turnId":turn,"delta":"private"}}),
                        );
                        delta("saved", &turn, "b");
                        send(
                            json!({"method":"item/completed","params":{"threadId":"saved","turnId":turn,
                            "item":{"type":"agentMessage","id":"i","text":"abc"}}}),
                        );
                    }
                    "approval" | "foreign" | "question" => {
                        let method = if text == "question" {
                            "item/tool/requestUserInput"
                        } else {
                            "item/commandExecution/requestApproval"
                        };
                        let thread = if text == "foreign" { "other" } else { "saved" };
                        send(
                            json!({"method":method,"id":"review","params":{"threadId":thread,"turnId":turn,"itemId":"i","command":"demo"}}),
                        );
                        continue;
                    }
                    "crash" => std::process::exit(1),
                    "noise" => {
                        // Keep emitting unrelated deltas past the absolute deadline.
                        for _ in 0..21 {
                            std::thread::sleep(Duration::from_millis(50));
                            delta("saved", "foreign", "noise");
                        }
                        continue;
                    }
                    "stream" => {
                        for s in ["a", "b", "c", "d", "e", "f"] {
                            std::thread::sleep(Duration::from_millis(50));
                            delta("saved", &turn, s);
                        }
                    }
                    "hold" | "delayed" => {
                        delta("saved", &turn, "ready");
                        continue;
                    }
                    "failed" => {
                        end(&turn, "failed");
                        continue;
                    }
                    "full" => send(
                        json!({"method":"item/completed","params":{"threadId":"saved","turnId":turn,
                            "item":{"type":"agentMessage","id":"j","text":"complete"}}}),
                    ),
                    "mapped-plan" => {
                        for (method, status) in [
                            ("item/started", "inProgress"),
                            ("item/completed", "completed"),
                        ] {
                            send(
                                json!({"method":method,"params":{"threadId":"saved","turnId":turn,
                                "item":{"type":"commandExecution","id":"cmd","status":status,"command":"secret","exitCode":17}}}),
                            );
                        }
                        send(
                            json!({"method":"turn/plan/updated","params":{"threadId":"saved","turnId":turn,"plan":[{"step":"verify","status":"inProgress"}]}}),
                        );
                        delta("saved", &turn, text);
                    }
                    _ => delta("saved", &turn, text),
                }
                end(&turn, "completed");
            }
            "reply" => {
                if mode == "plan" {
                    codex_ext::answer(id, &turn, &msg["result"]);
                    continue;
                }
                assert_eq!(id, "review");
                let answer = if msg["result"] == json!({"answers":{}}) {
                    "unanswered"
                } else {
                    msg["result"]["decision"].as_str().unwrap()
                };
                delta("saved", &turn, answer);
                end(&turn, "completed");
            }
            "turn/interrupt" => {
                assert_eq!(p, &json!({"threadId":"saved","turnId":turn}));
                delta("saved", &turn, "too late");
                if mode == "race" {
                    ok(id, json!({}));
                    end(&turn, "completed");
                    continue;
                }
                if mode == "cancel-steer" {
                    ok(id, json!({}));
                    end(&turn, "interrupted");
                    let steer = fs::read_to_string("steer-id")
                        .unwrap()
                        .parse::<u64>()
                        .unwrap();
                    send(json!({"id":steer,"error":{"code":-32602,"message":"interrupted"}}));
                    continue;
                }
                if mode == "reverse" {
                    end(&turn, "interrupted");
                }
                ok(id, json!({}));
                if !matches!(mode.as_str(), "ignore" | "desk-ignore" | "reverse") {
                    end(&turn, "interrupted");
                }
            }
            other => panic!("unknown operation {other}"),
        }
    }
    writeln!(log, "eof").unwrap();
}
