// Optional cross-check against a clean checkout of the TypeScript reference.
// Only the JSON fixture is needed by Cargo. Never start a CLI or access credentials.
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { readFileSync } from "node:fs";

const root = process.argv[2];
if (!root) throw new Error("Pass the path to an acp-client v0.4.11 checkout");
const pkg = JSON.parse(readFileSync(resolve(root, "package.json"), "utf8"));
if (pkg.name !== "@yitom/acp-client" || pkg.version !== "0.4.11") {
  throw new Error("Expected @yitom/acp-client 0.4.11");
}
if (process.argv[3] === "--prompts") {
  const src = pathToFileURL(resolve(root, "src/domain/session/prompt-blocks.ts"));
  const { buildPromptContentBlocks } = await import(src.href);
  const blocks = buildPromptContentBlocks("听题", {
    images: [{ mimeType: "image/png", data: "iVBORw==" }],
    blocks: [
      { type: "audio", mimeType: "audio/wav", data: "UklGRg==" },
      { type: "resource_link", uri: "file:///lesson", name: "课文" },
      { type: "resource", resource: { uri: "lesson:1", text: "こんにちは" } },
      { type: "resource", resource: { uri: "lesson:2", blob: "AQI=" } },
    ],
  });
  console.log(JSON.stringify(blocks, null, 2));
  process.exit(0);
}
const source = pathToFileURL(resolve(root, "src/application/session-open.ts"));
const { restoreOrCreateAcpSession } = await import(source.href);
const cases = [
  // policy, agent capabilities, simulated resume rejection
  ["new", [], null],
  ["restore-only", ["resume", "load"], null],
  ["restore-only", ["load"], null],
  ["restore-only", ["resume", "load"], "method"],
  ["restore-only", [], null],
  ["restore-only", ["resume"], "missing"],
  ["restore-or-create", ["resume"], "missing"],
  ["restore-or-create", [], null],
  ["restore-or-create", ["resume", "load"], "auth"],
  ["restore-only", ["resume"], "different-id"],
];

const rows = [];
for (const [policy, caps, fault] of cases) {
  const calls = [];
  const row = { policy, caps, fault, calls };
  try {
    const opened = await restoreOrCreateAcpSession({
      cwd: "/workspace",
      resumeSessionId: policy === "new" ? null : "existing",
      restorePolicy: policy === "new" ? "restore-or-create" : policy,
      resumeSupported: caps.includes("resume"),
      loadSupported: caps.includes("load"),
      retryDelayMs: 0,
      log: () => {},
      request: async (method, params) => {
        calls.push(method);
        if (method === "session/new") return { sessionId: "created" };
        if (params.sessionId !== "existing") throw new Error("wrong input ID");
        if (method === "session/resume") {
          if (fault === "method") throw Object.assign(new Error("method not found"), { code: -32601 });
          if (fault === "missing") throw Object.assign(new Error("resource not found"), { code: -32002 });
          if (fault === "auth") throw new Error("authentication required");
          if (fault === "different-id") return { sessionId: "other" };
        }
        return {};
      },
    });
    row.result = { id: opened.sessionId, method: opened.restoreMethod };
  } catch (error) {
    if (error.name !== "AcpSessionRestoreError" && error.constructor.name !== "AcpSessionRestoreError"
        && error.message !== "authentication required") throw error;
    row.result = null;
  }
  rows.push(row);
}
console.log("[\n" + rows.map(row => "  " + JSON.stringify(row)).join(",\n") + "\n]");
