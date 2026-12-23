import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, it } from "node:test";
import {
  createModels,
  fauxAssistantMessage,
  fauxProvider,
  fauxToolCall,
  getCurrentTools,
  type FauxResponseFactory,
} from "@earendil-works/pi-ai";
import WebSocket from "ws";
import { loadConfig } from "../src/config.js";
import { GyrRuntime } from "../src/harness/runtime.js";
import { GyrServer } from "../src/server/http-ws.js";

type ServerEventFrame = { type: string; session_id?: string; payload: Record<string, unknown> };

async function waitFor(predicate: () => boolean, timeoutMs = 8000, intervalMs = 25): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (!predicate()) {
    if (Date.now() > deadline) throw new Error(`Timed out after ${timeoutMs}ms waiting for condition`);
    await new Promise((r) => setTimeout(r, intervalMs));
  }
}

async function openWs(baseUrl: string, token: string) {
  const ws = new WebSocket(`${baseUrl.replace(/^http/, "ws")}/api/ws?token=${token}`);
  await new Promise<void>((res, rej) => {
    ws.once("open", () => res());
    ws.once("error", rej);
  });
  const events: ServerEventFrame[] = [];
  const pending = new Map<number, { resolve: (v: unknown) => void; reject: (e: Error) => void }>();
  let nextId = 1;
  ws.on("message", (buf) => {
    const msg = JSON.parse(buf.toString("utf8")) as {
      id?: number;
      result?: unknown;
      error?: { message: string };
      method?: string;
      params?: ServerEventFrame;
    };
    if (msg.id !== undefined) {
      const p = pending.get(msg.id);
      if (!p) return;
      pending.delete(msg.id);
      if (msg.error) p.reject(new Error(msg.error.message));
      else p.resolve(msg.result);
    } else if (msg.method === "event" && msg.params) {
      events.push(msg.params);
    }
  });
  const call = <T>(method: string, params: Record<string, unknown> = {}): Promise<T> =>
    new Promise((resolve, reject) => {
      const id = nextId++;
      pending.set(id, { resolve: resolve as (v: unknown) => void, reject });
      ws.send(JSON.stringify({ jsonrpc: "2.0", id, method, params }));
    });
  return { ws, events, call };
}

describe("Reachability: steer, queued follow-ups, and /btw side questions", () => {
  it("codemode is available alongside direct tools and runs nested tools inside the sandbox", async () => {
    const dir = mkdtempSync(join(tmpdir(), "gyr-codemode-"));
    let runtime: GyrRuntime | undefined;
    try {
      const workspace = join(dir, "ws");
      const config = loadConfig({ dataDir: dir, workspaceDir: workspace, host: "127.0.0.1", port: 0 });
      config.auth = { token: "code-token" };
      config.defaultModel = { provider: "faux", modelId: "faux-1" };
      config.cheapModel = { provider: "faux", modelId: "faux-1" };
      // Put the note where both the sandbox cwd and the read tool resolve it.
      mkdirSync(workspace, { recursive: true });
      writeFileSync(join(workspace, "note.txt"), "hello from note", "utf8");

      const faux = fauxProvider({ provider: "faux", models: [{ id: "faux-1", input: ["text"] }] });
      let offered: string[] = [];
      let secondRequest = "";
      faux.setResponses([
        (context) => {
          offered = getCurrentTools(context.messages).map((t) => t.name);
          return fauxAssistantMessage(
            [
              fauxToolCall("codemode", {
                code: [
                  'const source = await tools.read({ path: "note.txt" });',
                  "const raw = typeof source === 'string' ? source : JSON.stringify(source);",
                  "return { hasNote: raw.includes('hello from note'), length: raw.length };",
                ].join("\n"),
              }),
            ],
            { stopReason: "toolUse" },
          );
        },
        (context) => {
          secondRequest = JSON.stringify(context.messages);
          return fauxAssistantMessage("Codemode finished.");
        },
      ]);

      const models = createModels();
      models.setProvider(faux.provider);
      runtime = await GyrRuntime.open({ config, models });
      const session = await runtime.createSession({ title: "Code mode" });
      const events: ServerEventFrame[] = [];
      runtime.onEvent((event) => events.push(event as ServerEventFrame));
      await runtime.submitTurn({ sessionId: session.id, text: "inspect the note with codemode" });
      await waitFor(() => events.some((e) => e.type === "turn.done" && e.session_id === session.id));

      assert.ok(offered.includes("codemode"), "codemode tool is offered");
      assert.ok(offered.includes("read") && offered.includes("bash"), "direct tools remain available too");
      assert.ok(secondRequest.includes("hasNote"), "the nested read result reached the script and its output returned to the model");
      const detail = await runtime.getSession(session.id);
      const toolItems = detail.items.filter((i) => i.kind === "tool");
      assert.equal(toolItems.length, 1, "nested read calls stay inside the single codemode tool item");
      assert.equal(toolItems[0].tool_name, "codemode");
      assert.equal(toolItems[0].done, true);
      assert.ok(detail.items.some((i) => i.kind === "assistant" && i.text?.includes("Codemode finished.")));
    } finally {
      await runtime?.close().catch(() => {});
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("turn.steer injects guidance into the running turn and marks it in the transcript", async () => {
    const dir = mkdtempSync(join(tmpdir(), "gyr-steer-"));
    let runtime: GyrRuntime | undefined;
    let server: GyrServer | undefined;
    let conn: Awaited<ReturnType<typeof openWs>> | undefined;
    try {
      const config = loadConfig({ dataDir: dir, workspaceDir: join(dir, "ws"), host: "127.0.0.1", port: 0 });
      config.auth = { token: "steer-token" };
      config.defaultModel = { provider: "faux", modelId: "faux-1" };
      config.cheapModel = { provider: "faux", modelId: "faux-1" };

      const faux = fauxProvider({ provider: "faux", models: [{ id: "faux-1", input: ["text"] }] });
      let sawSteer = false;
      const second: FauxResponseFactory = (context) => {
        const text = JSON.stringify(context.messages);
        sawSteer = text.includes("use pnpm please");
        return fauxAssistantMessage(sawSteer ? "Using pnpm now." : "Never saw steer.");
      };
      faux.setResponses([
        fauxAssistantMessage([fauxToolCall("bash", { command: "node -e \"setTimeout(()=>{}, 250)\"" })], { stopReason: "toolUse" }),
        second,
      ]);

      const models = createModels();
      models.setProvider(faux.provider);
      runtime = await GyrRuntime.open({ config, models });
      server = new GyrServer(runtime, config);
      const { host, port } = await server.start();
      conn = await openWs(`http://${host}:${port}`, "steer-token");

      const created = await conn.call<{ session: { id: string } }>("session.create", { title: "Steer test" });
      const sid = created.session.id;
      const turn = await conn.call<{ turn_id: string }>("turn.submit", { session_id: sid, text: "install deps" });

      await waitFor(() => conn!.events.some((e) => e.type === "tool.start" && e.session_id === sid));
      await conn.call("turn.steer", { session_id: sid, text: "use pnpm please" });

      await waitFor(() => conn!.events.some((e) => e.type === "turn.done" && e.session_id === sid));
      assert.equal(sawSteer, true, "the running model request after the tool round sees the steer");
      assert.ok(conn.events.some((e) => e.type === "turn.steered" && e.payload.text === "use pnpm please"));
      assert.ok(conn.events.some((e) => e.type === "turn.done" && e.payload.turn_id === turn.turn_id));

      const detail = await conn.call<{
        items: Array<{ kind: string; text?: string; steered?: boolean }>;
        running: boolean;
      }>("session.get", { session_id: sid });
      assert.equal(detail.running, false);
      assert.ok(detail.items.some((i) => i.kind === "user" && i.text === "use pnpm please" && i.steered === true));
      assert.ok(detail.items.some((i) => i.kind === "assistant" && i.text?.includes("Using pnpm now.")));

      // Steering an idle chat falls back to a normal turn instead of dropping the message.
      faux.setResponses([fauxAssistantMessage("Idle fallback handled.")]);
      await conn.call("turn.steer", { session_id: sid, text: "one more thing" });
      await waitFor(() => conn!.events.filter((e) => e.type === "turn.done" && e.session_id === sid).length >= 2);
      const after = await conn.call<{ items: Array<{ kind: string; text?: string }> }>("session.get", { session_id: sid });
      assert.ok(after.items.some((i) => i.kind === "assistant" && i.text?.includes("Idle fallback handled.")));
    } finally {
      conn?.ws.terminate();
      await server?.stop().catch(() => {});
      await runtime?.close().catch(() => {});
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("/btw runs concurrently with the main turn, uses read-only tools, stays out of the main transcript, and can be stopped", async () => {
    const dir = mkdtempSync(join(tmpdir(), "gyr-btw-"));
    let runtime: GyrRuntime | undefined;
    let server: GyrServer | undefined;
    let conn: Awaited<ReturnType<typeof openWs>> | undefined;
    let releaseMain = () => {};
    try {
      const config = loadConfig({ dataDir: dir, workspaceDir: join(dir, "ws"), host: "127.0.0.1", port: 0 });
      config.auth = { token: "btw-token" };
      config.defaultModel = { provider: "faux", modelId: "faux-main" };
      config.cheapModel = { provider: "faux", modelId: "faux-main" };
      config.subagentModel = { provider: "faux-btw", modelId: "faux-btw-1" };

      const fauxMain = fauxProvider({ provider: "faux", models: [{ id: "faux-main", input: ["text"] }] });
      const mainGate = new Promise<void>((resolve) => {
        releaseMain = resolve;
      });
      fauxMain.setResponses([
        async () => {
          await mainGate;
          return fauxAssistantMessage("Main task finished.");
        },
      ]);

      const fauxBtw = fauxProvider({
        provider: "faux-btw",
        models: [{ id: "faux-btw-1", input: ["text"] }],
        tokensPerSecond: 20,
        tokenSize: { min: 1, max: 1 },
      });
      let sideTools: string[] = [];
      fauxBtw.setResponses([
        (context) => {
          sideTools = getCurrentTools(context.messages).map((t) => t.name);
          return fauxAssistantMessage("Side answer from snapshot.");
        },
        fauxAssistantMessage("Too late ".repeat(100)),
      ]);

      const models = createModels();
      models.setProvider(fauxMain.provider);
      models.setProvider(fauxBtw.provider);
      runtime = await GyrRuntime.open({ config, models });
      server = new GyrServer(runtime, config);
      const { host, port } = await server.start();
      conn = await openWs(`http://${host}:${port}`, "btw-token");

      const created = await conn.call<{ session: { id: string } }>("session.create", { title: "Side lane" });
      const sid = created.session.id;
      await conn.call("turn.submit", { session_id: sid, text: "do a long main task" });
      await waitFor(() => conn!.events.some((e) => e.type === "turn.start" && e.session_id === sid));

      const side = await conn.call<{ side_id: string }>("btw.ask", { session_id: sid, text: "what are you doing?" });
      assert.ok(side.side_id.startsWith("btw-"));
      await waitFor(() => conn!.events.some((e) => e.type === "btw.done" && e.payload.side_id === side.side_id));
      const doneEvent = conn.events.find((e) => e.type === "btw.done" && e.payload.side_id === side.side_id);
      assert.equal(doneEvent?.payload.text, "Side answer from snapshot.");
      assert.equal(doneEvent?.payload.status, "completed");

      // The main turn is still running and its transcript was not touched by /btw.
      assert.equal(conn.events.some((e) => e.type === "turn.done" && e.session_id === sid), false);
      const mid = await conn.call<{
        items: Array<{ kind: string; text?: string }>;
        running: boolean;
        btw: Array<{ id: string; question: string; answer: string; status: string }>;
      }>("session.get", { session_id: sid });
      assert.equal(mid.running, true);
      assert.ok(mid.items.every((i) => !i.text?.includes("Side answer from snapshot.")));
      assert.equal(mid.btw.length, 1);
      assert.equal(mid.btw[0].id, side.side_id);
      assert.equal(mid.btw[0].question, "what are you doing?");
      assert.equal(mid.btw[0].status, "completed");

      // Read-only defaults: the side conversation only got read/search/web tools.
      assert.ok(sideTools.includes("read") && sideTools.includes("search_files") && sideTools.includes("web_search") && sideTools.includes("web_fetch"));
      for (const forbidden of ["write", "edit", "bash", "powershell", "process_start", "schedule_manage", "delegate", "codemode"]) {
        assert.equal(sideTools.includes(forbidden), false, `side lane must not get ${forbidden}`);
      }

      // Stop is scoped to the side question and leaves the main run alive.
      const side2 = await conn.call<{ side_id: string }>("btw.ask", { session_id: sid, text: "slow side question" });
      await waitFor(() => conn!.events.some((e) => e.type === "btw.start" && e.payload.side_id === side2.side_id));
      await conn.call("btw.stop", { session_id: sid, side_id: side2.side_id });
      await waitFor(() => conn!.events.some((e) => e.type === "btw.done" && e.payload.side_id === side2.side_id && e.payload.status === "aborted"));
      assert.equal(conn.events.some((e) => e.type === "turn.done" && e.session_id === sid), false, "stopping /btw must not stop the main turn");

      releaseMain();
      await waitFor(() => conn!.events.some((e) => e.type === "turn.done" && e.session_id === sid));
      const final = await conn.call<{
        items: Array<{ kind: string; text?: string }>;
        running: boolean;
        btw: Array<{ id: string; status: string }>;
      }>("session.get", { session_id: sid });
      assert.equal(final.running, false);
      assert.ok(final.items.some((i) => i.kind === "assistant" && i.text?.includes("Main task finished.")));
      assert.ok(final.items.every((i) => !i.text?.includes("Side answer from snapshot.")));
      assert.equal(final.btw.find((b) => b.id === side2.side_id)?.status, "aborted");
    } finally {
      releaseMain();
      conn?.ws.terminate();
      await server?.stop().catch(() => {});
      await runtime?.close().catch(() => {});
      rmSync(dir, { recursive: true, force: true });
    }
  });
});

it("ordinary chat can create an automation through schedule_manage", async (t) => {
  const dir = mkdtempSync(join(tmpdir(), "gyr-chat-automation-"));
  const config = loadConfig({ dataDir: dir, workspaceDir: join(dir, "ws") });
  config.defaultModel = { provider: "faux", modelId: "main" };
  const faux = fauxProvider({ provider: "faux", models: [{ id: "main" }] });
  const models = createModels();
  models.setProvider(faux.provider);
  const runtime = await GyrRuntime.open({ config, models });
  t.after(async () => {
    await runtime.close();
    rmSync(dir, { recursive: true, force: true });
  });
  let result = "";
  faux.setResponses([
    fauxAssistantMessage([
      fauxToolCall("schedule_manage", {
        action: "create",
        name: "Weekly review",
        trigger_type: "schedule",
        schedule: "0 9 * * 1",
        prompt: "Review your weekly plan",
        deliver_push: true,
        enabled: false,
      }),
    ], { stopReason: "toolUse" }),
    (ctx) => {
      result = JSON.stringify(ctx.messages);
      return fauxAssistantMessage("Saved the paused reminder.");
    },
  ]);
  const session = await runtime.createSession({ title: "Monday planning" });
  let done = false;
  runtime.onEvent((e) => {
    if (e.type === "turn.done" && e.session_id === session.id) done = true;
  });
  await runtime.submitTurn({
    sessionId: session.id,
    text: "Create a paused weekly review push reminder for Mondays at 9 AM server time.",
  });
  await waitFor(() => done);
  assert.match(result, /Created automation/);
  const jobs = runtime.cron.list();
  assert.equal(jobs.length, 1);
  assert.equal(jobs[0].schedule, "0 9 * * 1");
  assert.equal(jobs[0].enabled, false);
  assert.equal(jobs[0].deliver_push, true);
});
