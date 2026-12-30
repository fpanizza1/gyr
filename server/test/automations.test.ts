import assert from "node:assert/strict";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createServer as createHttpServer, type Server as HttpServer } from "node:http";
import { createServer as createNetServer, type Server as NetServer } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { describe, it } from "node:test";
import { createModels, fauxAssistantMessage, fauxProvider } from "@earendil-works/pi-ai";
import WebSocket from "ws";
import { loadConfig } from "../src/config.js";
import { GyrRuntime } from "../src/harness/runtime.js";
import { PushService } from "../src/push/talaria.js";
import { CronScheduler } from "../src/scheduler/cron.js";
import {
  decodeMimeHeaderWord,
  filterImapMessages,
  parseFetchResponse,
  parseSelectUidNext,
  parseUidSearchResponse,
  pollImap,
  quoteImapString,
} from "../src/scheduler/imap.js";
import { GyrServer } from "../src/server/http-ws.js";
import { SecretVault } from "../src/vault.js";

function makeTempScheduler(
  dir: string,
  runAgentTurn: (job: { id: string; name: string; prompt: string }) => Promise<{ sessionId: string; reply: string }>,
  dbPath = ":memory:",
): CronScheduler {
  const vault = new SecretVault(dir);
  const push = new PushService(dir, "https://example.invalid");
  return new CronScheduler(dbPath, {
    vault,
    workspaceDir: dir,
    push,
    catchUpMissed: false,
    runAgentTurn,
  });
}

async function waitFor(predicate: () => boolean, timeoutMs = 4000, intervalMs = 25): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (!predicate()) {
    if (Date.now() > deadline) {
      throw new Error(`Timed out after ${timeoutMs}ms waiting for condition`);
    }
    await new Promise((r) => setTimeout(r, intervalMs));
  }
}

describe("Automations multi-trigger engine", () => {
  it("migrates legacy cron_jobs SQLite schema seamlessly with backward-compatible defaults", async () => {
    const dir = mkdtempSync(join(tmpdir(), "gyr-migrate-"));
    const dbPath = join(dir, "cron.sqlite");
    try {
      const legacyDb = new DatabaseSync(dbPath);
      legacyDb.exec(`
        CREATE TABLE cron_jobs (
          id TEXT PRIMARY KEY,
          name TEXT NOT NULL,
          schedule TEXT NOT NULL,
          prompt TEXT NOT NULL,
          check_cmd TEXT,
          enabled INTEGER NOT NULL DEFAULT 1,
          deliver_push INTEGER NOT NULL DEFAULT 0,
          model_json TEXT,
          last_run_at INTEGER,
          last_status TEXT,
          last_session_id TEXT,
          created_at INTEGER NOT NULL
        );
      `);
      legacyDb
        .prepare(
          `INSERT INTO cron_jobs (id, name, schedule, prompt, enabled, deliver_push, created_at)
           VALUES (?, ?, ?, ?, 1, 0, ?)`,
        )
        .run("legacy01", "Morning digest", "0 9 * * *", "Give morning summary", Date.now());
      legacyDb.close();

      const woken: string[] = [];
      const scheduler = makeTempScheduler(
        dir,
        async (job) => {
          woken.push(job.prompt);
          return { sessionId: "s-legacy", reply: "ok" };
        },
        dbPath,
      );

      const list = scheduler.list();
      assert.equal(list.length, 1);
      assert.equal(list[0].id, "legacy01");
      assert.equal(list[0].trigger_type, "schedule");
      assert.equal(list[0].trigger_summary, "0 9 * * *");
      assert.equal(list[0].cooldown_seconds, 0);

      await scheduler.runNow("legacy01");
      assert.deepEqual(woken, ["Give morning summary"]);
      scheduler.close();
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("webhook: auto-generates unique slug & secret, enforces secret auth, dot-path/substring filter, cooldown, and GYR_TRIGGER_PAYLOAD", async () => {
    const dir = mkdtempSync(join(tmpdir(), "gyr-webhook-"));
    try {
      const woken: Array<{ name: string; prompt: string }> = [];
      const scheduler = makeTempScheduler(dir, async (job) => {
        woken.push({ name: job.name, prompt: job.prompt });
        return { sessionId: `s-${woken.length}`, reply: "handled" };
      });

      const hook1 = scheduler.create({
        name: "GitHub PR!",
        prompt: "Review PR",
        trigger_type: "webhook",
        trigger_config: { filter: "pull_request.action=opened" },
        cooldown_seconds: 60,
      });
      assert.equal(hook1.trigger_type, "webhook");
      assert.equal(hook1.webhook_url, "/api/hooks/github-pr");
      assert.equal(hook1.trigger_summary, "POST /api/hooks/github-pr");
      assert.ok(hook1.webhook_secret && hook1.webhook_secret.length === 24);

      // Duplicate name gets unique slug
      const hook2 = scheduler.create({
        name: "GitHub PR!",
        prompt: "Second handler",
        trigger_type: "webhook",
        trigger_config: { filter: "urgent" },
      });
      assert.notEqual(hook2.webhook_url, hook1.webhook_url);
      const slug1 = hook1.webhook_url!.replace("/api/hooks/", "");
      const slug2 = hook2.webhook_url!.replace("/api/hooks/", "");

      // Unknown slug -> 404
      const r404 = scheduler.handleWebhook("missing-slug", { secret: hook1.webhook_secret, payload: {} });
      assert.equal(r404.ok, false);
      assert.equal(r404.status, 404);

      // Wrong secret -> 401
      const r401 = scheduler.handleWebhook(slug1, { secret: "wrong-secret", payload: {} });
      assert.equal(r401.ok, false);
      assert.equal(r401.status, 401);

      // Filter mismatch -> skipped
      const rSkipFilter = scheduler.handleWebhook(slug1, {
        secret: hook1.webhook_secret,
        payload: { pull_request: { action: "closed" } },
      });
      assert.equal(rSkipFilter.ok, true);
      assert.equal(rSkipFilter.skipped, "filter");
      assert.equal(woken.length, 0);

      // Filter match -> triggers asynchronously with payload context
      const rOk = scheduler.handleWebhook(slug1, {
        secret: hook1.webhook_secret,
        payload: { pull_request: { action: "opened", number: 42 } },
      });
      assert.equal(rOk.ok, true);
      assert.equal(rOk.triggered, true);
      assert.equal(rOk.job_id, hook1.id);
      await waitFor(() => woken.length === 1);
      assert.ok(woken[0].prompt.includes("[webhook payload]"));
      assert.ok(woken[0].prompt.includes('"number": 42'));

      // Second trigger within cooldown -> skipped (cooldown)
      const rCooldown = scheduler.handleWebhook(slug1, {
        secret: hook1.webhook_secret,
        payload: { pull_request: { action: "opened", number: 43 } },
      });
      assert.equal(rCooldown.ok, true);
      assert.equal(rCooldown.skipped, "cooldown");
      assert.equal(scheduler.get(hook1.id)?.last_status, "skipped (cooldown)");
      assert.equal(woken.length, 1);

      // Manual runNow bypasses cooldown
      await scheduler.runNow(hook1.id);
      assert.equal(woken.length, 2);

      // Substring filter match (case-insensitive)
      const rSub = scheduler.handleWebhook(slug2, {
        secret: hook2.webhook_secret,
        payload: { note: "This is URGENT please check" },
      });
      assert.equal(rSub.triggered, true);
      await waitFor(() => woken.length === 3);

      // GYR_TRIGGER_PAYLOAD passed to check_cmd
      const hookEnv = scheduler.create({
        name: "Env Hook",
        prompt: "Handle env",
        trigger_type: "webhook",
        check_cmd: "node -e \"const p = JSON.parse(process.env.GYR_TRIGGER_PAYLOAD || '{}'); console.log('got:' + p.code)\"",
        script_only: true,
      });
      const envSlug = hookEnv.webhook_url!.replace("/api/hooks/", "");
      const rEnv = scheduler.handleWebhook(envSlug, {
        secret: hookEnv.webhook_secret,
        payload: { code: "XYZ" },
      });
      assert.equal(rEnv.triggered, true);
      await waitFor(() => scheduler.get(hookEnv.id)?.last_status === "ok (script_only)");

      // Every webhook run lands in the run log, with the trigger named and the output kept.
      const envRuns = scheduler.listRuns(hookEnv.id);
      assert.equal(envRuns[0].status, "ok (script_only)");
      assert.equal(envRuns[0].source, "webhook");
      assert.equal(envRuns[0].detail, "got:XYZ");
      assert.ok(envRuns.length >= 2, "the webhook kick-off is logged too");
      assert.equal(envRuns[1].status, "triggered (webhook)");
      const hookRuns = scheduler.listRuns(hook1.id);
      assert.ok(
        hookRuns.some((r) => r.status === "skipped (cooldown)" && r.source === "webhook"),
        `webhook cooldown skip is logged: ${JSON.stringify(hookRuns)}`,
      );
      assert.ok(hookRuns.some((r) => r.status === "ok" && r.session_id === "s-1"));

      scheduler.close();
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("POST /api/hooks/:slug route & automation.* RPC aliases work end-to-end", async () => {
    const dir = mkdtempSync(join(tmpdir(), "gyr-hooks-http-"));
    let runtime: GyrRuntime | undefined;
    let server: GyrServer | undefined;
    let ws: WebSocket | undefined;
    try {
      const config = loadConfig({ dataDir: dir, workspaceDir: join(dir, "ws"), host: "127.0.0.1", port: 0 });
      config.auth = { token: "global-secret" };
      config.defaultModel = { provider: "faux", modelId: "faux-1" };
      config.cheapModel = { provider: "faux", modelId: "faux-1" };

      const faux = fauxProvider({ provider: "faux", models: [{ id: "faux-1", input: ["text"] }] });
      faux.setResponses([fauxAssistantMessage("Webhook handled!")]);
      const models = createModels();
      models.setProvider(faux.provider);

      runtime = await GyrRuntime.open({ config, models });
      server = new GyrServer(runtime);
      const { host, port } = await server.start();
      const baseUrl = `http://${host}:${port}`;

      ws = new WebSocket(`ws://${host}:${port}/api/ws?token=global-secret`);
      await new Promise<void>((res, rej) => {
        ws!.once("open", () => res());
        ws!.once("error", rej);
      });

      let rpcId = 1;
      const pending = new Map<number, { resolve: (v: unknown) => void; reject: (e: Error) => void }>();
      ws.on("message", (buf) => {
        const msg = JSON.parse(buf.toString("utf8")) as { id?: number; result?: unknown; error?: { message: string } };
        if (msg.id !== undefined) {
          const p = pending.get(msg.id);
          if (p) {
            pending.delete(msg.id);
            if (msg.error) p.reject(new Error(msg.error.message));
            else p.resolve(msg.result);
          }
        }
      });
      const call = <T>(method: string, params: Record<string, unknown> = {}): Promise<T> =>
        new Promise((resolve, reject) => {
          const id = rpcId++;
          pending.set(id, { resolve: resolve as (v: unknown) => void, reject });
          ws!.send(JSON.stringify({ jsonrpc: "2.0", id, method, params }));
        });

      const created = await call<{
        job: { id: string; webhook_url: string; webhook_secret: string; trigger_type: string };
      }>("automation.create", {
        name: "Deploy Hook",
        trigger_type: "webhook",
        prompt: "Report deploy",
        cooldown_seconds: 30,
      });
      assert.equal(created.job.trigger_type, "webhook");

      const listed = await call<{ jobs: Array<{ id: string }> }>("automation.list");
      assert.equal(listed.jobs.length, 1);
      assert.equal(listed.jobs[0].id, created.job.id);

      // Invalid secret -> 401
      const badResp = await fetch(`${baseUrl}${created.job.webhook_url}`, {
        method: "POST",
        headers: { "Content-Type": "application/json", "X-Gyr-Hook-Secret": "nope" },
        body: JSON.stringify({ env: "prod" }),
      });
      assert.equal(badResp.status, 401);

      // Unknown slug -> 404
      const nfResp = await fetch(`${baseUrl}/api/hooks/does-not-exist`, {
        method: "POST",
        headers: { "Content-Type": "application/json", "X-Gyr-Hook-Secret": "nope" },
        body: JSON.stringify({}),
      });
      assert.equal(nfResp.status, 404);

      // Malformed JSON -> 400
      const badJsonResp = await fetch(`${baseUrl}${created.job.webhook_url}`, {
        method: "POST",
        headers: { "Content-Type": "application/json", "X-Gyr-Hook-Secret": created.job.webhook_secret },
        body: "{not-json",
      });
      assert.equal(badJsonResp.status, 400);

      // Valid webhook WITHOUT global bearer token -> 202
      const okResp = await fetch(`${baseUrl}${created.job.webhook_url}`, {
        method: "POST",
        headers: { "Content-Type": "application/json", "X-Gyr-Hook-Secret": created.job.webhook_secret },
        body: JSON.stringify({ env: "prod", sha: "abc123" }),
      });
      assert.equal(okResp.status, 202);
      const okBody = (await okResp.json()) as { ok: boolean; triggered: boolean; job_id: string };
      assert.equal(okBody.ok, true);
      assert.equal(okBody.triggered, true);
      assert.equal(okBody.job_id, created.job.id);

      // Bearer secret variant inside cooldown -> 202 skipped=cooldown
      const cdResp = await fetch(`${baseUrl}${created.job.webhook_url}`, {
        method: "POST",
        headers: { "Content-Type": "application/json", Authorization: `Bearer ${created.job.webhook_secret}` },
        body: JSON.stringify({ env: "prod" }),
      });
      assert.equal(cdResp.status, 202);
      const cdBody = (await cdResp.json()) as { skipped?: string };
      assert.equal(cdBody.skipped, "cooldown");

      await waitFor(() => runtime!.cron.get(created.job.id)?.last_status === "skipped (cooldown)" || runtime!.cron.get(created.job.id)?.last_status === "ok");

      // Delete via automation.delete alias
      const del = await call<{ ok: boolean }>("automation.delete", { id: created.job.id });
      assert.equal(del.ok, true);
    } finally {
      ws?.terminate();
      await server?.stop().catch(() => {});
      await runtime?.close().catch(() => {});
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("http_watch: HTML hash baseline/unchanged/304/changed and RSS new-item detection", async () => {
    const dir = mkdtempSync(join(tmpdir(), "gyr-httpwatch-"));
    let htmlBody = "<html><body><h1>Status: OK</h1><script>Date.now()</script></body></html>";
    let htmlEtag = '"v1"';
    let rssItems = [{ id: "g1", title: "Release 1.0", link: "https://example.test/r1" }];
    let httpServer: HttpServer | undefined;

    try {
      httpServer = createHttpServer((req, res) => {
        if (req.url === "/page") {
          if (req.headers["if-none-match"] === htmlEtag) {
            res.writeHead(304);
            res.end();
            return;
          }
          res.writeHead(200, { "Content-Type": "text/html", ETag: htmlEtag });
          res.end(htmlBody);
          return;
        }
        if (req.url === "/feed.xml") {
          const itemsXml = rssItems
            .map((i) => `<item><guid>${i.id}</guid><title>${i.title}</title><link>${i.link}</link></item>`)
            .join("");
          res.writeHead(200, { "Content-Type": "application/rss+xml" });
          res.end(`<?xml version="1.0"?><rss version="2.0"><channel><title>Updates</title>${itemsXml}</channel></rss>`);
          return;
        }
        res.writeHead(404);
        res.end();
      });

      await new Promise<void>((res) => httpServer!.listen(0, "127.0.0.1", () => res()));
      const addr = httpServer.address() as { port: number };
      const base = `http://127.0.0.1:${addr.port}`;

      const woken: string[] = [];
      const scheduler = makeTempScheduler(dir, async (job) => {
        woken.push(job.prompt);
        return { sessionId: `s-${woken.length}`, reply: "notified" };
      });

      // --- HTML hash mode ---
      const pageJob = scheduler.create({
        name: "Status Page",
        prompt: "Check status change",
        trigger_type: "http_watch",
        trigger_config: { url: `${base}/page`, interval_seconds: 60, mode: "hash" },
      });
      assert.ok(pageJob.trigger_summary?.startsWith("Every 1m · "));

      // 1) Baseline -> 0 wakes
      const p1 = await scheduler.checkNow(pageJob.id);
      assert.equal(p1.skipped, true);
      assert.equal(p1.reason, "baseline");
      assert.equal(woken.length, 0);

      // 2) 304 Not Modified -> 0 wakes
      const p2 = await scheduler.checkNow(pageJob.id);
      assert.equal(p2.skipped, true);
      assert.equal(p2.reason, "not_modified");
      assert.equal(woken.length, 0);

      // 3) Same content, new ETag -> unchanged, 0 wakes
      htmlEtag = '"v2"';
      const p3 = await scheduler.checkNow(pageJob.id);
      assert.equal(p3.skipped, true);
      assert.equal(p3.reason, "unchanged");
      assert.equal(woken.length, 0);

      // 4) Changed content -> wakes with excerpt
      htmlBody = "<html><body><h1>Status: DEGRADED</h1><p>API latency spike</p></body></html>";
      htmlEtag = '"v3"';
      const p4 = await scheduler.checkNow(pageJob.id);
      assert.equal(p4.skipped, undefined);
      assert.equal(woken.length, 1);
      assert.ok(woken[0].includes(`[page changed: ${base}/page]`));
      assert.ok(woken[0].includes("DEGRADED"));

      // --- RSS mode (auto-detected) ---
      const rssJob = scheduler.create({
        name: "Release Feed",
        prompt: "Summarize new releases",
        trigger_type: "http_watch",
        trigger_config: { url: `${base}/feed.xml`, interval_seconds: 900, mode: "auto" },
      });

      const f1 = await scheduler.checkNow(rssJob.id);
      assert.equal(f1.reason, "baseline");
      assert.equal(woken.length, 1);

      const f2 = await scheduler.checkNow(rssJob.id);
      assert.equal(f2.reason, "no_new_items");
      assert.equal(woken.length, 1);

      rssItems.push({ id: "g2", title: "Release 2.0", link: "https://example.test/r2" });
      const f3 = await scheduler.checkNow(rssJob.id);
      assert.equal(f3.skipped, undefined);
      assert.equal(woken.length, 2);
      assert.ok(woken[1].includes("[new feed items]"));
      assert.ok(woken[1].includes("Release 2.0"));
      assert.ok(!woken[1].includes("Release 1.0"));

      // Checks that found nothing are history rows too: baseline, 304, unchanged, no new items.
      const pageRuns = scheduler.listRuns(pageJob.id).map((r) => r.status);
      assert.deepEqual(pageRuns, ["ok", "skipped (unchanged)", "skipped (not modified)", "baseline"]);
      assert.ok(scheduler.listRuns(pageJob.id).every((r) => r.source === "http_watch"));
      assert.deepEqual(
        scheduler.listRuns(rssJob.id).map((r) => r.status),
        ["ok", "skipped (no new items)", "baseline"],
      );
      assert.equal(scheduler.get(pageJob.id)?.run_count, 4);

      scheduler.close();
    } finally {
      await new Promise<void>((res) => (httpServer ? httpServer.close(() => res()) : res()));
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("file_watch: triggers on matching extension, ignores non-matching, survives missing path", async () => {
    const dir = mkdtempSync(join(tmpdir(), "gyr-filewatch-"));
    try {
      const woken: string[] = [];
      const scheduler = makeTempScheduler(dir, async (job) => {
        woken.push(job.prompt);
        return { sessionId: `s-${woken.length}`, reply: "ok" };
      });

      const missingJob = scheduler.create({
        name: "Missing dir",
        prompt: "Should not crash",
        trigger_type: "file_watch",
        trigger_config: { path: join(dir, "does-not-exist-yet"), extensions: ["pdf"] },
      });
      assert.ok(missingJob.trigger_summary?.includes("(.pdf)"));

      const watchJob = scheduler.create({
        name: "Inbox Notes",
        prompt: "Process new txt note",
        trigger_type: "file_watch",
        trigger_config: { path: dir, extensions: ["txt"], debounce_ms: 120 },
      });

      scheduler.start();
      assert.equal(scheduler.get(missingJob.id)?.last_status, "waiting (path not found)");

      // Give fs.watch a brief moment to attach on Windows.
      await new Promise((r) => setTimeout(r, 150));

      // Non-matching extension -> ignored
      writeFileSync(join(dir, "ignore.log"), "noisy log", "utf8");
      await new Promise((r) => setTimeout(r, 300));
      assert.equal(woken.length, 0);

      // Matching extension -> triggers
      writeFileSync(join(dir, "note.txt"), "hello world", "utf8");
      await waitFor(() => woken.length === 1, 3000);
      assert.ok(woken[0].includes("[file watch events]"));
      assert.ok(woken[0].includes("note.txt"));

      // A file event that runs the job leaves a history row, and deleting it drops the history.
      const watchRuns = scheduler.listRuns(watchJob.id);
      assert.equal(watchRuns[0].status, "ok");
      assert.equal(watchRuns[0].source, "file_watch");
      assert.ok(watchRuns[0].session_id);

      scheduler.delete(watchJob.id);
      scheduler.close();
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("run history: logs every run (script_only, skipped checks, agent turns), newest first, and trims", async () => {
    const dir = mkdtempSync(join(tmpdir(), "gyr-runs-"));
    try {
      const scheduler = makeTempScheduler(dir, async () => ({ sessionId: "s-1", reply: "All good." }));

      // A script_only check that prints nothing still leaves a history row.
      const quiet = scheduler.create({
        name: "Quiet watchdog",
        schedule: "0 9 * * *",
        prompt: "",
        script_only: true,
        check_cmd: "true",
        deliver_push: false,
      });
      await scheduler.runNow(quiet.id);
      const quietRuns = scheduler.listRuns(quiet.id);
      assert.equal(quietRuns.length, 1);
      assert.equal(quietRuns[0].status, "skipped (check_cmd)");
      assert.equal(quietRuns[0].source, "manual");
      assert.equal(scheduler.get(quiet.id)?.run_count, 1);

      // A script_only run with output keeps the output as the run detail.
      const hit = scheduler.create({
        name: "Hit watchdog",
        schedule: "0 9 * * *",
        prompt: "",
        script_only: true,
        check_cmd: "node -e \"console.log('new game: Nothing Is Forever')\"",
        deliver_push: false,
      });
      await scheduler.runNow(hit.id);
      const hitRun = scheduler.listRuns(hit.id)[0];
      assert.equal(hitRun.status, "ok (script_only)");
      assert.equal(hitRun.detail, "new game: Nothing Is Forever");
      assert.equal(hitRun.session_id, undefined, "script_only runs have no chat");

      // An agent run links its chat and keeps the reply as the detail.
      const chatty = scheduler.create({
        name: "Chatty",
        schedule: "0 9 * * *",
        prompt: "Say hello",
        deliver_push: false,
      });
      await scheduler.runNow(chatty.id);
      const chatRun = scheduler.listRuns(chatty.id)[0];
      assert.equal(chatRun.status, "ok");
      assert.equal(chatRun.session_id, "s-1");
      assert.equal(chatRun.detail, "All good.");

      // An email poll without credentials fails into the log rather than nowhere.
      const mail = scheduler.create({
        name: "Inbox watch",
        prompt: "Summarise new mail",
        trigger_type: "email",
        trigger_config: { host: "imap.example.test", username: "fede", mailbox: "INBOX", interval_seconds: 60 },
      });
      await scheduler.checkNow(mail.id);
      const mailRun = scheduler.listRuns(mail.id)[0];
      assert.equal(mailRun.status, "error: missing IMAP credentials");
      assert.equal(mailRun.source, "email");

      // A poll check that finds nothing leaves a row too, with its trigger named.
      const poll = scheduler.create({
        name: "Poll",
        prompt: "",
        script_only: true,
        trigger_type: "command_watch",
        trigger_config: { command: "true", match: "non_empty" },
        deliver_push: false,
      });
      await scheduler.checkNow(poll.id);
      const pollRun = scheduler.listRuns(poll.id)[0];
      assert.equal(pollRun.status, "skipped (no output)");
      assert.equal(pollRun.source, "command_watch");

      // The newest run comes first, and old rows fall off the end of the log.
      for (let i = 0; i < 205; i++) {
        await scheduler.runNow(quiet.id);
      }
      const trimmed = scheduler.listRuns(quiet.id, 500);
      assert.equal(trimmed.length, 200, "run log keeps the newest 200 rows per automation");
      assert.ok(
        trimmed.every((row, i) => i === 0 || row.started_at <= (trimmed[i - 1]?.started_at ?? Infinity)),
        "run history is newest first",
      );
      assert.equal(scheduler.get(quiet.id)?.run_count, 200);

      // Deleting the automation drops its history.
      scheduler.delete(quiet.id);
      assert.equal(scheduler.listRuns(quiet.id).length, 0);
      scheduler.close();
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("command_watch: supports non_zero, changed, and zero-token script_only non_empty modes", async () => {
    const dir = mkdtempSync(join(tmpdir(), "gyr-cmdwatch-"));
    const stateFile = join(dir, "state.txt");
    try {
      const woken: string[] = [];
      const scheduler = makeTempScheduler(dir, async (job) => {
        woken.push(job.prompt);
        return { sessionId: `s-${woken.length}`, reply: "ok" };
      });

      // non_zero: exit 0 skipped
      const nzOk = scheduler.create({
        name: "Health OK",
        prompt: "Alert failure",
        trigger_type: "command_watch",
        trigger_config: { command: "node -e \"process.exit(0)\"", match: "non_zero", interval_seconds: 60 },
      });
      const rNzOk = await scheduler.checkNow(nzOk.id);
      assert.equal(rNzOk.skipped, true);
      assert.equal(woken.length, 0);

      // non_zero: exit 1 wakes with output
      const nzFail = scheduler.create({
        name: "Health Fail",
        prompt: "Alert failure",
        trigger_type: "command_watch",
        trigger_config: {
          command: "node -e \"console.error('db unreachable'); process.exit(2)\"",
          match: "non_zero",
          interval_seconds: 60,
        },
      });
      assert.equal(nzFail.trigger_summary, "Every 1m · non_zero");
      const rNzFail = await scheduler.checkNow(nzFail.id);
      assert.equal(rNzFail.skipped, undefined);
      assert.equal(woken.length, 1);
      assert.ok(woken[0].includes("db unreachable"));

      // changed: baseline -> unchanged -> changed
      writeFileSync(stateFile, "v1", "utf8");
      const chJob = scheduler.create({
        name: "Version watch",
        prompt: "Version changed",
        trigger_type: "command_watch",
        trigger_config: {
          command: `node -e "console.log(require('fs').readFileSync(process.argv[1], 'utf8'))" ${JSON.stringify(stateFile.replace(/\\/g, "/"))}`,
          match: "changed",
          interval_seconds: 10,
        },
      });
      assert.equal((await scheduler.checkNow(chJob.id)).reason, "baseline");
      assert.equal((await scheduler.checkNow(chJob.id)).reason, "unchanged");
      assert.equal(woken.length, 1);

      writeFileSync(stateFile, "v2", "utf8");
      const rCh = await scheduler.checkNow(chJob.id);
      assert.equal(rCh.skipped, undefined);
      assert.equal(woken.length, 2);
      assert.ok(woken[1].includes("v2"));

      // script_only non_empty: pushes output directly for $0 tokens
      const scriptJob = scheduler.create({
        name: "Script Watch",
        prompt: "",
        script_only: true,
        trigger_type: "command_watch",
        trigger_config: {
          command: "node -e \"console.log('zero-token alert')\"",
          match: "non_empty",
          interval_seconds: 30,
        },
      });
      const rScript = await scheduler.checkNow(scriptJob.id);
      assert.equal(rScript.reply, "zero-token alert");
      assert.equal(woken.length, 2, "script_only command_watch must not wake LLM");

      scheduler.close();
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("event: job.failed triggers handler, recursion guard prevents self-trigger and cascades, server.started fires", async () => {
    const dir = mkdtempSync(join(tmpdir(), "gyr-events-"));
    try {
      const eventsFired: Array<{ name: string; prompt: string }> = [];
      const scheduler = makeTempScheduler(dir, async (job) => {
        eventsFired.push({ name: job.name, prompt: job.prompt });
        if (job.name === "Broken Job" || job.name === "Failure Handler") {
          throw new Error(`boom from ${job.name}`);
        }
        return { sessionId: `s-${eventsFired.length}`, reply: "ok" };
      });

      const broken = scheduler.create({
        name: "Broken Job",
        schedule: "0 0 * * *",
        prompt: "Do work",
      });

      const handler = scheduler.create({
        name: "Failure Handler",
        prompt: "Investigate failure",
        trigger_type: "event",
        trigger_config: { event: "job.failed" },
      });
      assert.equal(handler.trigger_summary, "On event: job.failed");

      const startedHandler = scheduler.create({
        name: "Startup Check",
        prompt: "Server started",
        trigger_type: "event",
        trigger_config: { event: "server.started" },
      });

      // Running broken fails -> triggers Failure Handler once; Failure Handler failing must NOT cascade!
      await assert.rejects(() => scheduler.runNow(broken.id), /boom from Broken Job/);
      await waitFor(() => eventsFired.some((e) => e.name === "Failure Handler"));
      await new Promise((r) => setTimeout(r, 150));
      const handlerCalls = eventsFired.filter((e) => e.name === "Failure Handler");
      assert.equal(handlerCalls.length, 1, "job.failed handler must not cascade on its own failure");
      assert.ok(handlerCalls[0].prompt.includes("[event: job.failed]"));

      // Self-trigger recursion guard
      scheduler.emitEvent("job.failed", { job_id: handler.id, error: "direct self" });
      await new Promise((r) => setTimeout(r, 100));
      assert.equal(eventsFired.filter((e) => e.name === "Failure Handler").length, 1);

      // server.started fires shortly after start()
      scheduler.start();
      await waitFor(() => eventsFired.some((e) => e.name === startedHandler.name), 1500);

      scheduler.close();
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("imap: parses UID SEARCH/FETCH headers, decodes RFC 2047, filters, polls mock server, and redacts password", async () => {
    assert.equal(quoteImapString('pa"ss\\word\r\n'), '"pa\\"ss\\\\word"');
    assert.deepEqual(parseUidSearchResponse("* SEARCH 12 4 19\r\nG0001 OK SEARCH completed\r\n"), [4, 12, 19]);
    assert.deepEqual(parseUidSearchResponse("* SEARCH\r\nG0001 OK SEARCH completed\r\n"), []);
    assert.equal(parseSelectUidNext("* OK [UIDNEXT 42] Predicted next UID\r\n"), 42);
    assert.equal(decodeMimeHeaderWord("=?UTF-8?B?SGVsbG8gV29ybGQ=?="), "Hello World");

    const hdr1 = "From: Alerts <alerts@example.com>\r\nSubject: =?UTF-8?Q?Server_Down_ALERT?=\r\nDate: Mon, 1 Jan 2026 10:00:00 +0000\r\n\r\n";
    const hdr2 = "From: News <news@example.com>\r\nSubject: Weekly\r\n Digest\r\nDate: Mon, 1 Jan 2026 11:00:00 +0000\r\n\r\n";
    const fetchRaw =
      `* 1 FETCH (UID 101 BODY[HEADER.FIELDS (FROM SUBJECT DATE)] {${Buffer.byteLength(hdr1)}}\r\n${hdr1})\r\n` +
      `* 2 FETCH (UID 102 BODY[HEADER.FIELDS (FROM SUBJECT DATE)] {${Buffer.byteLength(hdr2)}}\r\n${hdr2})\r\n` +
      `G0004 OK FETCH completed\r\n`;

    const msgs = parseFetchResponse(fetchRaw);
    assert.equal(msgs.length, 2);
    assert.equal(msgs[0].uid, 101);
    assert.equal(msgs[0].subject, "Server Down ALERT");
    assert.equal(msgs[1].uid, 102);
    assert.equal(msgs[1].subject, "Weekly Digest");

    const filtered = filterImapMessages(msgs, { fromFilter: "alerts@", subjectFilter: "down" });
    assert.equal(filtered.length, 1);
    assert.equal(filtered[0].uid, 101);

    // Mock TCP IMAP server test for baseline + subsequent new email poll
    let mockServer: NetServer | undefined;
    let uids = [10, 11];
    try {
      mockServer = createNetServer((socket) => {
        socket.write("* OK Mock IMAP ready\r\n");
        let buf = "";
        socket.on("data", (chunk) => {
          buf += chunk.toString("utf8");
          let nl: number;
          while ((nl = buf.indexOf("\r\n")) >= 0) {
            const line = buf.slice(0, nl);
            buf = buf.slice(nl + 2);
            const sp = line.indexOf(" ");
            if (sp < 0) continue;
            const tag = line.slice(0, sp);
            const cmd = line.slice(sp + 1);
            if (cmd.startsWith("LOGIN ")) {
              socket.write(`${tag} OK LOGIN ok\r\n`);
            } else if (cmd.startsWith("SELECT ")) {
              socket.write(`* OK [UIDNEXT ${uids[uids.length - 1] + 1}] Next\r\n${tag} OK SELECT ok\r\n`);
            } else if (cmd === "UID SEARCH ALL") {
              socket.write(`* SEARCH ${uids.join(" ")}\r\n${tag} OK SEARCH ok\r\n`);
            } else if (cmd.startsWith("UID SEARCH UID ")) {
              const min = Number(cmd.slice("UID SEARCH UID ".length).split(":")[0]);
              const hits = uids.filter((u) => u >= min);
              socket.write(`* SEARCH${hits.length ? " " + hits.join(" ") : ""}\r\n${tag} OK SEARCH ok\r\n`);
            } else if (cmd.startsWith("UID FETCH ")) {
              const hdr = "From: boss@corp.test\r\nSubject: Invoice ready\r\nDate: Tue, 2 Jan 2026 09:00:00 +0000\r\n\r\n";
              socket.write(
                `* 1 FETCH (UID 12 BODY[HEADER.FIELDS (FROM SUBJECT DATE)] {${Buffer.byteLength(hdr)}}\r\n${hdr})\r\n${tag} OK FETCH ok\r\n`,
              );
            } else if (cmd === "LOGOUT") {
              socket.write(`* BYE bye\r\n${tag} OK LOGOUT ok\r\n`);
              socket.end();
            } else {
              socket.write(`${tag} BAD unknown\r\n`);
            }
          }
        });
      });

      await new Promise<void>((res) => mockServer!.listen(0, "127.0.0.1", () => res()));
      const addr = mockServer.address() as { port: number };

      const base = await pollImap({
        host: "127.0.0.1",
        port: addr.port,
        tls: false,
        username: "user@test",
        password: "secret-value-never-log",
      });
      assert.equal(base.isBaseline, true);
      assert.equal(base.highestUid, 11);
      assert.equal(base.messages.length, 0);

      uids.push(12);
      const next = await pollImap({
        host: "127.0.0.1",
        port: addr.port,
        tls: false,
        username: "user@test",
        password: "secret-value-never-log",
        lastUid: base.highestUid,
        subjectFilter: "invoice",
      });
      assert.equal(next.isBaseline, false);
      assert.equal(next.highestUid, 12);
      assert.equal(next.messages.length, 1);
      assert.equal(next.messages[0].subject, "Invoice ready");

      // Password redaction & preservation on update in CronScheduler
      const dir = mkdtempSync(join(tmpdir(), "gyr-email-redact-"));
      try {
        const scheduler = makeTempScheduler(dir, async () => ({ sessionId: "s-mail", reply: "ok" }));
        const mailJob = scheduler.create({
          name: "Invoice mail",
          prompt: "Summarize invoice",
          trigger_type: "email",
          trigger_config: {
            host: "127.0.0.1",
            port: addr.port,
            tls: false,
            username: "user@test",
            password: "super-secret-imap-password",
            mailbox: "INBOX",
            subject_filter: "invoice",
          },
        });
        assert.equal(mailJob.trigger_summary, "IMAP 127.0.0.1 (INBOX)");
        assert.equal(mailJob.trigger_config?.password, undefined);
        assert.equal(mailJob.trigger_config?.has_password, true);
        assert.ok(!JSON.stringify(scheduler.list()).includes("super-secret-imap-password"));

        // Update without password preserves stored password
        const updated = scheduler.update(mailJob.id, {
          trigger_config: {
            host: "127.0.0.1",
            port: addr.port,
            tls: false,
            username: "user@test",
            mailbox: "Alerts",
            subject_filter: "invoice",
          },
        });
        assert.equal(updated?.trigger_summary, "IMAP 127.0.0.1 (Alerts)");
        assert.equal(updated?.trigger_config?.password, undefined);
        assert.equal(updated?.trigger_config?.has_password, true);

        const polled = await scheduler.checkNow(mailJob.id);
        assert.equal(polled.reason, "baseline");
        scheduler.close();
      } finally {
        rmSync(dir, { recursive: true, force: true });
      }
    } finally {
      await new Promise<void>((res) => (mockServer ? mockServer.close(() => res()) : res()));
    }
  });
});
