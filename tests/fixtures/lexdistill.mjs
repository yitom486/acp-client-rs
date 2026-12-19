// Optional Bun host. Import the downstream implementation from a trusted checkout.
// Only the learner repository is synthetic. Never log the generated session URLs.
import assert from "node:assert/strict";
import { createInterface } from "node:readline";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";

const load = path => import(pathToFileURL(resolve(process.argv[2], path)).href);
const { SessionToolBridge } = await load("apps/gateway/src/runtime/mcp/session-tool-bridge.ts");
const { ToolRegistry } = await load("packages/tool-core/src/index.ts");
const { MistakesListTool } = await load("apps/gateway/src/modules/learning-progress/tools/mistakes-list-tool.ts");

const registry = new ToolRegistry();
registry.register(new MistakesListTool({
  async getMistakes(userId, filter) {
    assert.deepEqual(filter, { language: "en" });
    return { ok: true, value: [{ id: userId }, { id: "excluded-by-limit" }] };
  }
}));
const bridge = new SessionToolBridge({
  resolveBaseUrl: () => server.url.origin,
  codeMode: "off",
  execute(name, args, context) {
    assert.equal(context.sessionId, "session-" + context.userId);
    assert.equal(args.userId, context.userId);
    return registry.execute(name, args, context);
  }
});
// Record the wire result separately for each credential. A configured registry alone
// cannot prove that discovery succeeded or that the tool was advertised.
const catalogs = new Map();
const server = Bun.serve({
  hostname: "127.0.0.1", port: 0,
  async fetch(request) {
    const token = new URL(request.url).pathname.split("/").pop();
    const list = request.method === "POST" && (await request.clone().json()).method === "tools/list";
    const response = await bridge.handleRequest(token, request);
    if (list && response.ok) {
      const body = await response.clone().text();
      const data = body.split(/\r?\n/).find(line => line.startsWith("data:"));
      const { result } = JSON.parse(data ? data.slice(5) : body);
      assert.ok(!result.nextCursor);
      catalogs.set(token, result.tools.map(tool => tool.name));
    }
    return response;
  }
});
const bind = user => bridge.create(user, "session-" + user, registry.list());
let main = bind("main");
const temp = bind("import");
console.log(JSON.stringify([main.spec, temp.spec]));

function checkRecords(binding, user, count) {
  const records = bridge.takeRecords(binding.token);
  assert.equal(records.length, count);
  for (const record of records) {
    assert.equal(record.toolName, "mistakes.list");
    assert.equal(record.args.userId, user);
    assert.ok(record.ok);
    assert.deepEqual(JSON.parse(record.result), [{ id: user }]);
  }
}
for await (const command of createInterface({ input: process.stdin })) {
  if (command === "discovered") {
    for (const binding of [main, temp]) {
      assert.ok(binding.health.hasDiscoveredClient);
      assert.equal(binding.health.discoveries, 1);
    }
    console.log(JSON.stringify([catalogs.get(main.token), catalogs.get(temp.token)]));
  } else if (command === "revoke") {
    checkRecords(temp, "import", 1);
    assert.ok(bridge.revoke(temp.token));
    assert.ok(!temp.health.hasDiscoveredClient && main.health.hasDiscoveredClient);
    const denied = await fetch(temp.spec.url);
    assert.equal(denied.status, 404);
    await denied.text();
    console.log("revoked");
  } else if (command === "rotate") {
    checkRecords(main, "main", 2);
    const old = main.token;
    assert.ok(bridge.revoke(old));
    main = bind("main");
    assert.ok(main.token !== old && !main.health.hasDiscoveredClient);
    console.log(JSON.stringify(main.spec));
  } else if (command === "restored") {
    assert.equal(main.health.discoveries, 1);
    assert.ok(main.health.hasDiscoveredClient);
    console.log(JSON.stringify(catalogs.get(main.token)));
  } else {
    assert.equal(command, "finish");
    checkRecords(main, "main", 1);
    assert.ok(bridge.revoke(main.token));
    await server.stop(true);
    console.log("finished");
    break;
  }
}
