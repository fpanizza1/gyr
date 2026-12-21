import { exec } from "node:child_process";
import { randomUUID } from "node:crypto";
import { mkdirSync } from "node:fs";
import { dirname } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { promisify } from "node:util";
import type { ModelRef } from "@earendil-works/pi-durable";
import { Cron } from "croner";
import { isSilenceReply, type PushService } from "../push/talaria.js";
import type { CronJob } from "../types.js";
import type { SecretVault } from "../vault.js";

const execAsync = promisify(exec);
const CHECK_CMD_TIMEOUT_MS = 60_000;
const CHECK_CMD_MAX_OUTPUT = 8_000;
const CATCH_UP_WINDOW_MS = 24 * 60 * 60 * 1000;

export interface CronSchedulerDeps {
  vault: SecretVault;
  workspaceDir: string;
  push: PushService;
  runAgentTurn: (job: CronJob) => Promise<{ sessionId: string; reply: string }>;
  catchUpMissed?: boolean;
  onChanged?: (jobId?: string) => void;
}

export interface CreateCronJobInput {
  name: string;
  /** Cron expression (e.g. "0 9 * * *") OR ISO-8601 one-shot timestamp (e.g. "2027-01-25T09:00:00-03:00"). */
  schedule: string;
  prompt: string;
  check_cmd?: string;
  /** When true, runs `check_cmd` and pushes non-empty stdout straight to phone for $0 LLM tokens. */
  script_only?: boolean;
  enabled?: boolean;
  deliver_push?: boolean;
  model?: ModelRef;
}

export interface UpdateCronJobPatch {
  name?: string;
  schedule?: string;
  prompt?: string;
  check_cmd?: string | null;
  script_only?: boolean;
  enabled?: boolean;
  deliver_push?: boolean;
  model?: ModelRef | null;
}

export interface CronRunResult {
  sessionId?: string;
  skipped?: boolean;
  reply?: string;
}

/**
 * Durable cron & one-shot self-wakeup scheduler backed by `node:sqlite` and `croner`.
 * Supports:
 * - Recurring 5/6-field cron expressions AND one-shot ISO-8601 timestamps (auto-disables after firing)
 * - Missed-run catch-up on restart (`catchUpMissed`, default true)
 * - Zero-token `check_cmd` pre-check before waking the LLM
 * - Pure zero-token `script_only` watchdogs (runs `check_cmd`, pushes non-empty output directly)
 */
export class CronScheduler {
  readonly #db: DatabaseSync;
  readonly #deps: CronSchedulerDeps;
  readonly #timers = new Map<string, Cron>();
  readonly #catchUpMissed: boolean;
  #started = false;

  constructor(dbPath: string, deps: CronSchedulerDeps) {
    if (dbPath !== ":memory:") {
      mkdirSync(dirname(dbPath), { recursive: true });
    }
    this.#db = new DatabaseSync(dbPath);
    this.#db.exec("PRAGMA journal_mode = WAL;");
    this.#db.exec("PRAGMA synchronous = NORMAL;");
    this.#deps = deps;
    this.#catchUpMissed = deps.catchUpMissed ?? true;
    this.#migrate();
  }

  #migrate(): void {
    this.#db.exec(`
      CREATE TABLE IF NOT EXISTS cron_jobs (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        schedule TEXT NOT NULL,
        prompt TEXT NOT NULL,
        check_cmd TEXT,
        script_only INTEGER NOT NULL DEFAULT 0,
        one_shot INTEGER NOT NULL DEFAULT 0,
        enabled INTEGER NOT NULL DEFAULT 1,
        deliver_push INTEGER NOT NULL DEFAULT 0,
        model_json TEXT,
        last_run_at INTEGER,
        last_status TEXT,
        last_session_id TEXT,
        created_at INTEGER NOT NULL
      );
    `);

    // Backfill columns on existing databases created before script_only/one_shot existed.
    const cols = new Set(
      (this.#db.prepare(`PRAGMA table_info(cron_jobs)`).all() as Array<{ name: string }>).map((c) => c.name),
    );
    if (!cols.has("script_only")) {
      this.#db.exec(`ALTER TABLE cron_jobs ADD COLUMN script_only INTEGER NOT NULL DEFAULT 0;`);
    }
    if (!cols.has("one_shot")) {
      this.#db.exec(`ALTER TABLE cron_jobs ADD COLUMN one_shot INTEGER NOT NULL DEFAULT 0;`);
    }
  }

  /** Start scheduling all enabled cron jobs and optionally catch up missed runs. */
  start(): void {
    this.#stopAllTimers();
    this.#started = true;
    const now = Date.now();
    for (const job of this.#readAllRows()) {
      if (!job.enabled) continue;
      if (this.#catchUpMissed && shouldCatchUp(job, now)) {
        void this.#executeJob(job).catch(() => {});
        if (job.one_shot) continue;
      }
      this.#armJob(job);
    }
  }

  stop(): void {
    this.#started = false;
    this.#stopAllTimers();
  }

  close(): void {
    this.stop();
    this.#db.close();
  }

  list(): CronJob[] {
    return this.#readAllRows().map((row) => this.#hydrateNextRun(row));
  }

  get(id: string): CronJob | undefined {
    const row = this.#db
      .prepare(`SELECT * FROM cron_jobs WHERE id = ?`)
      .get(id) as Record<string, unknown> | undefined;
    return row ? this.#hydrateNextRun(rowToCronJob(row)) : undefined;
  }

  create(input: CreateCronJobInput): CronJob {
    const name = input.name.trim();
    const schedule = input.schedule.trim();
    const scriptOnly = Boolean(input.script_only);
    const prompt = input.prompt.trim();
    const checkCmd = input.check_cmd?.trim() || null;

    if (!name) throw new Error("Cron job name is required");
    if (!schedule) throw new Error("Cron schedule is required");
    if (scriptOnly && !checkCmd) throw new Error("script_only jobs require check_cmd");
    if (!scriptOnly && !prompt) throw new Error("Cron prompt is required");

    const oneShot = isOneShotSchedule(schedule);
    validateSchedule(schedule, oneShot);

    const id = randomUUID().replace(/-/g, "").slice(0, 12);
    const enabled = input.enabled ?? true;
    const deliverPush = input.deliver_push ?? false;
    const modelJson = input.model ? JSON.stringify(input.model) : null;
    const createdAt = Date.now();

    this.#db
      .prepare(
        `INSERT INTO cron_jobs (id, name, schedule, prompt, check_cmd, script_only, one_shot, enabled, deliver_push, model_json, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
      )
      .run(
        id,
        name,
        schedule,
        prompt,
        checkCmd,
        scriptOnly ? 1 : 0,
        oneShot ? 1 : 0,
        enabled ? 1 : 0,
        deliverPush ? 1 : 0,
        modelJson,
        createdAt,
      );

    const created = this.get(id)!;
    if (this.#started && created.enabled) {
      this.#armJob(created);
    }
    this.#deps.onChanged?.(id);
    return this.get(id)!;
  }

  update(id: string, patch: UpdateCronJobPatch): CronJob | undefined {
    const existing = this.#db
      .prepare(`SELECT * FROM cron_jobs WHERE id = ?`)
      .get(id) as Record<string, unknown> | undefined;
    if (!existing) return undefined;

    const current = rowToCronJob(existing);
    const name = patch.name !== undefined ? patch.name.trim() : current.name;
    const schedule = patch.schedule !== undefined ? patch.schedule.trim() : current.schedule;
    const scriptOnly = patch.script_only !== undefined ? patch.script_only : Boolean(current.script_only);
    const prompt = patch.prompt !== undefined ? patch.prompt.trim() : current.prompt;
    const checkCmd =
      patch.check_cmd === null
        ? null
        : patch.check_cmd !== undefined
          ? patch.check_cmd.trim() || null
          : current.check_cmd ?? null;

    if (!name) throw new Error("Cron job name cannot be empty");
    if (!schedule) throw new Error("Cron schedule cannot be empty");
    if (scriptOnly && !checkCmd) throw new Error("script_only jobs require check_cmd");
    if (!scriptOnly && !prompt) throw new Error("Cron prompt cannot be empty");

    const oneShot = isOneShotSchedule(schedule);
    if (patch.schedule !== undefined) validateSchedule(schedule, oneShot);

    const enabled = patch.enabled !== undefined ? patch.enabled : current.enabled;
    const deliverPush = patch.deliver_push !== undefined ? patch.deliver_push : current.deliver_push;
    const modelJson =
      patch.model === null
        ? null
        : patch.model !== undefined
          ? JSON.stringify(patch.model)
          : current.model
            ? JSON.stringify(current.model)
            : null;

    this.#db
      .prepare(
        `UPDATE cron_jobs
         SET name = ?, schedule = ?, prompt = ?, check_cmd = ?, script_only = ?, one_shot = ?, enabled = ?, deliver_push = ?, model_json = ?
         WHERE id = ?`,
      )
      .run(
        name,
        schedule,
        prompt,
        checkCmd,
        scriptOnly ? 1 : 0,
        oneShot ? 1 : 0,
        enabled ? 1 : 0,
        deliverPush ? 1 : 0,
        modelJson,
        id,
      );

    this.#stopTimer(id);
    const updated = this.get(id)!;
    if (this.#started && updated.enabled) {
      this.#armJob(updated);
    }
    this.#deps.onChanged?.(id);
    return this.get(id)!;
  }

  delete(id: string): boolean {
    this.#stopTimer(id);
    const res = this.#db.prepare(`DELETE FROM cron_jobs WHERE id = ?`).run(id);
    if (res.changes > 0) {
      this.#deps.onChanged?.(id);
      return true;
    }
    return false;
  }

  /** Run a job immediately (including zero-token `check_cmd` / `script_only` handling). */
  async runNow(id: string): Promise<CronRunResult> {
    const job = this.get(id);
    if (!job) throw new Error(`Cron job "${id}" not found`);
    return this.#executeJob(job);
  }

  async #executeJob(job: CronJob): Promise<CronRunResult> {
    const now = Date.now();
    let promptToRun = job.prompt;

    if (job.one_shot) {
      // Auto-disable one-shot jobs once fired so restarts never re-trigger them.
      this.#db.prepare(`UPDATE cron_jobs SET enabled = 0 WHERE id = ?`).run(job.id);
      this.#stopTimer(job.id);
    }

    if (job.check_cmd && job.check_cmd.trim()) {
      const checkOut = await this.#runCheckCmd(job.check_cmd);
      if (checkOut === null) {
        this.#recordRun(job.id, now, "skipped (check_cmd)", undefined);
        return { skipped: true };
      }
      const clipped =
        checkOut.length > CHECK_CMD_MAX_OUTPUT
          ? `${checkOut.slice(0, CHECK_CMD_MAX_OUTPUT)}\n...[truncated]`
          : checkOut;

      // Pure zero-token watchdog: push stdout straight to phone without waking any LLM.
      if (job.script_only) {
        this.#recordRun(job.id, now, "ok (script_only)", undefined);
        if (job.deliver_push && !isSilenceReply(clipped)) {
          await this.#deps.push.pushAll({
            kind: "cron",
            title: job.name,
            body: clipped,
            job_id: job.id,
          });
        }
        return { reply: clipped };
      }

      promptToRun = `${job.prompt}\n\n[check_cmd output]\n${clipped}`;
    } else if (job.script_only) {
      this.#recordRun(job.id, now, "skipped (no check_cmd)", undefined);
      return { skipped: true };
    }

    try {
      const { sessionId, reply } = await this.#deps.runAgentTurn({
        ...job,
        prompt: promptToRun,
      });

      this.#recordRun(job.id, now, "ok", sessionId);

      if (job.deliver_push && reply.trim() && !isSilenceReply(reply)) {
        await this.#deps.push.pushAll({
          kind: "cron",
          title: job.name,
          body: reply,
          job_id: job.id,
          session: sessionId,
        });
      }

      return { sessionId, reply };
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      this.#recordRun(job.id, now, `error: ${msg.slice(0, 200)}`, undefined);
      throw err;
    }
  }

  async #runCheckCmd(cmd: string): Promise<string | null> {
    try {
      const { stdout } = await execAsync(cmd, {
        cwd: this.#deps.workspaceDir,
        env: this.#deps.vault.sanitizedShellEnv(),
        timeout: CHECK_CMD_TIMEOUT_MS,
        maxBuffer: 1024 * 1024,
      });
      const trimmed = stdout.trim();
      return trimmed.length > 0 ? trimmed : null;
    } catch {
      return null;
    }
  }

  #recordRun(id: string, runAt: number, status: string, sessionId: string | undefined): void {
    if (sessionId !== undefined) {
      this.#db
        .prepare(`UPDATE cron_jobs SET last_run_at = ?, last_status = ?, last_session_id = ? WHERE id = ?`)
        .run(runAt, status, sessionId, id);
    } else {
      this.#db
        .prepare(`UPDATE cron_jobs SET last_run_at = ?, last_status = ? WHERE id = ?`)
        .run(runAt, status, id);
    }
    this.#deps.onChanged?.(id);
  }

  #armJob(job: CronJob): void {
    this.#stopTimer(job.id);
    const target: string | Date = job.one_shot ? new Date(job.schedule) : job.schedule;
    if (target instanceof Date && target.getTime() <= Date.now()) {
      return;
    }
    const timer = new Cron(
      target,
      {
        name: job.id,
        protect: true,
        unref: true,
        catch: () => {
          // Errors are already recorded inside #executeJob.
        },
      },
      async () => {
        const latest = this.get(job.id);
        if (!latest || !latest.enabled) return;
        await this.#executeJob(latest);
      },
    );
    this.#timers.set(job.id, timer);
  }

  #stopTimer(id: string): void {
    const existing = this.#timers.get(id);
    if (existing) {
      existing.stop();
      this.#timers.delete(id);
    }
  }

  #stopAllTimers(): void {
    for (const timer of this.#timers.values()) {
      timer.stop();
    }
    this.#timers.clear();
  }

  #readAllRows(): CronJob[] {
    const rows = this.#db
      .prepare(`SELECT * FROM cron_jobs ORDER BY created_at ASC`)
      .all() as Array<Record<string, unknown>>;
    return rows.map(rowToCronJob);
  }

  #hydrateNextRun(job: CronJob): CronJob {
    if (!job.enabled) return { ...job, next_run_at: undefined };
    if (job.one_shot) {
      const ts = Date.parse(job.schedule);
      return { ...job, next_run_at: Number.isFinite(ts) && ts > Date.now() ? ts : undefined };
    }
    const active = this.#timers.get(job.id);
    if (active) {
      const next = active.nextRun();
      return { ...job, next_run_at: next ? next.getTime() : undefined };
    }
    try {
      const probe = new Cron(job.schedule, { paused: true });
      const next = probe.nextRun();
      probe.stop();
      return { ...job, next_run_at: next ? next.getTime() : undefined };
    } catch {
      return { ...job, next_run_at: undefined };
    }
  }
}

export function isOneShotSchedule(schedule: string): boolean {
  const s = schedule.trim();
  return /^\d{4}-\d{2}-\d{2}(?:[T ]\d{2}:\d{2}(?::\d{2})?(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?)?$/.test(s);
}

function validateSchedule(schedule: string, oneShot: boolean): void {
  if (oneShot) {
    const ts = Date.parse(schedule);
    if (!Number.isFinite(ts)) throw new Error(`Invalid one-shot ISO timestamp: "${schedule}"`);
    return;
  }
  const probe = new Cron(schedule, { paused: true });
  probe.stop();
}

function shouldCatchUp(job: CronJob, now: number): boolean {
  if (job.one_shot) {
    const due = Date.parse(job.schedule);
    return Number.isFinite(due) && due <= now && job.last_run_at === undefined;
  }
  const since = Math.max(job.last_run_at ?? job.created_at, now - CATCH_UP_WINDOW_MS);
  if (now - since < 60_000) return false;
  try {
    const probe = new Cron(job.schedule, { paused: true });
    const nextAfterSince = probe.nextRun(new Date(since + 1000));
    probe.stop();
    return nextAfterSince !== null && nextAfterSince.getTime() <= now;
  } catch {
    return false;
  }
}

function rowToCronJob(row: Record<string, unknown>): CronJob {
  let model: ModelRef | undefined;
  if (typeof row.model_json === "string" && row.model_json) {
    try {
      const parsed = JSON.parse(row.model_json) as unknown;
      if (
        parsed &&
        typeof parsed === "object" &&
        typeof (parsed as Record<string, unknown>).provider === "string" &&
        typeof (parsed as Record<string, unknown>).modelId === "string"
      ) {
        model = {
          provider: String((parsed as Record<string, unknown>).provider),
          modelId: String((parsed as Record<string, unknown>).modelId),
        };
      }
    } catch {
      model = undefined;
    }
  }

  return {
    id: String(row.id),
    name: String(row.name),
    schedule: String(row.schedule),
    prompt: String(row.prompt),
    ...(typeof row.check_cmd === "string" && row.check_cmd ? { check_cmd: row.check_cmd } : {}),
    ...(row.script_only ? { script_only: true } : {}),
    ...(row.one_shot ? { one_shot: true } : {}),
    enabled: Boolean(row.enabled),
    deliver_push: Boolean(row.deliver_push),
    ...(model ? { model } : {}),
    ...(typeof row.last_run_at === "number" ? { last_run_at: row.last_run_at } : {}),
    ...(typeof row.last_status === "string" ? { last_status: row.last_status } : {}),
    ...(typeof row.last_session_id === "string" ? { last_session_id: row.last_session_id } : {}),
    created_at: Number(row.created_at),
  };
}
