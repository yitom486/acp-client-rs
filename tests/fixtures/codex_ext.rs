use super::{delta, end, ok, send};
use serde_json::{Value, json};

pub fn history(method: &str, id: &Value, p: &Value, mode: &str) {
    assert_eq!(p["threadId"], "saved");
    assert_eq!(p["limit"], 1);
    let cursor = p["cursor"].as_str();
    if mode.starts_with("legacy-") && (mode != "legacy-late" || cursor.is_some()) {
        let (code, message) = match mode {
            "legacy-params" => (-32602, "invalid limit"),
            "legacy-bare" => (-32602, "thread/items/list only supports paginated threads"),
            _ => (-32601, "unsupported"),
        };
        send(json!({"id":id,"error":{"code":code,"message":message}}));
        return;
    }
    if mode == "wrong-thread" {
        ok(id, json!({"threadId":"other","data":[]}));
        return;
    }
    if method == "thread/turns/list" {
        assert_eq!(p["itemsView"], "notLoaded");
        assert_eq!(p["sortDirection"], "desc");
        if mode == "unsupported" {
            send(json!({"id":id,"error":{"code":-32601,"message":"no pagination"}}));
            return;
        }
        let (turn, next) = match cursor {
            None => ("b", Some("opaque 1")),
            Some("opaque 1") => ("a", None),
            _ => panic!("unexpected cursor"),
        };
        ok(
            id,
            json!({"data":[{"id":turn,"status":"completed","items":[]}],"nextCursor":next}),
        );
        return;
    }
    assert_eq!(p["sortDirection"], "asc");
    assert_eq!(p["turnId"], "a");
    let (item, next) = match cursor {
        None => (
            json!({"type":"userMessage","id":"u","content":[{"type":"text","text":"ask"},{"type":"image","url":"hidden"}]}),
            Some("c1"),
        ),
        Some("c1") => (
            json!({"type":"reasoning","id":"private","content":["not visible"]}),
            Some("c2"),
        ),
        Some("c2") => (
            json!({"type":"mcpToolCall","id":"call","server":"math","tool":"add","arguments":{"private":true},"status":"completed"}),
            Some("c3"),
        ),
        Some("c3") => (json!({"type":"agentMessage","id":"ans","text":"17"}), None),
        _ => panic!("unexpected cursor"),
    };
    let turn = if mode == "wrong-turn" { "other" } else { "a" };
    let next = if mode == "cycle" && cursor == Some("c2") {
        Some("c1")
    } else {
        next
    };
    ok(
        id,
        json!({"data":[{"item":item,"turnId":turn}],"nextCursor":next}),
    );
}

fn ask(turn: &str, id: u32, tag: &str) {
    let source = if tag == "foreign-input" {
        "other"
    } else {
        "saved"
    };
    let second = if tag == "duplicate" { "lang" } else { "note" };
    send(
        json!({"method":"item/tool/requestUserInput","id":id,"params":{
            "threadId":source,"turnId":turn,"itemId":tag,"isBlocking":false,"questions":[
                {"id":"lang","header":"Study","question":"Which?",
                 "options":[{"label":"Japanese","description":"Select Japanese."}]},
                {"id":second,"header":"Note","isSecret":true,"question":"Note?"}
            ]
        }}),
    );
}

pub fn start(text: &str, turn: &str) {
    match text {
        tool if tool.starts_with("tool-") => {
            let mut p = json!({"threadId":"saved","turnId":turn,"mode":"form","message":"Allow?",
              "serverName":"math","requestedSchema":{"type":"object","properties":{}},
              "_meta":{"codex_approval_kind":"mcp_tool_call","persist":["session","always"],"tool_name":"add","tool_params":{"a":12,"b":5}}
            });
            match tool {
                "tool-unknown-kind" => p["_meta"]["codex_approval_kind"] = json!("unknown"),
                "tool-no-turn" => p["turnId"] = Value::Null,
                "tool-other-turn" => p["turnId"] = json!("other"),
                "tool-wrong-server" => p["serverName"] = json!("rogue"),
                "tool-bad-schema" => {
                    p["requestedSchema"]["properties"] = json!({"other":{"type":"string"}})
                }
                "tool-deny" => p["_meta"]["tool_name"] = json!("remove"),
                "tool-bad-name" => p["_meta"]["tool_name"] = json!("*"),
                _ => {}
            }
            send(json!({"method":"mcpServer/elicitation/request","id":tool,"params":p}));
        }
        s if s.starts_with("nested-") => {
            let mut p = json!({"threadId":"saved","turnId":turn,"mode":"openaiForm","serverName":"math","message":text,
                "requestedSchema":{"type":"object","required":["lessons"],"properties":{
                    "lessons":{"type":"array","minItems":1,"maxItems":3,"items":{
                        "type":"object","required":["lang","count"],"properties":{
                            "lang":{"type":"string","enum":["ja","en"]},
                            "count":{"type":"integer","multipleOf":2,"maximum":10}
                        }
                    }}
                }}
            });
            let item = &mut p["requestedSchema"]["properties"]["lessons"]["items"];
            match text {
                "nested-ref" => item["$ref"] = json!("https://example.test/remote"),
                "nested-extension" => item["x-unknown"] = json!(true),
                "nested-schema" => item["required"] = json!(["missing"]),
                "nested-deep" => {
                    for _ in 0..8 {
                        *item = json!({"type":"array","items":item.take()});
                    }
                }
                "nested-large" => item["description"] = json!("x".repeat(65536)),
                "nested-server" => p["serverName"] = json!("other"),
                "nested-turn" => p["turnId"] = json!("wrong"),
                "nested-approval" => p["_meta"] = json!({"codex_approval_kind":"mcp_tool_call"}),
                _ => {}
            }
            send(json!({"method":"mcpServer/elicitation/request","id":text,"params":p}));
        }
        "multi" => {
            ask(turn, 91, "pending");
            ask(turn, 92, "valid");
        }
        "extended" | "extended-invalid" | "extended-extra" | "extended-object" => {
            let mut schema = json!({"type":"object","properties":{"n":{"type":"integer","maximum":1}},"required":["n"]});
            match text {
                "extended-extra" => schema["properties"]["n"]["multipleOf"] = json!(2),
                "extended-object" => {
                    schema["properties"]["nested"] = json!({"type":"object","properties":{}})
                }
                _ => {}
            }
            send(
                json!({"method":"mcpServer/elicitation/request","id":text,"params":{
                    "threadId":"saved","turnId":turn,"serverName":"math","mode":"openaiForm","message":text,
                    "requestedSchema":schema
                }}),
            );
        }
        s if s.starts_with("link") => {
            let mut p = json!({"threadId":"saved","turnId":turn,"mode":"url","url":"https://example.test/auth","elicitationId":"id","serverName":"math","message":text});
            match text {
                "link-other" => p["turnId"] = json!("wrong"),
                "link-server" => p["serverName"] = json!("unknown"),
                "link-mixed" => p["requestedSchema"] = json!({}),
                "link-approval" => p["_meta"] = json!({"codex_approval_kind":"mcp_tool_call"}),
                _ => {}
            }
            send(json!({"method":"mcpServer/elicitation/request","id":text,"params":p}));
        }
        "form" | "extra" | "url" | "decline" => {
            send(
                json!({"method":"mcpServer/elicitation/request","id":text,"params":{
                    "threadId":"saved","serverName":"math","mode":if text=="url"{"url"}else{"form"},"message":text,
                    "requestedSchema":{"type":"object","properties":{"n":{"type":"integer"}},"required":["n"]}
                }}),
            );
        }
        "events" => {
            for tid in ["wrong", turn] {
                send(
                    json!({"method":"item/mcpToolCall/progress","params":{"threadId":"saved","turnId":tid,"itemId":"m","message":"running"}}),
                );
            }
            send(
                json!({"method":"item/completed","params":{"threadId":"other","turnId":turn,
                "item":{"type":"commandExecution","id":"wrong"}}}),
            );
            send(
                json!({"method":"item/completed","params":{"threadId":"saved","turnId":turn,
                "item":{"type":"mcpToolCall","id":"m","server":"math","tool":"add","status":"completed"}}}),
            );
            send(
                json!({"method":"item/commandExecution/outputDelta","params":{"threadId":"saved","turnId":turn,"itemId":"cmd","delta":"log"}}),
            );
            send(
                json!({"method":"item/fileChange/patchUpdated","params":{"threadId":"saved","turnId":turn,"itemId":"file","changes":[{}]}}),
            );
            delta("saved", turn, "visible");
            end(turn, "completed");
        }
        _ => ask(turn, 90, text),
    }
}

pub fn answer(id: &Value, turn: &str, result: &Value) {
    if id == 92 {
        send(
            json!({"method":"serverRequest/resolved","params":{"threadId":"saved","requestId":91}}),
        );
    }
    assert_ne!(id, 91);
    delta("saved", turn, &result.to_string());
    end(turn, "completed");
}
