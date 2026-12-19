use super::{delta, ok, send};
use serde_json::{Value, json};

#[derive(Default)]
pub(super) struct Peer {
    started: usize,
    pending: Vec<(String, Value)>,
}

fn finish(thread: &str, status: &str) {
    send(
        json!({"method":"turn/completed","params":{"threadId":thread,"turn":{"id":"same-turn","status":status}}}),
    );
}
fn collab(thread: &str, sender: &str, tool: &str, other: &str, status: &str) {
    send(
        json!({"method":"item/completed","params":{"threadId":thread,"turnId":"same-turn","item":{
            "type":"collabAgentToolCall","id":tool,"status":"completed","senderThreadId":sender,
            "receiverThreadIds":[other,other],"tool":tool,
            "agentsStates":{(other):{"status":status,"message":"private child output"}},"prompt":"secret"
        }}}),
    );
}
impl Peer {
    pub fn handle(&mut self, method: &str, id: &Value, p: &Value, msg: &Value) {
        let thread = p["threadId"].as_str().unwrap_or_default();
        match method {
            "account/read" => {
                assert_eq!(p["refreshToken"], false);
                ok(id, json!({"account":null,"requiresOpenaiAuth":false}));
            }
            "account/rateLimits/read" => {
                assert_eq!(thread, "c2");
                ok(id, json!({"rateLimits":{"primary":{"usedPercent":10}}}));
            }
            "thread/list" => ok(
                id,
                json!({"data":[{"id":"persisted","cwd":p["cwd"],"name":"saved"}],"nextCursor":"page2"}),
            ),
            "thread/start" | "thread/resume" => {
                self.started += 1;
                let name = if method == "thread/resume" {
                    thread.to_owned()
                } else if std::path::Path::new("duplicate").exists() {
                    "c1".into()
                } else {
                    format!("c{}", self.started)
                };
                ok(
                    id,
                    json!({"thread":{"id":name,"cwd":p["cwd"]},"model":"fixture","sandbox":{"type":"readOnly"},"approvalPolicy":p["approvalPolicy"]}),
                );
            }
            "thread/unsubscribe" => ok(id, json!({"status":"unsubscribed"})),
            "thread/turns/list" => {
                assert_eq!(p["itemsView"], "notLoaded");
                assert_eq!(p["sortDirection"], "desc");
                let status = match thread {
                    "c1" => "completed",
                    "c2" => "interrupted",
                    _ => panic!("unexpected thread"),
                };
                ok(
                    id,
                    json!({"threadId":thread,"data":[{"id":"same-turn","status":status}]}),
                );
            }
            "turn/start" => match p["input"][0]["text"].as_str().unwrap() {
                "pair" => {
                    self.pending.push((thread.into(), id.clone()));
                    if self.pending.len() == 2 {
                        for (key, id) in self.pending.drain(..).rev() {
                            delta(&key, "same-turn", &key);
                            ok(&id, json!({"turn":{"id":"same-turn"}}));
                        }
                        send(json!({"method":"account/updated","params":{"email":"secret"}}));
                        for key in ["c2", "c1", "foreign"] {
                            send(
                                json!({"method":"item/commandExecution/requestApproval","id":key,"params":{"threadId":key,"turnId":"same-turn","itemId":"same"}}),
                            );
                        }
                    }
                }
                "exit" => std::process::exit(1),
                "bad-id" => ok(&json!(123456), json!({})),
                "collision" => {
                    ok(id, json!({"turn":{"id":"same-turn"}}));
                    for key in ["c1", "c2"] {
                        send(
                            json!({"method":"item/commandExecution/requestApproval","id":"duplicate",
                            "params":{"threadId":key,"turnId":"same-turn","itemId":"same"}}),
                        );
                    }
                }
                "hold" => {
                    ok(id, json!({"turn":{"id":"same-turn"}}));
                    delta(thread, "same-turn", "ready");
                }
                _ => {
                    ok(id, json!({"turn":{"id":"same-turn"}}));
                    delta(thread, "same-turn", thread);
                    finish(thread, "completed");
                }
            },
            "turn/steer" => {
                assert_eq!(thread, "c1");
                assert_eq!(p["expectedTurnId"], "same-turn");
                assert_eq!(p["input"][0]["text"], "continue");
                ok(id, json!({"turnId":"same-turn"}));
                delta(thread, "same-turn", "continued");
                finish(thread, "completed");
            }
            "turn/interrupt" => {
                assert!(matches!(thread, "c1" | "c2"));
                assert_eq!(p["turnId"], "same-turn");
                finish(thread, "interrupted");
                ok(id, json!({}));
            }
            "reply" => {
                let key = id.as_str().unwrap();
                let decision = msg["result"]["decision"].as_str().unwrap();
                if key == "foreign" {
                    assert_eq!(decision, "decline");
                    return;
                }
                if key == "c1" {
                    collab(key, "c2", "spawnAgent", "wrong-parent", "running");
                    collab(key, key, "sendMessage", "peer", "running");
                    collab(key, key, "spawnAgent", "child", "running");
                    collab(key, key, "wait", "child", "completed");
                    delta("child", "same-turn", "private child output");
                }
                delta(key, "same-turn", decision);
                finish(key, "completed");
            }
            _ => panic!("unexpected method {method}"),
        }
    }
}
