// Optional loopback fixture. Only ACP is scripted. MCP clients and servers use
// the official SDK, including legacy SSE which the current Rust SDK omits.
import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { readFileSync } from "node:fs";
import { createServer } from "node:http";
import { resolve } from "node:path";
import { createInterface } from "node:readline";
import { pathToFileURL } from "node:url";

const root = process.env.MCP_TEST_SDK;
const pkg = JSON.parse(readFileSync(resolve(root, "package.json"), "utf8"));
assert.equal(pkg.name, "@modelcontextprotocol/sdk");
assert.equal(pkg.version, "1.32.0");
const sdk = module => import(pathToFileURL(resolve(root, "dist/esm", module + ".js")));
const lines = createInterface({ input: process.stdin });
const info = { name: "loopback", version: "1" };

async function host() {
  const { Server } = await sdk("server/index");
  const { StreamableHTTPServerTransport } = await sdk("server/streamableHttp");
  const { SSEServerTransport } = await sdk("server/sse");
  const { ListToolsRequestSchema, CallToolRequestSchema } = await sdk("types");
  const active = new Map();
  const calls = { http: 0, sse: 0 };
  const sessions = new Set();
  let revoked = false, rejected = 0;

  async function open(kind, transport) {
    const server = new Server(info, { capabilities: { tools: {} } });
    server.setRequestHandler(ListToolsRequestSchema, () => ({
      tools: [{ name: "echo", inputSchema: { type: "object" } }]
    }));
    server.setRequestHandler(CallToolRequestSchema, ({ params }) => {
      assert.equal(params.name, "echo");
      const text = [kind, ++calls[kind], params.arguments.text].join("/");
      return { content: [{ type: "text", text }] };
    });
    const send = transport.send.bind(transport);
    transport.send = async (message, opts) => {
      await send(message, opts);
      if (message.result?.tools) {
        assert.ok(transport.sessionId && !sessions.has(transport.sessionId));
        sessions.add(transport.sessionId);
        console.log(kind + " listed " + JSON.stringify(message.result.tools.map(tool => tool.name)));
      }
    };
    await server.connect(transport);
    active.set(kind, { server, transport });
  }

  const listener = createServer(async (req, res) => {
    const url = new URL(req.url, "http://127.0.0.1");
    const kind = url.pathname.slice(1);
    if (!Object.hasOwn(calls, kind) || req.headers.authorization !== "Bearer fixture-" + kind) {
      res.writeHead(403).end();
      return;
    }
    if (kind === "sse" && req.method === "GET") {
      assert.ok(!active.has(kind));
      await open(kind, new SSEServerTransport("/sse", res));
      return;
    }
    if (revoked && kind === "http") {
      rejected++;
      res.writeHead(401).end();
      return;
    }
    const id = kind === "http" ? req.headers["mcp-session-id"] : url.searchParams.get("sessionId");
    if (kind === "http" && !id && req.method === "POST") {
      assert.ok(!active.has(kind));
      await open(kind, new StreamableHTTPServerTransport({ sessionIdGenerator: randomUUID }));
    }
    const transport = active.get(kind)?.transport;
    if (!transport || transport.sessionId !== id) {
      res.writeHead(404).end();
      return;
    }
    if (kind === "http") await transport.handleRequest(req, res);
    else await transport.handlePostMessage(req, res);
  });
  await new Promise(done => listener.listen(0, "127.0.0.1", done));
  console.log(listener.address().port);
  for await (const command of lines) {
    if (command === "revoke") revoked = true;
    const kind = command === "revoke" ? "http" : command;
    const { server } = active.get(kind);
    active.delete(kind);
    await server.close();
    console.log(kind + " closed");
  }
  for (const { server } of active.values()) await server.close();
  listener.close();
  listener.closeAllConnections();
  assert.equal(sessions.size, 4);
  assert.deepEqual(calls, { http: 3, sse: 4 });
  assert.equal(rejected, 1);
}

async function agent() {
  const { Client } = await sdk("client/index");
  const { StreamableHTTPClientTransport } = await sdk("client/streamableHttp");
  const { SSEClientTransport } = await sdk("client/sse");
  const sessionId = "shared-id";
  const send = message => console.log(JSON.stringify({ jsonrpc: "2.0", ...message }));
  let client, original;
  for await (const line of lines) {
    const { method, params, id } = JSON.parse(line);
    let result = {};
    if (method === "initialize") {
      result = { protocolVersion: 1, agentCapabilities: {
        loadSession: true, mcpCapabilities: { http: true, sse: true }
      }};
    } else if (method === "session/new" || method === "session/load") {
      const [server] = params.mcpServers;
      assert.equal(server.name, "shared");
      if (client) {
        assert.equal(method, "session/load");
        assert.equal(params.sessionId, sessionId);
        assert.deepEqual(server, original);
        await client.close();
      } else {
        assert.equal(method, "session/new");
        original = server;
        result = { sessionId };
      }
      const headers = Object.fromEntries(server.headers.map(h => [h.name, h.value]));
      const Transport = server.type === "http" ? StreamableHTTPClientTransport : SSEClientTransport;
      client = new Client(info);
      try {
        await client.connect(new Transport(new URL(server.url), { requestInit: { headers } }));
      } catch (error) {
        if (error.code !== 401) throw error;
        send({ id, error: { code: -32000, message: "Authentication required" } });
        continue;
      }
      assert.equal((await client.listTools()).tools[0].name, "echo");
    } else {
      assert.equal(method, "session/prompt");
      assert.equal(params.sessionId, sessionId);
      const reply = await client.callTool({ name: "echo", arguments: { text: params.prompt[0].text } });
      send({ method: "session/update", params: { sessionId, update: {
        sessionUpdate: "agent_message_chunk", content: reply.content[0]
      }}});
      result = { stopReason: "end_turn" };
    }
    send({ id, result });
  }
  await client?.close();
}

if (process.argv[2] === "host") await host();
else await agent();
