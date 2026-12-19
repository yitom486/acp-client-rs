"""Exercise installed CLIs through Rust with synthetic loopback inference only."""
import argparse
import http.server
import json
import os
from pathlib import Path
import re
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


def stream(path, model, ident, text):
    if path.endswith("/responses"):
        item = dict(type="message", role="assistant", id="msg_" + ident,
                    content=[dict(type="output_text", text=text)])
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
    else:
        base = dict(id=ident, object="chat.completion.chunk", created=int(time.time()), model=model)
        start = dict(index=0, delta=dict(role="assistant", content=text), finish_reason=None)
        end = dict(index=0, delta={}, finish_reason="stop")
        chunks = [dict(**base, choices=[start]), dict(**base, choices=[end],
                  usage=dict(prompt_tokens=5, completion_tokens=2, total_tokens=7))]
        return "".join(f"data: {json.dumps(c)}\n\n" for c in chunks) + "data: [DONE]\n\n"
    return "".join(f"event: {e['type']}\ndata: {json.dumps(e)}\n\n" for e in events)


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
        answers = re.findall(r"ok-([a-z]+)", json.dumps(
            [m for m in messages if m.get("role") == "assistant"]))
        self.server.calls.append((key, keys, answers))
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


def build():
    result = subprocess.run(["cargo", "test", "--locked", "--offline", "--features", "runtimes",
                             "--test", "cli_live", "--no-run", "--message-format=json"],
                            cwd=Path(__file__).resolve().parents[1], stdout=subprocess.PIPE,
                            text=True, check=True)
    return next(item["executable"] for item in map(json.loads, result.stdout.splitlines())
                if item.get("executable") and item["target"]["name"] == "cli_live")


def check(driver, runtime, program, case):
    with tempfile.TemporaryDirectory(prefix="acp-cli-") as tmp, \
            http.server.ThreadingHTTPServer(("127.0.0.1", 0), Model) as server:
        root = Path(tmp)
        server.cwd = root / "workspace"
        server.cwd.mkdir()
        server.stop = threading.Event()
        server.calls = []
        server.ordered = False
        env = environment(root, runtime, f"http://127.0.0.1:{server.server_port}")
        env.update(ACP_TEST_PROGRAM=program, ACP_TEST_RUNTIME=runtime)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            run = subprocess.run([driver, "--ignored", "--nocapture", "--exact", case],
                                 cwd=server.cwd, env=env, timeout=85)
        finally:
            server.stop.set()
            server.shutdown()
        calls = [c for c in server.calls if c[0] != "aux"]
        print(runtime, case, calls, flush=True)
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
    parser.add_argument("--case", choices=cases + ["claude_queue"])
    args = parser.parse_args()
    if args.runtime == "claude-native":
        cases.append("claude_queue")
    elif args.case == "claude_queue":
        parser.error("claude_queue requires claude-native")
    binary = build()
    results = [check(binary, args.runtime, str(args.program.absolute()), case)
               for case in ([args.case] if args.case else cases)]
    print(args.runtime, "PASS" if all(results) else "FAIL")
    raise SystemExit(0 if all(results) else 1)
