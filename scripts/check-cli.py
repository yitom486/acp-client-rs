"""Exercise installed CLIs through Rust with synthetic loopback inference only."""
import argparse
import http.server
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import tempfile
import threading
import time


def environment(root, runtime, url):
    env = dict(PATH=os.environ["PATH"], LANG="C.UTF-8", HOME=str(root),
               XDG_CACHE_HOME=str(root / "cache"), XDG_CONFIG_HOME=str(root / "config"),
               XDG_DATA_HOME=str(root / "data"), XDG_STATE_HOME=str(root / "state"))
    model = "test-local"
    if runtime == "codex-native":
        env["CODEX_HOME"] = str(root)
        (root / "config.toml").write_text(f"""model_provider = "loopback"
[model_providers.loopback]
name = "Loopback"
base_url = "{url}/v1"
wire_api = "responses"
request_max_retries = 0
stream_max_retries = 0
""")
    elif runtime == "claude-native":
        env.update(ANTHROPIC_BASE_URL=url, ANTHROPIC_API_KEY="local-test",
                   CLAUDE_CONFIG_DIR=str(root / "claude"), DISABLE_AUTOUPDATER="1",
                   CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1")
    elif runtime == "pi-native":
        env["PI_CODING_AGENT_DIR"] = str(root)
        provider = dict(baseUrl=url + "/v1", api="openai-completions", apiKey="local-test",
                        models=[dict(id=model, name="Test", input=["text", "image"],
                                     contextWindow=65536, maxTokens=8192)])
        (root / "models.json").write_text(json.dumps(dict(providers=dict(loopback=provider))))
        (root / "settings.json").write_text(json.dumps(dict(
            defaultProvider="loopback", defaultModel=model)))
    elif runtime == "opencode":
        provider = dict(npm="@ai-sdk/openai-compatible", name="Loopback",
                        options=dict(baseURL=url + "/v1", apiKey="local-test"),
                        models={name: dict(name=name, limit=dict(context=65536, output=8192),
                                           modalities=dict(input=["text", "image"], output=["text"]))
                                for name in (model, "title-local")})
        config = dict(provider=dict(loopback=provider), model="loopback/" + model,
                      small_model="loopback/title-local", enabled_providers=["loopback"],
                      share="disabled")
        env.update(OPENCODE_CONFIG_CONTENT=json.dumps(config), OPENCODE_DISABLE_AUTOUPDATE="1",
                   OPENCODE_DISABLE_MODELS_FETCH="1", OPENCODE_DISABLE_LSP_DOWNLOAD="1")
    elif runtime == "copilot":
        env.update(COPILOT_PROVIDER_TYPE="openai", COPILOT_MODEL="gpt-4.1",
                   COPILOT_PROVIDER_BASE_URL=url + "/v1", COPILOT_PROVIDER_API_KEY="local-test",
                   COPILOT_PROVIDER_VISION="true", COPILOT_PROVIDER_WIRE_API="completions")
    else:
        raise ValueError("no loopback provider for " + runtime)
    return env


def stream(path, model, ident, text, tool=None, arguments=None):
    if path.endswith("/responses"):
        item = dict(type="message", role="assistant", id="msg_" + ident,
                    content=[dict(type="output_text", text=text)])
        if tool:
            item = dict(type="function_call", id="fc_" + ident, call_id="call_" + ident,
                        name=tool, namespace="mcp__turnforge_memory",
                        arguments=json.dumps({"query": "fixture"}))
        events = [
            dict(type="response.created", response=dict(id=ident, status="in_progress")),
            dict(type="response.output_item.done", item=item),
            dict(type="response.completed", response=dict(id=ident, status="completed",
                 usage=dict(input_tokens=5, output_tokens=2, total_tokens=7))),
        ]
    elif path.endswith("/messages"):
        events = [
            dict(type="message_start", message=dict(id=ident, type="message", role="assistant",
                 model=model, content=[], stop_reason=None, usage=dict(input_tokens=5, output_tokens=1))),
            dict(type="content_block_start", index=0, content_block=dict(type="text", text="")),
            dict(type="content_block_delta", index=0, delta=dict(type="text_delta", text=text)),
            dict(type="content_block_stop", index=0),
            dict(type="message_delta", delta=dict(stop_reason="end_turn", stop_sequence=None),
                 usage=dict(output_tokens=2)),
            dict(type="message_stop"),
        ]
        if tool:
            events[1]["content_block"] = dict(type="tool_use", id="call_" + ident,
                                               name=tool, input={})
            events[2]["delta"] = dict(type="input_json_delta",
                                      partial_json=json.dumps(arguments or {"query": "fixture"}))
            events[4]["delta"]["stop_reason"] = "tool_use"
    else:
        base = dict(id=ident, object="chat.completion.chunk", created=int(time.time()), model=model)
        start = dict(index=0, delta=dict(role="assistant", content=text), finish_reason=None)
        end = dict(index=0, delta={}, finish_reason="stop")
        if tool:
            function = dict(name=tool, arguments=json.dumps({"query": "fixture"}))
            call = dict(index=0, id="call_" + ident, type="function", function=function)
            start["delta"] = dict(role="assistant", tool_calls=[call])
            end["finish_reason"] = "tool_calls"
        chunks = [dict(**base, choices=[start]), dict(**base, choices=[end],
                  usage=dict(prompt_tokens=5, completion_tokens=2, total_tokens=7))]
        return "".join(f"data: {json.dumps(c)}\n\n" for c in chunks) + "data: [DONE]\n\n"
    return "".join(f"event: {e['type']}\ndata: {json.dumps(e)}\n\n" for e in events)


def interrupt_test_cli(driver, cwd):
    """Linux only. Pin the test driver's sole child before checking its parent and cwd."""
    def children():
        return [int(pid) for f in Path(f"/proc/{driver.pid}/task").glob("*/children")
                for pid in f.read_text().split()]

    pid, = children()
    fd = os.pidfd_open(pid)
    try:
        if (driver.poll() is not None or children() != [pid]
                or not Path(f"/proc/{pid}/cwd").samefile(cwd)):
            raise RuntimeError("cannot identify isolated CLI")
        signal.pidfd_send_signal(fd, signal.SIGKILL)
    finally:
        os.close(fd)


class Model(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def reply(self, content, mime="application/json"):
        body = content.encode()
        self.send_response(200)
        self.send_header("Content-Type", mime)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        try:
            self.wfile.write(body)
        except (BrokenPipeError, ConnectionResetError):
            pass  # The cancelled request may have closed its socket.

    def do_POST(self):
        path = self.path.split("?")[0]
        if path.endswith("/count_tokens"):
            return self.reply('{"input_tokens":5}')
        if not path.endswith(("/messages", "/responses", "/chat/completions")):
            return self.send_error(404)
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if data["model"] == "title-local":
            return self.reply(stream(path, data["model"], "title", "Title"), "text/event-stream")
        messages = data.get("input", data.get("messages", []))
        users = [m for m in messages if m.get("role") == "user"]
        keys = re.findall(r"acpcheck-([a-z]+)", json.dumps(users))
        key = keys[-1] if keys else "aux"
        file_tools = {"denied": "Write", "approved": "Write", "read": "Read", "edit": "Edit"}
        if self.server.case == "files" and key in file_tools and key not in self.server.requested:
            self.server.requested.add(key)
            name = file_tools[key]
            if not any(t.get("name") == name for t in data.get("tools", [])):
                return self.send_error(400)
            args = dict(file_path=str(self.server.cwd / "existing.txt"))
            if name == "Write":
                args = dict(file_path=str(self.server.cwd / "probe.txt"), content=key)
            if name == "Edit":
                args.update(old_string="before", new_string="after")
            return self.reply(stream(path, data["model"], key, "", name, args),
                              "text/event-stream")
        if key in ("memory", "revoked"):
            tools = [t.get("function", t).get("name", "") for t in data.get("tools", [])]
            selected = [name for name in tools if name.endswith("memory_search")]
            for entry in data.get("tools", []):
                if entry.get("name") == "mcp__turnforge_memory":
                    selected.extend(t["name"] for t in entry["tools"] if t["name"] == "memory_search")
            outputs = [m for m in messages
                       if m.get("call_id", m.get("tool_call_id")) == "call_" + key
                       and (m.get("type") == "function_call_output" or m.get("role") == "tool")]
            outputs.extend(b for m in users if isinstance(m.get("content"), list)
                           for b in m["content"] if b.get("type") == "tool_result"
                           and b.get("tool_use_id") == "call_" + key)
            if not outputs and key not in self.server.requested:
                print("memory_search matches", selected, "tool count", len(tools), flush=True)
                if len(selected) == 1:
                    self.server.requested.add(key)
                    return self.reply(stream(path, data["model"], key, "", selected[0]),
                                      "text/event-stream")
            payload = str(outputs[0].get("output", outputs[0].get("content"))) if len(outputs) == 1 else ""
            if "private-input" in payload or "private-output" in payload:
                return self.send_error(400)
            self.server.results[key] = ("marker-7391" in payload if key == "memory" else
                                        "marker-7391" not in payload and "memories" in payload
                                        and "[]" in payload)
            print(key, "tool results", len(outputs), "expected data", self.server.results[key], flush=True)
        answers = re.findall(r"ok-([a-z]+)", json.dumps(
            [m for m in messages if m.get("role") == "assistant"]))
        self.server.calls.append((key, keys, answers))
        if key == "disconnect" and self.server.case == "disconnect":
            if not self.server.interrupted:
                interrupt_test_cli(self.server.driver, self.server.cwd)
                self.server.interrupted = True
            return
        ident = "resp_" + str(len(self.server.calls))
        if key == "media":
            encoded = json.dumps(users)
            self.server.ordered = encoded.find("iVBORw0KGgo") > encoded.index("acpcheck-media")
        if key in ("first", "cancel", "media", "lost"):
            (self.server.cwd / key).touch()
            # Keep A pending until B has a terminal outcome. Never answer B early.
            for _ in range(1800):
                if self.server.stop.wait(0.02):
                    return
                if key in ("first", "media") and (self.server.cwd / "release").exists():
                    break
        self.reply(stream(path, data["model"], ident, "ok-" + key), "text/event-stream")


def build_mcp(turnforge, fetch):
    root = Path(__file__).resolve().parents[1]
    with tempfile.TemporaryDirectory(prefix="acp-mcp-build-") as tmp:
        manifest = Path(tmp) / "Cargo.toml"
        manifest.write_text(f"""
[package]
name = "acp-mcp-check"
version = "0.0.0"
edition = "2024"
publish = false

[[test]]
name = "cli_mcp"
path = {json.dumps(str(root / 'scripts/cli-mcp.rs'))}

[[bin]]
name = "turnforge-memory"
path = {json.dumps(str(turnforge / 'src/bin/memory.rs'))}

[dependencies]
turnforge = {{path = {json.dumps(str(turnforge))}, features = ["mcp-stdio"]}}
rmcp = {{version = "=3.16.0", default-features = false, features = ["client", "server", "transport-io", "transport-streamable-http-server"]}}
axum = {{version = "0.8", default-features = false, features = ["tokio", "http1"]}}
uuid = {{version = "1", features = ["v4"]}}
tokio = {{version = "1", features = ["rt", "macros", "time", "io-util", "net"]}}

[dev-dependencies]
acp-client = {{path = {json.dumps(str(root))}, features = ["runtimes"]}}
serde_json = "1"
tempfile = "3"
""")
        if fetch:
            subprocess.run(["cargo", "fetch", "--manifest-path", str(manifest)], check=True)
        result = subprocess.run(["cargo", "test", "--offline", "--manifest-path", str(manifest),
                                 "--target-dir", str(root / "target/downstream"), "--test",
                                 "cli_mcp", "--no-run", "--message-format=json-render-diagnostics"],
                                stdout=subprocess.PIPE, text=True, check=True)
        return next(item["executable"] for item in map(json.loads, result.stdout.splitlines())
                    if item.get("executable") and item["target"]["name"] == "cli_mcp")


def build():
    result = subprocess.run(["cargo", "test", "--locked", "--offline", "--features", "runtimes",
                             "--test", "cli_live", "--no-run", "--message-format=json"],
                            cwd=Path(__file__).resolve().parents[1], stdout=subprocess.PIPE,
                            text=True, check=True)
    return next(item["executable"] for item in map(json.loads, result.stdout.splitlines())
                if item.get("executable") and item["target"]["name"] == "cli_live")


def check(driver, runtime, program, case, mcp_http=False):
    with tempfile.TemporaryDirectory(prefix="acp-cli-") as tmp, \
            http.server.ThreadingHTTPServer(("127.0.0.1", 0), Model) as server:
        root = Path(tmp)
        server.cwd = root / "workspace"
        server.cwd.mkdir()
        server.stop = threading.Event()
        server.calls = []
        server.case = case
        server.interrupted = False
        server.ordered = False
        server.requested = set()
        server.results = {}
        env = environment(root, runtime, f"http://127.0.0.1:{server.server_port}")
        if case == "mcp" and runtime == "claude-native":
            env["ENABLE_TOOL_SEARCH"] = "false"
        if case == "mcp" and runtime == "codex-native":
            # Select a model advertising namespaced function tools.
            config = root / "config.toml"
            config.write_text('model = "gpt-5.4"\n' + config.read_text())
        if case == "mcp" and runtime == "opencode":
            # Expose MCP functions directly instead of via OpenCode's execute tool.
            config = json.loads(env["OPENCODE_CONFIG_CONTENT"])
            config["permission"] = {"execute": "deny"}
            env["OPENCODE_CONFIG_CONTENT"] = json.dumps(config)
        env.update(ACP_TEST_PROGRAM=program, ACP_TEST_RUNTIME=runtime)
        if mcp_http:
            env["ACP_TEST_MCP_HTTP"] = "1"
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            with subprocess.Popen([driver, "--ignored", "--nocapture", "--exact", case],
                                  cwd=server.cwd, env=env) as run:
                server.driver = run
                try:
                    run.wait(timeout=85)
                except subprocess.TimeoutExpired:
                    run.kill()
                    raise
        finally:
            server.stop.set()
            server.shutdown()
        calls = [c for c in server.calls if c[0] != "aux"]
        print(runtime, case, calls, flush=True)
        if case == "disconnect":
            return (run.returncode == 0 and server.interrupted
                    and [c[0] for c in calls] == ["one", "disconnect"])
        if case == "files":
            expected = ["denied", "approved", "read", "edit"]
            return (run.returncode == 0 and server.requested == set(expected)
                    and [c[0] for c in calls] == expected)
        if case == "mcp":
            return (run.returncode == 0 and server.results == {"memory": True, "revoked": True}
                    and [c[0] for c in calls] == ["memory", "revoked"])
        if case == "claude_queue":
            return run.returncode == 0 and calls == [
                ("first", ["first"], []), ("fourth", ["first", "second", "fourth"], ["first"])]
        if case == "abandon":
            return run.returncode == 0 and calls == [("lost", ["lost"], [])]
        if case == "media":
            print("text before image:", server.ordered)
            expected = ["media", "extra"] if runtime in ("codex-native", "pi-native") else ["media"]
            return run.returncode == 0 and server.ordered and [c[0] for c in calls] == expected
        if case == "restore":
            keys = ["one", "two", "three"]
            expected = [(k, keys[:i + 1], keys[:i]) for i, k in enumerate(keys)]
        else:
            expected = [("first", ["first"], []), ("cancel", ["cancel"], []),
                        ("after", ["first", "after"], ["first"])]
        return run.returncode == 0 and calls == expected


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("runtime", choices=["codex-native", "claude-native", "pi-native",
                                            "opencode", "copilot"])
    parser.add_argument("program", type=Path, help="trusted installed CLI")
    cases = ["restore", "overlap", "media", "abandon"]
    parser.add_argument("--case", choices=cases + ["claude_queue", "files", "mcp", "disconnect"])
    parser.add_argument("--turnforge", type=Path, help="trusted TurnForge checkout for --case mcp")
    parser.add_argument("--fetch", action="store_true", help="fetch missing MCP test dependencies")
    parser.add_argument("--mcp-http", action="store_true", help="use Streamable HTTP for --case mcp")
    args = parser.parse_args()
    if args.mcp_http and args.case != "mcp":
        parser.error("--mcp-http requires --case mcp")
    if args.case == "disconnect" and not (hasattr(os, "pidfd_open")
                                           and hasattr(signal, "pidfd_send_signal")):
        parser.error("disconnect requires Linux pidfd support")
    if args.runtime == "claude-native":
        cases.extend(["claude_queue", "files"])
    elif args.case in ("claude_queue", "files"):
        parser.error("claude_queue and files require claude-native")
    if args.case == "mcp":
        if not args.turnforge:
            parser.error("mcp requires --turnforge")
        binary = build_mcp(args.turnforge.resolve(strict=True), args.fetch)
    else:
        binary = build()
    results = [check(binary, args.runtime, str(args.program.absolute()), case, args.mcp_http)
               for case in ([args.case] if args.case else cases)]
    print(args.runtime, "PASS" if all(results) else "FAIL")
    raise SystemExit(0 if all(results) else 1)
