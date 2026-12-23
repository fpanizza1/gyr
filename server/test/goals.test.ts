import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import {
  createModels,
  fauxAssistantMessage,
  fauxProvider,
  fauxToolCall,
  getCurrentTools,
} from "@earendil-works/pi-ai";
import { GyrRuntime } from "../src/harness/runtime.js";
import { loadConfig } from "../src/config.js";
import { ProjectStore } from "../src/projects/store.js";
import { create, GoalRunner } from "../src/projects/goals.js";

// Simulate records persisted before manual creation was retired.
function seed(
  db: ProjectStore,
  runner: GoalRunner,
  id: string,
  input: Record<string, unknown>,
) {
  const board = runner.board(id);
  board.goals.push(create(input));
  db.writeBoard(id, board);
  runner.tick();
  return runner.board(id).goals;
}

async function until(check: () => boolean) {
  for (let n = 0; n < 200; n++) {
    if (check()) return;
    await delay(25);
  }
  assert.ok(check());
}
test("real harness plans, works, verifies, records tokens and gates proposals", async (t) => {
  const dir = mkdtempSync(join(tmpdir(), "gyr-goals-"));
  const config = loadConfig({ dataDir: dir, workspaceDir: join(dir, "ws") });
  config.defaultModel = { provider: "faux", modelId: "main" };
  config.cheapModel = { provider: "faux", modelId: "small" };
  const faux = fauxProvider({
    provider: "faux",
    models: [{ id: "main" }, { id: "small" }],
  });
  const seen: string[] = [];
  const offered: string[][] = [];
  faux.setResponses(
    [
      {
        status: "continue",
        criteria: "has report",
        checkpoint: "write report",
        simple: true,
      },
      { status: "done", checkpoint: "written", evidence: "report" },
      {
        status: "done",
        evidence: "read report",
        proposal: "Publish",
        memory: "Report ready",
      },
    ].map((r) => (ctx, opts, state, model) => {
      seen.push(model.id);
      offered.push(getCurrentTools(ctx.messages).map((t) => t.name));
      const msg = fauxAssistantMessage(JSON.stringify(r));
      return msg;
    }),
  );
  const models = createModels();
  models.setProvider(faux.provider);
  const rt = await GyrRuntime.open({ config, models });
  t.after(async () => {
    await rt.close();
    rmSync(dir, { recursive: true, force: true });
  });
  const p = rt.projects.create({ name: "Reports" });
  seed(rt.projects, rt.goals, p.id, { objective: "Write report" });
  const board = () => rt.goals.board(p.id);
  await until(() => ["completed", "blocked"].includes(board().goals[0].status));
  const b = board();
  assert.equal(b.goals[0].status, "completed", JSON.stringify(b));
  const steps = b.history.filter((h) => h.tokens > 0);
  assert.equal(steps.length, 3);
  assert.equal(
    b.used,
    steps.reduce((sum, h) => sum + h.tokens, 0),
  );
  assert.equal(b.used, b.goals[0].used);
  assert.equal(b.memory, "Report ready");
  assert.deepEqual(seen, ["main", "small", "main"]);
  assert.deepEqual(
    offered.map((tools) => tools.includes("write")),
    [false, true, false],
  );
  assert.ok(
    offered.every(
      (tools) => tools.includes("read") && !tools.includes("delegate"),
    ),
  );
  assert.equal(b.goals[1].status, "proposed");
  assert.throws(() =>
    rt.goals.command(p.id, { action: "resume", goal_id: b.goals[1].id }),
  );
});
test("parallel slots, cancellation, triggers, manual, assisted and restart", async (t) => {
  const dir = mkdtempSync(join(tmpdir(), "gyr-runner-"));
  const db = new ProjectStore(join(dir, "test.sqlite"), dir);
  const id = db.create({ name: "Test" }).id;
  const calls: string[] = [];
  const runner = new GoalRunner(
    db,
    async (s) => {
      calls.push(s.prompt);
      s.meter(100);
      await delay(20);
      return JSON.stringify({
        status: "done",
        checkpoint: "ok",
        evidence: "checked",
      });
    },
    () => {},
    () => {},
  );
  t.after(() => {
    runner.close();
    db.close();
    rmSync(dir, { recursive: true, force: true });
  });
  const cmd = (action: string, data = {}) =>
    action === "create"
      ? seed(db, runner, id, data)
      : runner.command(id, { action, ...data }).goals;
  const goals = () => runner.board(id).goals;
  cmd("settings", { parallel: 2 });
  const a = cmd("create", { objective: "First" })[0];
  cmd("create", { objective: "After", dependencies: [a.id] });
  cmd("create", { objective: "Parallel", mode: "assisted" });
  assert.equal(calls.length, 2);
  await until(() => goals()[1].status === "completed");
  assert.equal(goals()[2].status, "blocked");
  cmd("create", { objective: "Watch", trigger: "job.failed" });
  assert.equal(goals()[3].status, "waiting");
  runner.tick("job.failed");
  await until(() => goals()[3].runs === 1);
  assert.equal(goals()[3].status, "waiting");
  cmd("create", { objective: "Weekly", trigger: "0 9 * * 1", mode: "manual" });
  const b = runner.board(id);
  b.goals[4].next = 1;
  db.writeBoard(id, b);
  runner.tick();
  assert.equal(goals()[4].status, "paused");
  cmd("resume", { goal_id: goals()[4].id });
  cmd("pause", { goal_id: goals()[4].id });
  await delay(50);
  assert.equal(goals()[4].status, "paused");
  cmd("cancel", { goal_id: goals()[4].id });
  assert.equal(goals()[4].status, "cancelled");
  cmd("create", { objective: "Limited", budget: 50 });
  await until(() => goals()[5].status === "blocked");
  assert.match(goals()[5].note, /budget/);
  const saved = runner.board(id);
  saved.goals[5].status = "running";
  db.writeBoard(id, saved);
  runner.start();
  assert.match(goals()[5].note, /restart/);
});

test("priority, decision context, loop guard, daily limits and disk recovery", async (t) => {
  const dir = mkdtempSync(join(tmpdir(), "gyr-recovery-"));
  const path = join(dir, "test.sqlite");
  let db = new ProjectStore(path, dir);
  const id = db.create({ name: "Persistent", status: "paused" }).id;
  const calls: string[] = [],
    alerts: string[] = [];
  const runner = new GoalRunner(
    db,
    async (s) => {
      calls.push(s.prompt);
      s.meter(20);
      s.meter(20);
      return calls.length === 1
        ? JSON.stringify({ status: "blocked", question: "Which directory?" })
        : JSON.stringify({ status: "continue", checkpoint: "same" });
    },
    (_, g) => alerts.push(g.note),
    () => {},
  );
  t.after(() => {
    runner.close();
    db.close();
    rmSync(dir, { recursive: true, force: true });
  });
  const cmd = (action: string, data = {}) =>
    action === "create"
      ? seed(db, runner, id, data)
      : runner.command(id, { action, ...data }).goals;
  const goals = () => runner.board(id).goals;
  cmd("settings", { memory: "project rules", daily: 100 });
  cmd("create", { objective: "Later", priority: 1 });
  const high = cmd("create", { objective: "Urgent", priority: 10 })[1];
  db.update(id, { status: "active" });
  runner.tick();
  await until(() => goals()[0].status === "blocked");
  assert.match(calls[0], /Urgent/);
  assert.match(calls[0], /project rules/);
  assert.ok(alerts.includes("Which directory?"));
  assert.equal(runner.board(id).used, 100);
  assert.equal(goals()[1].status, "blocked");
  cmd("resume", { goal_id: high.id, answer: "Reports" });
  assert.match(goals()[1].note, /Daily/);
  cmd("settings", { daily: 500 });
  cmd("resume", { goal_id: high.id });
  await until(() => goals()[1].status === "blocked");
  assert.match(calls.at(-1)!, /Reports/);
  assert.match(goals()[1].note, /No progress/);
  runner.close();
  db.close();
  db = new ProjectStore(path, dir);
  assert.equal(db.readBoard(id)?.goals[1].decision, "Reports");
});

test("work saves an artifact and read-only verification reads it in a fresh session", async (t) => {
  const dir = mkdtempSync(join(tmpdir(), "gyr-artifact-"));
  const config = loadConfig({ dataDir: dir, workspaceDir: join(dir, "ws") });
  config.defaultModel = config.cheapModel = {
    provider: "faux",
    modelId: "main",
  };
  const faux = fauxProvider({ provider: "faux", models: [{ id: "main" }] });
  const models = createModels();
  models.setProvider(faux.provider);
  const rt = await GyrRuntime.open({ config, models });
  t.after(async () => {
    await rt.close();
    rmSync(dir, { recursive: true, force: true });
  });
  const project = rt.projects.create({ name: "Notes" });
  const path = join(project.folder, "report.txt");
  let verification = "";
  faux.setResponses([
    fauxAssistantMessage(
      JSON.stringify({ status: "continue", checkpoint: "Write report.txt" }),
    ),
    fauxAssistantMessage(
      [fauxToolCall("write", { path, content: "proof-of-work-42" })],
      { stopReason: "toolUse" },
    ),
    fauxAssistantMessage(
      JSON.stringify({ status: "done", evidence: "Saved report.txt" }),
    ),
    fauxAssistantMessage([fauxToolCall("read", { path })], {
      stopReason: "toolUse",
    }),
    (ctx) => {
      verification = JSON.stringify(ctx.messages);
      return fauxAssistantMessage(
        JSON.stringify({ status: "done", evidence: "Verified contents" }),
      );
    },
  ]);
  const notifications: string[] = [];
  t.mock.method(rt.push, "pushAll", async (payload) => {
    notifications.push(payload.title);
    return { ok: true, detail: "sent" };
  });
  seed(rt.projects, rt.goals, project.id, { objective: "Save report.txt" });
  const goal = () => rt.goals.board(project.id).goals[0];
  await until(() => ["blocked", "completed"].includes(goal().status));
  assert.equal(goal().status, "completed", goal().note);
  assert.equal(readFileSync(path, "utf8"), "proof-of-work-42");
  assert.match(verification, /proof-of-work-42/);
  assert.deepEqual(notifications, ["Notes · completed"]);
});

test("Wayfinder charts, follows dependencies and waits for a human before handoff", async (t) => {
  const dir = mkdtempSync(join(tmpdir(), "gyr-wayfinder-"));
  const config = loadConfig({ dataDir: dir, workspaceDir: join(dir, "ws") });
  config.defaultModel = { provider: "faux", modelId: "main" };
  const faux = fauxProvider({ provider: "faux", models: [{ id: "main" }] });
  const models = createModels();
  models.setProvider(faux.provider);
  const rt = await GyrRuntime.open({ config, models });
  t.after(async () => {
    await rt.close();
    rmSync(dir, { recursive: true, force: true });
  });
  const p = rt.projects.create({ name: "Reports" });
  const prompts: string[] = [];
  const tools: string[][] = [];
  const resolved = {
    status: "resolve",
    tickets: [],
    fog: [],
    resolution: "Use CSV",
  };
  faux.setResponses(
    [
      { status: "ask", question: "What is the handoff?" },
      {
        status: "chart",
        destination: "Export spec",
        notes: "Local only",
        fog: ["Format"],
        excluded: ["Publishing"],
        tickets: [
          {
            title: "Which format?",
            kind: "grilling",
            requires: ["Supported formats?"],
          },
          { title: "Supported formats?", kind: "research" },
        ],
      },
      {
        ...resolved,
        resolution: "CSV supported",
        tickets: [{ title: "Cycle", kind: "task", requires: ["Cycle"] }],
      },
      { ...resolved, resolution: "CSV supported" },
      resolved,
      { status: "ask", question: "Use CSV?" },
      resolved,
    ].map((r) => (ctx) => {
      prompts.push(JSON.stringify(ctx.messages));
      tools.push(getCurrentTools(ctx.messages).map((t) => t.name));
      return fauxAssistantMessage(JSON.stringify(r));
    }),
  );
  const goal = () => rt.goals.board(p.id).goals[0];
  assert.throws(
    () => rt.goals.command(p.id, { action: "create", objective: "Manual" }),
    /Wayfinder/,
  );
  rt.goals.command(p.id, {
    action: "wayfinder",
    idea: "Export reports",
    mode: "autonomous",
  });
  await until(() => goal().status === "blocked");
  const resume = (answer = "") =>
    rt.goals.command(p.id, { action: "resume", goal_id: goal().id, answer });
  assert.throws(() => resume(), /Answer/);
  resume("A specification");
  await until(() => goal().status === "paused");
  assert.match(prompts[1], /A specification/);
  for (const prompt of prompts) {
    assert.match(prompt, /Goals · read-only planning/);
  }
  assert.equal(goal().map?.tickets.length, 2);
  resume();
  await until(() => goal().status === "blocked");
  assert.match(goal().note, /circular/);
  assert.equal(goal().map?.tickets[1].resolution, undefined);
  resume();
  await until(() => goal().status === "paused");
  assert.equal(goal().map?.tickets[1].resolution, "CSV supported");
  assert.equal(goal().map?.tickets[0].resolution, undefined);
  resume();
  await until(() => goal().status === "blocked");
  assert.match(goal().note, /input first/);
  resume();
  await until(() => goal().map?.question === "Use CSV?");
  resume("Yes please");
  await until(() => goal().status === "completed");
  assert.match(prompts.at(-1)!, /Yes please/);
  assert.ok(
    tools.every(
      (names) =>
        names.includes("read") &&
        !names.some((n) => ["write", "edit", "bash", "delegate"].includes(n)),
    ),
  );
  assert.equal(goal().map?.tickets[0].resolution, "Use CSV");
  assert.deepEqual(goal().map?.excluded, ["Publishing"]);
  assert.equal(goal().phase, "plan");
});
