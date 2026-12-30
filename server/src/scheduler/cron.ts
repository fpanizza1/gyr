import { exec } from "node:child_process";
import { createHash, randomBytes, randomUUID, timingSafeEqual } from "node:crypto";
import { existsSync, mkdirSync, watch, type FSWatcher } from "node:fs";
import { homedir } from "node:os";
import { dirname, extname, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { promisify } from "node:util";
import type { ModelRef } from "@earendil-works/pi-durable";
import { Cron } from "croner";
import { isSilenceReply, type PushService } from "../push/talaria.js";
import type { CronJob, TriggerType } from "../types.js";
import type { SecretVault } from "../vault.js";
import { pollImap } from "./imap.js";

const execAsync = promisify(exec);
const CHECK_CMD_TIMEOUT_MS = 60_000;
const CHECK_CMD_MAX_OUTPUT = 8_000;
const HTTP_FETCH_TIMEOUT_MS = 15_000;
const HTTP_EXCERPT_MAX_CHARS = 2_000;
const CATCH_UP_WINDOW_MS = 24 * 60 * 60 * 1000;
const DEFAULT_HTTP_INTERVAL_S = 900;
const MIN_HTTP_INTERVAL_S = 30;
const DEFAULT_CMD_INTERVAL_S = 300;
const MIN_CMD_INTERVAL_S = 10;
const DEFAULT_EMAIL_INTERVAL_S = 300;
const MIN_EMAIL_INTERVAL_S = 30;
const DEFAULT_FILE_DEBOUNCE_MS = 1_000;
const SERVER_STARTED_DELAY_MS = 50;
const MAX_FEED_SEEN_IDS = 500;
/** Run-log rows kept per automation; older rows are dropped as new ones arrive. */
const MAX_RUNS_PER_JOB = 200;
/** Characters of a run's output kept for the history view. */
const RUN_DETAIL_MAX = 2_000;

/** Readable status for a poll check that produced no run, keyed by the skip reason. */
const SKIP_LABELS: Record<string, string> = {
  cooldown: "skipped (cooldown)",
  check_cmd: "skipped (check_cmd)",
  no_check_cmd: "skipped (no check_cmd)",
  not_modified: "skipped (not modified)",
  no_new_items: "skipped (no new items)",
  unchanged: "skipped (unchanged)",
  no_output: "skipped (no output)",
  exit_zero: "skipped (exit zero)",
  no_new_mail: "skipped (no new mail)",
  baseline: "baseline",
  missing_url: "error: missing url",
  missing_command: "error: missing command",
  missing_credentials: "error: missing IMAP credentials",
  fetch_error: "error: fetch failed",
  imap_error: "error: IMAP failed",
};

export const VALID_TRIGGER_TYPES: ReadonlySet<TriggerType> = new Set([
  "schedule",
  "webhook",
  "http_watch",
  "file_watch",
  "command_watch",
  "event",
  "email",
]);

export type AutomationEventName =
  | "server.started"
  | "job.failed"
  | "job.succeeded"
  | "session.completed";

const VALID_EVENT_NAMES: ReadonlySet<AutomationEventName> = new Set([
  "server.started",
  "job.failed",
  "job.succeeded",
  "session.completed",
]);

const VALID_HTTP_MODES = new Set(["auto", "hash", "rss"]);
const VALID_CMD_MATCHES = new Set(["non_empty", "non_zero", "changed"]);

export interface CronSchedulerDeps {
  vault: SecretVault;
  workspaceDir: string;
  push: PushService;
  runAgentTurn: (job: CronJob) => Promise<{ sessionId: string; reply: string }>;
  catchUpMissed?: boolean;
  onEvent?: (event: AutomationEventName) => void;
  onChanged?: (jobId?: string) => void;
}

export interface CreateCronJobInput {
  name: string;
  /** Cron expression (e.g. "0 9 * * *") OR ISO-8601 one-shot timestamp. Optional for non-schedule triggers. */
  schedule?: string;
  prompt: string;
  check_cmd?: string;
  /** When true, runs `check_cmd` (or `command_watch.command`) and pushes non-empty stdout straight to phone for $0 LLM tokens. */
  script_only?: boolean;
  enabled?: boolean;
  deliver_push?: boolean;
  model?: ModelRef;
  trigger_type?: TriggerType;
  trigger_config?: Record<string, unknown>;
  cooldown_seconds?: number;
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
  trigger_type?: TriggerType;
  trigger_config?: Record<string, unknown> | null;
  cooldown_seconds?: number;
}

export interface WebhookInput {
  secret?: string;
  payload?: unknown;
  headers?: Record<string, string | string[] | undefined>;
}

export interface WebhookResult {
  ok: boolean;
  status: number;
  triggered?: boolean;
  skipped?: "filter" | "cooldown" | "disabled";
  job_id?: string;
  error?: string;
}

export interface CronRunResult {
  sessionId?: string;
  skipped?: boolean;
  reason?: string;
  reply?: string;
}

/** One row of an automation's run history: a run, a skipped check, or an error. */
export interface CronRun {
  id: number;
  job_id: string;
  started_at: number;
  status: string;
  detail?: string;
  session_id?: string;
  /** What started it: `schedule`, `manual`, `webhook`, `event`, `http_watch`, `command_watch`, `file_watch`, `email`. */
  source?: string;
}

interface InternalCronJob {
  id: string;
  name: string;
  schedule: string;
  prompt: string;
  check_cmd?: string;
  script_only: boolean;
  one_shot: boolean;
  enabled: boolean;
  deliver_push: boolean;
  model?: ModelRef;
  last_run_at?: number;
  last_status?: string;
  last_session_id?: string;
  created_at: number;
  trigger_type: TriggerType;
  trigger_config: Record<string, unknown>;
  trigger_state: Record<string, unknown>;
  cooldown_seconds: number;
}

interface ExecuteOptions {
  triggerContext?: string;
  triggerPayload?: string;
  manual?: boolean;
  /** If triggered directly by an internal event, used for cascade recursion guards. */
  causedByEvent?: AutomationEventName;
  /** Run-log source label; defaults to `manual` or the job's trigger type. */
  source?: string;
}

interface FeedItem {
  id: string;
  title: string;
  link: string;
}

/**
 * Durable multi-trigger Automations engine backed by `node:sqlite` and `croner`.
 * Backward-compatible with legacy `cron_jobs` tables and `cron.*` RPCs.
 * Supports 7 trigger types: schedule, webhook, http_watch, file_watch, command_watch, event, email.
 */
export class CronScheduler {
  readonly #db: DatabaseSync;
  readonly #deps: CronSchedulerDeps;
  readonly #timers = new Map<string, Cron>();
  readonly #intervals = new Map<string, NodeJS.Timeout>();
  readonly #watchers = new Map<string, FSWatcher>();
  readonly #fileDebounceTimers = new Map<string, NodeJS.Timeout>();
  readonly #filePendingPaths = new Map<string, Set<string>>();
  readonly #catchUpMissed: boolean;
  #startedTimer?: NodeJS.Timeout;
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
        created_at INTEGER NOT NULL,
        trigger_type TEXT NOT NULL DEFAULT 'schedule',
        trigger_config_json TEXT,
        trigger_state_json TEXT,
        cooldown_seconds INTEGER NOT NULL DEFAULT 0
      );
    `);

    // One row per run (or skipped check) so the app can show a full history, including jobs that
    // never wake an agent (script_only) and poll triggers that find nothing.
    this.#db.exec(`
      CREATE TABLE IF NOT EXISTS cron_runs (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        job_id TEXT NOT NULL,
        started_at INTEGER NOT NULL,
        status TEXT NOT NULL,
        detail TEXT,
        session_id TEXT,
        source TEXT
      );
      CREATE INDEX IF NOT EXISTS cron_runs_by_job ON cron_runs (job_id, id DESC);
    `);

    const cols = new Set(
      (this.#db.prepare(`PRAGMA table_info(cron_jobs)`).all() as Array<{ name: string }>).map((c) => c.name),
    );
    if (!cols.has("script_only")) {
      this.#db.exec(`ALTER TABLE cron_jobs ADD COLUMN script_only INTEGER NOT NULL DEFAULT 0;`);
    }
    if (!cols.has("one_shot")) {
      this.#db.exec(`ALTER TABLE cron_jobs ADD COLUMN one_shot INTEGER NOT NULL DEFAULT 0;`);
    }
    if (!cols.has("trigger_type")) {
      this.#db.exec(`ALTER TABLE cron_jobs ADD COLUMN trigger_type TEXT NOT NULL DEFAULT 'schedule';`);
    }
    if (!cols.has("trigger_config_json")) {
      this.#db.exec(`ALTER TABLE cron_jobs ADD COLUMN trigger_config_json TEXT;`);
    }
    if (!cols.has("trigger_state_json")) {
      this.#db.exec(`ALTER TABLE cron_jobs ADD COLUMN trigger_state_json TEXT;`);
    }
    if (!cols.has("cooldown_seconds")) {
      this.#db.exec(`ALTER TABLE cron_jobs ADD COLUMN cooldown_seconds INTEGER NOT NULL DEFAULT 0;`);
    }
  }

  /** Start scheduling all enabled automations and emit `server.started` shortly afterward. */
  start(): void {
    this.#stopAllTriggers();
    this.#started = true;
    const now = Date.now();
    for (const job of this.#readAllRows()) {
      if (!job.enabled) continue;
      if (job.trigger_type === "schedule" && this.#catchUpMissed && shouldCatchUp(job, now)) {
        void this.#executeJob(job).catch(() => {});
        if (job.one_shot) continue;
      }
      this.#armJob(job);
    }

    this.#startedTimer = setTimeout(() => {
      this.#startedTimer = undefined;
      if (this.#started) {
        this.emitEvent("server.started", { at: Date.now() });
      }
    }, SERVER_STARTED_DELAY_MS);
    this.#startedTimer.unref();
  }

  stop(): void {
    this.#started = false;
    if (this.#startedTimer) {
      clearTimeout(this.#startedTimer);
      this.#startedTimer = undefined;
    }
    this.#stopAllTriggers();
  }

  close(): void {
    this.stop();
    this.#db.close();
  }

  list(): CronJob[] {
    return this.#readAllRows().map((row) => this.#hydratePublicJob(row));
  }

  get(id: string): CronJob | undefined {
    const internal = this.#readRow(id);
    return internal ? this.#hydratePublicJob(internal) : undefined;
  }

  create(input: CreateCronJobInput): CronJob {
    const name = input.name.trim();
    const triggerType = normalizeTriggerType(input.trigger_type);
    const schedule = (input.schedule ?? "").trim();
    const scriptOnly = Boolean(input.script_only);
    const prompt = (input.prompt ?? "").trim();
    const checkCmd = input.check_cmd?.trim() || null;
    const cooldownSeconds = normalizeCooldown(input.cooldown_seconds);

    if (!name) throw new Error("Job name is required");
    if (triggerType === "schedule") {
      if (!schedule) throw new Error("Cron schedule is required");
      if (scriptOnly && !checkCmd) throw new Error("script_only jobs require check_cmd");
    } else if (triggerType === "command_watch") {
      if (scriptOnly && !checkCmd && !asNonEmptyString(input.trigger_config?.command)) {
        throw new Error("script_only command_watch requires command");
      }
    } else if (scriptOnly && !checkCmd) {
      throw new Error("script_only jobs require check_cmd");
    }
    if (!scriptOnly && !prompt) throw new Error("Job prompt is required");

    const oneShot = triggerType === "schedule" && schedule ? isOneShotSchedule(schedule) : false;
    if (triggerType === "schedule") {
      validateSchedule(schedule, oneShot);
    }

    const id = randomUUID().replace(/-/g, "").slice(0, 12);
    const triggerConfig = this.#normalizeTriggerConfig(triggerType, input.trigger_config, {}, name, id);
    const enabled = input.enabled ?? true;
    const deliverPush = input.deliver_push ?? false;
    const modelJson = input.model ? JSON.stringify(input.model) : null;
    const createdAt = Date.now();

    this.#db
      .prepare(
        `INSERT INTO cron_jobs
         (id, name, schedule, prompt, check_cmd, script_only, one_shot, enabled, deliver_push, model_json, created_at, trigger_type, trigger_config_json, trigger_state_json, cooldown_seconds)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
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
        triggerType,
        Object.keys(triggerConfig).length > 0 ? JSON.stringify(triggerConfig) : null,
        null,
        cooldownSeconds,
      );

    const created = this.#readRow(id)!;
    if (this.#started && created.enabled) {
      this.#armJob(created);
    }
    this.#deps.onChanged?.(id);
    return this.#hydratePublicJob(created);
  }

  update(id: string, patch: UpdateCronJobPatch): CronJob | undefined {
    const current = this.#readRow(id);
    if (!current) return undefined;

    const triggerType = patch.trigger_type !== undefined ? normalizeTriggerType(patch.trigger_type) : current.trigger_type;
    const name = patch.name !== undefined ? patch.name.trim() : current.name;
    const schedule = patch.schedule !== undefined ? patch.schedule.trim() : current.schedule;
    const scriptOnly = patch.script_only !== undefined ? patch.script_only : current.script_only;
    const prompt = patch.prompt !== undefined ? patch.prompt.trim() : current.prompt;
    const checkCmd =
      patch.check_cmd === null
        ? null
        : patch.check_cmd !== undefined
          ? patch.check_cmd.trim() || null
          : current.check_cmd ?? null;
    const cooldownSeconds =
      patch.cooldown_seconds !== undefined ? normalizeCooldown(patch.cooldown_seconds) : current.cooldown_seconds;

    if (!name) throw new Error("Job name cannot be empty");
    if (triggerType === "schedule") {
      if (!schedule) throw new Error("Cron schedule cannot be empty");
      if (scriptOnly && !checkCmd) throw new Error("script_only jobs require check_cmd");
    }

    const oneShot = triggerType === "schedule" && schedule ? isOneShotSchedule(schedule) : false;
    if (triggerType === "schedule" && (patch.schedule !== undefined || patch.trigger_type !== undefined)) {
      validateSchedule(schedule, oneShot);
    }

    const rawNextConfig =
      patch.trigger_config === null
        ? {}
        : patch.trigger_config !== undefined
          ? patch.trigger_config
          : current.trigger_config;
    const existingForMerge = patch.trigger_type !== undefined && patch.trigger_type !== current.trigger_type ? {} : current.trigger_config;
    const triggerConfig = this.#normalizeTriggerConfig(triggerType, rawNextConfig, existingForMerge, name, id);

    if (triggerType === "command_watch" && scriptOnly && !checkCmd && !asNonEmptyString(triggerConfig.command)) {
      throw new Error("script_only command_watch requires command");
    } else if (triggerType !== "schedule" && triggerType !== "command_watch" && scriptOnly && !checkCmd) {
      throw new Error("script_only jobs require check_cmd");
    }
    if (!scriptOnly && !prompt) throw new Error("Job prompt cannot be empty");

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
    const resetState = patch.trigger_type !== undefined && patch.trigger_type !== current.trigger_type;

    this.#db
      .prepare(
        `UPDATE cron_jobs
         SET name = ?, schedule = ?, prompt = ?, check_cmd = ?, script_only = ?, one_shot = ?, enabled = ?, deliver_push = ?, model_json = ?,
             trigger_type = ?, trigger_config_json = ?, trigger_state_json = ?, cooldown_seconds = ?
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
        triggerType,
        Object.keys(triggerConfig).length > 0 ? JSON.stringify(triggerConfig) : null,
        resetState ? null : Object.keys(current.trigger_state).length > 0 ? JSON.stringify(current.trigger_state) : null,
        cooldownSeconds,
        id,
      );

    this.#stopTrigger(id);
    const updated = this.#readRow(id)!;
    if (this.#started && updated.enabled) {
      this.#armJob(updated);
    }
    this.#deps.onChanged?.(id);
    return this.#hydratePublicJob(updated);
  }

  delete(id: string): boolean {
    this.#stopTrigger(id);
    const res = this.#db.prepare(`DELETE FROM cron_jobs WHERE id = ?`).run(id);
    if (res.changes > 0) {
      this.#db.prepare(`DELETE FROM cron_runs WHERE job_id = ?`).run(id);
      this.#deps.onChanged?.(id);
      return true;
    }
    return false;
  }

  /** Run any automation immediately (bypassing cooldown) across all 7 trigger types. */
  async runNow(id: string): Promise<CronRunResult> {
    const job = this.#readRow(id);
    if (!job) throw new Error(`Job "${id}" not found`);
    if (job.trigger_type === "command_watch" && job.script_only && !job.check_cmd) {
      return this.#pollCommandWatch(job, { manual: true });
    }
    return this.#executeJob(job, { manual: true });
  }

  /**
   * Manually run a single poll check for `http_watch`, `command_watch`, or `email`.
   * Respects persisted trigger state (baselines/ETags/UIDs) and cooldown guard.
   */
  async checkNow(id: string): Promise<CronRunResult> {
    const job = this.#readRow(id);
    if (!job) throw new Error(`Job "${id}" not found`);
    switch (job.trigger_type) {
      case "http_watch":
        return this.#pollHttpWatch(job);
      case "command_watch":
        return this.#pollCommandWatch(job);
      case "email":
        return this.#pollEmail(job);
      default:
        return this.#executeJob(job, { manual: false });
    }
  }

  /** Handle an inbound webhook request for `POST /api/hooks/:slug`. */
  handleWebhook(slug: string, input: WebhookInput): WebhookResult {
    const normalizedSlug = slug.trim().toLowerCase();
    const job = this.#readAllRows().find(
      (j) =>
        j.trigger_type === "webhook" &&
        typeof j.trigger_config.slug === "string" &&
        j.trigger_config.slug.toLowerCase() === normalizedSlug,
    );
    if (!job) {
      return { ok: false, status: 404, error: `Unknown webhook slug: ${slug}` };
    }

    const expectedSecret = typeof job.trigger_config.secret === "string" ? job.trigger_config.secret : "";
    const providedSecret = input.secret?.trim() ?? "";
    if (!expectedSecret || !providedSecret || !safeEqual(providedSecret, expectedSecret)) {
      return { ok: false, status: 401, error: "Unauthorized webhook secret" };
    }

    if (!job.enabled) {
      return { ok: true, status: 202, skipped: "disabled", job_id: job.id };
    }

    const filter = asNonEmptyString(job.trigger_config.filter);
    if (filter && !matchesWebhookFilter(filter, input.payload)) {
      return { ok: true, status: 202, skipped: "filter", job_id: job.id };
    }

    if (this.#isInCooldown(job, Date.now())) {
      this.#recordStatus(job.id, "skipped (cooldown)", { detail: `webhook ${slug}`, source: "webhook" });
      return { ok: true, status: 202, skipped: "cooldown", job_id: job.id };
    }

    const payloadText = serializePayload(input.payload);
    const clipped = clipText(payloadText, CHECK_CMD_MAX_OUTPUT);

    // Stamp last_run_at synchronously to guard against back-to-back webhook races before async turn settles.
    this.#recordRun(job.id, Date.now(), "triggered (webhook)", undefined, { detail: clipped, source: "webhook" });

    void this.#executeJob(job, {
      triggerContext: `[webhook payload]\n${clipped}`,
      triggerPayload: clipped,
      manual: true, // cooldown already checked & stamped above
      source: "webhook",
    }).catch(() => {});

    return { ok: true, status: 202, triggered: true, job_id: job.id };
  }

  /** Emit an internal Gyr lifecycle event to matching `event` automations. */
  emitEvent(eventName: AutomationEventName, detail?: Record<string, unknown>): void {
    this.#deps.onEvent?.(eventName);
    const sourceJobId = typeof detail?.job_id === "string" ? detail.job_id : undefined;
    const sourceEvent = typeof detail?.source_event === "string" ? detail.source_event : undefined;

    // Never let a `job.failed` handler trigger another `job.failed` cascade.
    if (eventName === "job.failed" && sourceEvent === "job.failed") {
      return;
    }

    const jobs = this.#readAllRows();
    for (const job of jobs) {
      if (!job.enabled || job.trigger_type !== "event") continue;
      if (job.trigger_config.event !== eventName) continue;

      const filterJobId = asNonEmptyString(job.trigger_config.filter_job_id);
      if (filterJobId && sourceJobId !== filterJobId) continue;

      // Recursion guard: never let a job trigger itself.
      if (sourceJobId && sourceJobId === job.id) continue;

      const payloadText = clipText(serializePayload(detail ?? {}), CHECK_CMD_MAX_OUTPUT);
      void this.#executeJob(job, {
        triggerContext: `[event: ${eventName}]\n${payloadText}`,
        triggerPayload: payloadText,
        causedByEvent: eventName,
        source: "event",
      }).catch(() => {});
    }
  }

  async #executeJob(job: InternalCronJob, options?: ExecuteOptions): Promise<CronRunResult> {
    const now = Date.now();
    const manual = Boolean(options?.manual);

    if (!manual && this.#isInCooldown(job, now)) {
      this.#recordStatus(job.id, "skipped (cooldown)", { source: options?.source });
      return { skipped: true, reason: "cooldown" };
    }

    const source = options?.source ?? (manual ? "manual" : job.trigger_type);

    if (job.one_shot) {
      this.#db.prepare(`UPDATE cron_jobs SET enabled = 0 WHERE id = ?`).run(job.id);
      this.#stopTrigger(job.id);
    }

    // Reserve cooldown window immediately so concurrent triggers cannot slip past it.
    this.#db.prepare(`UPDATE cron_jobs SET last_run_at = ? WHERE id = ?`).run(now, job.id);

    const sections: string[] = [];
    if (job.prompt) sections.push(job.prompt);
    if (options?.triggerContext) sections.push(options.triggerContext);

    if (job.check_cmd && job.check_cmd.trim()) {
      const checkOut = await this.#runCheckCmd(job.check_cmd, options?.triggerPayload);
      if (checkOut === null) {
        this.#recordRun(job.id, now, "skipped (check_cmd)", undefined, {
          detail: "check_cmd printed nothing or exited non-zero",
          source,
        });
        return { skipped: true, reason: "check_cmd" };
      }
      const clipped = clipText(checkOut, CHECK_CMD_MAX_OUTPUT);

      if (job.script_only) {
        this.#recordRun(job.id, now, "ok (script_only)", undefined, { detail: clipped, source });
        if (job.deliver_push && !isSilenceReply(clipped)) {
          await this.#deps.push.pushAll({
            kind: "cron",
            title: job.name,
            body: clipped,
            job_id: job.id,
          });
        }
        this.emitEvent("job.succeeded", {
          job_id: job.id,
          name: job.name,
          script_only: true,
          source_event: options?.causedByEvent,
        });
        return { reply: clipped };
      }

      sections.push(`[check_cmd output]\n${clipped}`);
    } else if (job.script_only) {
      if (options?.triggerPayload) {
        const clipped = clipText(options.triggerPayload, CHECK_CMD_MAX_OUTPUT);
        this.#recordRun(job.id, now, "ok (script_only)", undefined, { detail: clipped, source });
        if (job.deliver_push && !isSilenceReply(clipped)) {
          await this.#deps.push.pushAll({
            kind: "cron",
            title: job.name,
            body: clipped,
            job_id: job.id,
          });
        }
        this.emitEvent("job.succeeded", {
          job_id: job.id,
          name: job.name,
          script_only: true,
          source_event: options?.causedByEvent,
        });
        return { reply: clipped };
      }
      this.#recordRun(job.id, now, "skipped (no check_cmd)", undefined, { source });
      return { skipped: true, reason: "no_check_cmd" };
    }

    const promptToRun = sections.join("\n\n");
    const publicJob = this.#hydratePublicJob(job);

    try {
      const { sessionId, reply } = await this.#deps.runAgentTurn({
        ...publicJob,
        prompt: promptToRun,
      });

      this.#recordRun(job.id, now, "ok", sessionId, { detail: reply, source });

      if (job.deliver_push && reply.trim() && !isSilenceReply(reply)) {
        await this.#deps.push.pushAll({
          kind: "cron",
          title: job.name,
          body: reply,
          job_id: job.id,
          session: sessionId,
        });
      }

      this.emitEvent("job.succeeded", {
        job_id: job.id,
        name: job.name,
        session_id: sessionId,
        source_event: options?.causedByEvent,
      });

      return { sessionId, reply };
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      this.#recordRun(job.id, now, `error: ${msg.slice(0, 200)}`, undefined, { detail: msg, source });
      this.emitEvent("job.failed", {
        job_id: job.id,
        name: job.name,
        error: msg.slice(0, 500),
        source_event: options?.causedByEvent,
      });
      throw err;
    }
  }

  async #pollHttpWatch(job: InternalCronJob): Promise<CronRunResult> {
    const url = asNonEmptyString(job.trigger_config.url);
    if (!url) return this.#skipRun(job, "missing_url");

    const mode = asNonEmptyString(job.trigger_config.mode) ?? "auto";
    const state = job.trigger_state;
    const headers: Record<string, string> = {};

    const cfgHeaders = job.trigger_config.headers;
    if (cfgHeaders && typeof cfgHeaders === "object" && !Array.isArray(cfgHeaders)) {
      for (const [k, v] of Object.entries(cfgHeaders)) {
        if (typeof v === "string") headers[k] = v;
      }
    }
    if (typeof state.etag === "string" && state.etag) {
      headers["If-None-Match"] = state.etag;
    }
    if (typeof state.last_modified === "string" && state.last_modified) {
      headers["If-Modified-Since"] = state.last_modified;
    }

    let res: Response;
    try {
      res = await fetch(url, {
        headers,
        signal: AbortSignal.timeout(HTTP_FETCH_TIMEOUT_MS),
      });
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      this.#recordStatus(job.id, `error: ${msg.slice(0, 160)}`, { detail: url, source: "http_watch" });
      return { skipped: true, reason: "fetch_error" };
    }

    if (res.status === 304) {
      return this.#skipRun(job, "not_modified", { detail: url, source: "http_watch" });
    }
    if (!res.ok) {
      this.#recordStatus(job.id, `error: HTTP ${res.status}`, { detail: url, source: "http_watch" });
      return { skipped: true, reason: `http_${res.status}` };
    }

    const body = await res.text();
    const etag = res.headers.get("etag") ?? (typeof state.etag === "string" ? state.etag : undefined);
    const lastModified =
      res.headers.get("last-modified") ?? (typeof state.last_modified === "string" ? state.last_modified : undefined);

    const headerState: Record<string, unknown> = {
      ...(etag ? { etag } : {}),
      ...(lastModified ? { last_modified: lastModified } : {}),
    };

    const isRss = mode === "rss" || (mode === "auto" && (/<rss[\s>]/i.test(body) || /<feed[\s>]/i.test(body)));
    if (isRss) {
      const items = parseFeedItems(body);
      const prevSeen = Array.isArray(state.seen_ids)
        ? state.seen_ids.filter((x): x is string => typeof x === "string")
        : undefined;

      if (!prevSeen) {
        const seenIds = uniqueTail(items.map((i) => i.id), MAX_FEED_SEEN_IDS);
        this.#saveState(job.id, { ...headerState, seen_ids: seenIds });
        this.#recordStatus(job.id, "baseline", { detail: `${items.length} feed item(s)`, source: "http_watch" });
        return { skipped: true, reason: "baseline" };
      }

      const seenSet = new Set(prevSeen);
      const newItems = items.filter((i) => !seenSet.has(i.id));
      const mergedIds = uniqueTail([...prevSeen, ...items.map((i) => i.id)], MAX_FEED_SEEN_IDS);
      this.#saveState(job.id, { ...headerState, seen_ids: mergedIds });

      if (newItems.length === 0) {
        return this.#skipRun(job, "no_new_items", { detail: url, source: "http_watch" });
      }

      const summary = newItems
        .map((item) => `- ${item.title || item.id}${item.link ? ` (${item.link})` : ""}`)
        .join("\n");
      const clipped = clipText(summary, CHECK_CMD_MAX_OUTPUT);
      return this.#executeJob(job, {
        triggerContext: `[new feed items]\n${clipped}`,
        triggerPayload: clipped,
        source: "http_watch",
      });
    }

    const hash = sha256(normalizeHtmlForHash(body));
    const prevHash = typeof state.sha256 === "string" ? state.sha256 : undefined;
    if (!prevHash) {
      this.#saveState(job.id, { ...headerState, sha256: hash });
      this.#recordStatus(job.id, "baseline", { detail: url, source: "http_watch" });
      return { skipped: true, reason: "baseline" };
    }

    if (prevHash === hash) {
      if (etag !== state.etag || lastModified !== state.last_modified) {
        this.#saveState(job.id, { ...state, ...headerState });
      }
      return this.#skipRun(job, "unchanged", { detail: url, source: "http_watch" });
    }

    this.#saveState(job.id, { ...headerState, sha256: hash });
    const excerpt = extractReadableExcerpt(body, HTTP_EXCERPT_MAX_CHARS);
    return this.#executeJob(job, {
      triggerContext: `[page changed: ${url}]\n${excerpt}`,
      triggerPayload: excerpt,
      source: "http_watch",
    });
  }

  async #pollCommandWatch(job: InternalCronJob, opts?: { manual?: boolean }): Promise<CronRunResult> {
    const command = asNonEmptyString(job.trigger_config.command);
    if (!command) return this.#skipRun(job, "missing_command");

    const match = (asNonEmptyString(job.trigger_config.match) ?? "non_empty") as "non_empty" | "non_zero" | "changed";
    const { exitCode, stdout, stderr } = await this.#runCommandRaw(command);
    const trimmedStdout = stdout.trim();
    const combined = [stdout.trim(), stderr.trim()].filter(Boolean).join("\n");
    const source = opts?.manual ? "manual" : "command_watch";
    const note = exitCode === 0 ? command : `${command} (exit ${exitCode})`;

    let triggerPayload: string | undefined;
    if (match === "non_empty") {
      if (!opts?.manual && (exitCode !== 0 || trimmedStdout.length === 0)) {
        return this.#skipRun(job, "no_output", { detail: note, source });
      }
      triggerPayload = trimmedStdout || combined;
    } else if (match === "non_zero") {
      if (!opts?.manual && exitCode === 0) {
        return this.#skipRun(job, "exit_zero", { detail: note, source });
      }
      triggerPayload = combined || `exit code ${exitCode}`;
    } else if (match === "changed") {
      const hash = sha256(combined);
      const prevHash = typeof job.trigger_state.sha256 === "string" ? job.trigger_state.sha256 : undefined;
      if (!prevHash && !opts?.manual) {
        this.#saveState(job.id, { sha256: hash });
        this.#recordStatus(job.id, "baseline", { detail: note, source });
        return { skipped: true, reason: "baseline" };
      }
      if (!opts?.manual && prevHash === hash) {
        return this.#skipRun(job, "unchanged", { detail: note, source });
      }
      this.#saveState(job.id, { sha256: hash });
      triggerPayload = combined || "(empty output)";
    }

    const clipped = clipText(triggerPayload ?? "", CHECK_CMD_MAX_OUTPUT);
    return this.#executeJob(job, {
      triggerContext: `[command_watch output (${match}, exit=${exitCode})]\n${clipped}`,
      triggerPayload: clipped,
      manual: opts?.manual,
      source,
    });
  }

  async #pollEmail(job: InternalCronJob): Promise<CronRunResult> {
    const cfg = job.trigger_config;
    const host = asNonEmptyString(cfg.host);
    const username = asNonEmptyString(cfg.username);
    const password = typeof cfg.password === "string" ? cfg.password : "";
    if (!host || !username || !password) {
      this.#recordStatus(job.id, "error: missing IMAP credentials", { source: "email" });
      return { skipped: true, reason: "missing_credentials" };
    }

    const tls = cfg.tls !== false;
    const port = typeof cfg.port === "number" ? cfg.port : tls ? 993 : 143;
    const mailbox = asNonEmptyString(cfg.mailbox) ?? "INBOX";
    const fromFilter = asNonEmptyString(cfg.from_filter);
    const subjectFilter = asNonEmptyString(cfg.subject_filter);
    const lastUid = typeof job.trigger_state.last_uid === "number" ? job.trigger_state.last_uid : undefined;

    try {
      const res = await pollImap({
        host,
        port,
        tls,
        username,
        password,
        mailbox,
        lastUid,
        fromFilter,
        subjectFilter,
      });

      this.#saveState(job.id, { last_uid: res.highestUid });
      if (res.isBaseline) {
        this.#recordStatus(job.id, "baseline", { detail: mailbox, source: "email" });
        return { skipped: true, reason: "baseline" };
      }
      if (res.messages.length === 0) {
        return this.#skipRun(job, "no_new_mail", { detail: mailbox, source: "email" });
      }

      const summary = res.messages
        .map((m) => {
          const parts = [`- From: ${m.from || "(unknown)"}`, `Subject: ${m.subject || "(no subject)"}`];
          if (m.date) parts.push(`Date: ${m.date}`);
          if (m.snippet) parts.push(`Snippet: ${m.snippet}`);
          return parts.join(" | ");
        })
        .join("\n");
      const clipped = clipText(summary, CHECK_CMD_MAX_OUTPUT);

      return this.#executeJob(job, {
        triggerContext: `[new email messages]\n${clipped}`,
        triggerPayload: clipped,
        source: "email",
      });
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      this.#recordStatus(job.id, `error: ${msg.slice(0, 160)}`, { detail: `${username}@${host}`, source: "email" });
      return { skipped: true, reason: "imap_error" };
    }
  }

  async #runCheckCmd(cmd: string, triggerPayload?: string): Promise<string | null> {
    const { exitCode, stdout } = await this.#runCommandRaw(cmd, triggerPayload);
    if (exitCode !== 0) return null;
    const trimmed = stdout.trim();
    return trimmed.length > 0 ? trimmed : null;
  }

  async #runCommandRaw(
    cmd: string,
    triggerPayload?: string,
  ): Promise<{ exitCode: number; stdout: string; stderr: string }> {
    const env = this.#deps.vault.sanitizedShellEnv();
    if (triggerPayload !== undefined) {
      env.GYR_TRIGGER_PAYLOAD = triggerPayload;
    }
    try {
      const { stdout, stderr } = await execAsync(cmd, {
        cwd: this.#deps.workspaceDir,
        env,
        timeout: CHECK_CMD_TIMEOUT_MS,
        maxBuffer: 1024 * 1024,
      });
      return { exitCode: 0, stdout: String(stdout ?? ""), stderr: String(stderr ?? "") };
    } catch (err) {
      const e = err as { code?: number | string; stdout?: string; stderr?: string };
      const exitCode = typeof e.code === "number" ? e.code : 1;
      return {
        exitCode,
        stdout: String(e.stdout ?? ""),
        stderr: String(e.stderr ?? ""),
      };
    }
  }

  #isInCooldown(job: InternalCronJob, now: number): boolean {
    if (job.cooldown_seconds <= 0 || job.last_run_at === undefined) return false;
    return now - job.last_run_at < job.cooldown_seconds * 1000;
  }

  #recordRun(
    id: string,
    runAt: number,
    status: string,
    sessionId: string | undefined,
    opts?: { detail?: string; source?: string },
  ): void {
    if (sessionId !== undefined) {
      this.#db
        .prepare(`UPDATE cron_jobs SET last_run_at = ?, last_status = ?, last_session_id = ? WHERE id = ?`)
        .run(runAt, status, sessionId, id);
    } else {
      this.#db
        .prepare(`UPDATE cron_jobs SET last_run_at = ?, last_status = ? WHERE id = ?`)
        .run(runAt, status, id);
    }
    this.#logRun(id, { startedAt: runAt, status, detail: opts?.detail, sessionId, source: opts?.source });
    this.#deps.onChanged?.(id);
  }

  #recordStatus(id: string, status: string, opts?: { detail?: string; source?: string }): void {
    this.#db.prepare(`UPDATE cron_jobs SET last_status = ? WHERE id = ?`).run(status, id);
    this.#logRun(id, { startedAt: Date.now(), status, detail: opts?.detail, source: opts?.source });
    this.#deps.onChanged?.(id);
  }

  /** Log a check that produced no run (nothing new, unchanged, baseline, cooldown, error). */
  #skipRun(job: InternalCronJob, reason: string, opts?: { detail?: string; source?: string }): CronRunResult {
    this.#logRun(job.id, {
      startedAt: Date.now(),
      status: SKIP_LABELS[reason] ?? `skipped (${reason.replace(/_/g, " ")})`,
      detail: opts?.detail,
      source: opts?.source ?? job.trigger_type,
    });
    return { skipped: true, reason };
  }

  /** Append one row to an automation's run history and drop all but the newest `MAX_RUNS_PER_JOB`. */
  #logRun(
    jobId: string,
    run: { startedAt: number; status: string; detail?: string; sessionId?: string; source?: string },
  ): void {
    const detail = run.detail?.trim();
    this.#db
      .prepare(`INSERT INTO cron_runs (job_id, started_at, status, detail, session_id, source) VALUES (?, ?, ?, ?, ?, ?)`)
      .run(
        jobId,
        run.startedAt,
        clipText(run.status, 200),
        detail ? clipText(detail, RUN_DETAIL_MAX) : null,
        run.sessionId ?? null,
        run.source ?? null,
      );
    this.#db
      .prepare(
        `DELETE FROM cron_runs WHERE job_id = ? AND id NOT IN (SELECT id FROM cron_runs WHERE job_id = ? ORDER BY id DESC LIMIT ?)`,
      )
      .run(jobId, jobId, MAX_RUNS_PER_JOB);
  }

  /** Newest-first run history of one automation. */
  listRuns(id: string, limit = MAX_RUNS_PER_JOB): CronRun[] {
    const capped = Math.min(Math.max(Math.trunc(limit) || MAX_RUNS_PER_JOB, 1), MAX_RUNS_PER_JOB);
    const rows = this.#db
      .prepare(`SELECT * FROM cron_runs WHERE job_id = ? ORDER BY id DESC LIMIT ?`)
      .all(id, capped) as Array<Record<string, unknown>>;
    return rows.map((row) => ({
      id: Number(row.id),
      job_id: String(row.job_id),
      started_at: Number(row.started_at),
      status: String(row.status),
      ...(typeof row.detail === "string" && row.detail ? { detail: row.detail } : {}),
      ...(typeof row.session_id === "string" && row.session_id ? { session_id: row.session_id } : {}),
      ...(typeof row.source === "string" && row.source ? { source: row.source } : {}),
    }));
  }

  #runCount(id: string): number {
    const row = this.#db.prepare(`SELECT COUNT(*) AS n FROM cron_runs WHERE job_id = ?`).get(id) as
      | { n?: number }
      | undefined;
    return Number(row?.n ?? 0);
  }

  #saveState(id: string, state: Record<string, unknown>): void {
    this.#db
      .prepare(`UPDATE cron_jobs SET trigger_state_json = ? WHERE id = ?`)
      .run(JSON.stringify(state), id);
  }

  #armJob(job: InternalCronJob): void {
    this.#stopTrigger(job.id);
    if (!job.enabled) return;

    switch (job.trigger_type) {
      case "schedule": {
        const target: string | Date = job.one_shot ? new Date(job.schedule) : job.schedule;
        if (target instanceof Date && target.getTime() <= Date.now()) return;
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
            const latest = this.#readRow(job.id);
            if (!latest || !latest.enabled) return;
            await this.#executeJob(latest);
          },
        );
        this.#timers.set(job.id, timer);
        break;
      }

      case "http_watch": {
        const intervalS = clampInt(job.trigger_config.interval_seconds, DEFAULT_HTTP_INTERVAL_S, MIN_HTTP_INTERVAL_S);
        const timer = setInterval(() => {
          const latest = this.#readRow(job.id);
          if (!latest || !latest.enabled) return;
          void this.#pollHttpWatch(latest).catch(() => {});
        }, intervalS * 1000);
        timer.unref();
        this.#intervals.set(job.id, timer);
        break;
      }

      case "command_watch": {
        const intervalS = clampInt(job.trigger_config.interval_seconds, DEFAULT_CMD_INTERVAL_S, MIN_CMD_INTERVAL_S);
        const timer = setInterval(() => {
          const latest = this.#readRow(job.id);
          if (!latest || !latest.enabled) return;
          void this.#pollCommandWatch(latest).catch(() => {});
        }, intervalS * 1000);
        timer.unref();
        this.#intervals.set(job.id, timer);
        break;
      }

      case "email": {
        const intervalS = clampInt(job.trigger_config.interval_seconds, DEFAULT_EMAIL_INTERVAL_S, MIN_EMAIL_INTERVAL_S);
        const timer = setInterval(() => {
          const latest = this.#readRow(job.id);
          if (!latest || !latest.enabled) return;
          void this.#pollEmail(latest).catch(() => {});
        }, intervalS * 1000);
        timer.unref();
        this.#intervals.set(job.id, timer);
        break;
      }

      case "file_watch": {
        this.#armFileWatch(job);
        break;
      }

      case "webhook":
      case "event":
        // Passive triggers handled by handleWebhook() and emitEvent().
        break;
    }
  }

  #armFileWatch(job: InternalCronJob): void {
    const rawPath = asNonEmptyString(job.trigger_config.path);
    if (!rawPath) return;

    const watchPath = resolve(expandHomePath(rawPath));
    if (!existsSync(watchPath)) {
      this.#recordStatus(job.id, "waiting (path not found)", { detail: watchPath, source: "file_watch" });
      return;
    }

    const recursive = Boolean(job.trigger_config.recursive);
    const debounceMs = clampInt(job.trigger_config.debounce_ms, DEFAULT_FILE_DEBOUNCE_MS, 50);
    const extensions = normalizeExtensions(job.trigger_config.extensions);

    try {
      const watcher = watch(watchPath, { recursive }, (eventType, filename) => {
        const fileStr = filename ? String(filename) : "";
        if (extensions.length > 0) {
          if (!fileStr) return;
          const ext = extname(fileStr).toLowerCase();
          if (!extensions.includes(ext)) return;
        }

        const label = fileStr ? `${eventType}: ${fileStr}` : eventType;
        let pending = this.#filePendingPaths.get(job.id);
        if (!pending) {
          pending = new Set();
          this.#filePendingPaths.set(job.id, pending);
        }
        pending.add(label);

        const prevTimer = this.#fileDebounceTimers.get(job.id);
        if (prevTimer) clearTimeout(prevTimer);

        const timer = setTimeout(() => {
          this.#fileDebounceTimers.delete(job.id);
          const batch = this.#filePendingPaths.get(job.id);
          this.#filePendingPaths.delete(job.id);
          if (!batch || batch.size === 0) return;

          const latest = this.#readRow(job.id);
          if (!latest || !latest.enabled) return;

          const summary = clipText([...batch].join("\n"), CHECK_CMD_MAX_OUTPUT);
          void this.#executeJob(latest, {
            triggerContext: `[file watch events]\n${summary}`,
            triggerPayload: summary,
            source: "file_watch",
          }).catch(() => {});
        }, debounceMs);
        timer.unref();
        this.#fileDebounceTimers.set(job.id, timer);
      });

      watcher.on("error", () => {
        this.#recordStatus(job.id, "error: file_watch error", { detail: watchPath, source: "file_watch" });
        this.#stopTrigger(job.id);
      });
      this.#watchers.set(job.id, watcher);
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      this.#recordStatus(job.id, `error: ${msg.slice(0, 120)}`, { detail: watchPath, source: "file_watch" });
    }
  }

  #stopTrigger(id: string): void {
    const cron = this.#timers.get(id);
    if (cron) {
      cron.stop();
      this.#timers.delete(id);
    }
    const interval = this.#intervals.get(id);
    if (interval) {
      clearInterval(interval);
      this.#intervals.delete(id);
    }
    const watcher = this.#watchers.get(id);
    if (watcher) {
      try {
        watcher.close();
      } catch {
        // ignore close errors
      }
      this.#watchers.delete(id);
    }
    const debounce = this.#fileDebounceTimers.get(id);
    if (debounce) {
      clearTimeout(debounce);
      this.#fileDebounceTimers.delete(id);
    }
    this.#filePendingPaths.delete(id);
  }

  #stopAllTriggers(): void {
    const ids = new Set<string>([
      ...this.#timers.keys(),
      ...this.#intervals.keys(),
      ...this.#watchers.keys(),
      ...this.#fileDebounceTimers.keys(),
    ]);
    for (const id of ids) {
      this.#stopTrigger(id);
    }
  }

  #normalizeTriggerConfig(
    triggerType: TriggerType,
    rawInput: Record<string, unknown> | undefined,
    existing: Record<string, unknown>,
    jobName: string,
    excludeId: string,
  ): Record<string, unknown> {
    const raw = rawInput && typeof rawInput === "object" ? rawInput : {};

    switch (triggerType) {
      case "schedule":
        return {};

      case "webhook": {
        const requestedSlug = asNonEmptyString(raw.slug) ?? asNonEmptyString(existing.slug);
        const baseSlug = requestedSlug ? sanitizeSlug(requestedSlug) : sanitizeSlug(jobName) || randomBytes(5).toString("hex");
        const slug = this.#ensureUniqueWebhookSlug(baseSlug, excludeId);
        const secret =
          asNonEmptyString(raw.secret) ??
          asNonEmptyString(existing.secret) ??
          randomBytes(18).toString("base64url").slice(0, 24);
        const filter = asNonEmptyString(raw.filter);
        return {
          slug,
          secret,
          ...(filter ? { filter } : {}),
        };
      }

      case "http_watch": {
        const url = asNonEmptyString(raw.url);
        if (!url) throw new Error("http_watch requires trigger_config.url");
        let parsedUrl: URL;
        try {
          parsedUrl = new URL(url);
        } catch {
          throw new Error(`Invalid http_watch URL: "${url}"`);
        }
        if (parsedUrl.protocol !== "http:" && parsedUrl.protocol !== "https:") {
          throw new Error(`http_watch URL must use http or https: "${url}"`);
        }
        const interval_seconds = clampInt(raw.interval_seconds, DEFAULT_HTTP_INTERVAL_S, MIN_HTTP_INTERVAL_S);
        const modeRaw = asNonEmptyString(raw.mode) ?? "auto";
        if (!VALID_HTTP_MODES.has(modeRaw)) {
          throw new Error(`Invalid http_watch mode: "${modeRaw}"`);
        }
        const headers: Record<string, string> = {};
        if (raw.headers && typeof raw.headers === "object" && !Array.isArray(raw.headers)) {
          for (const [k, v] of Object.entries(raw.headers)) {
            if (typeof v === "string" && k.trim()) headers[k.trim()] = v;
          }
        }
        return {
          url: parsedUrl.toString(),
          interval_seconds,
          mode: modeRaw,
          ...(Object.keys(headers).length > 0 ? { headers } : {}),
        };
      }

      case "file_watch": {
        const path = asNonEmptyString(raw.path);
        if (!path) throw new Error("file_watch requires trigger_config.path");
        const recursive = Boolean(raw.recursive);
        const extensions = normalizeExtensions(raw.extensions);
        const debounce_ms = clampInt(raw.debounce_ms, DEFAULT_FILE_DEBOUNCE_MS, 50);
        return {
          path,
          recursive,
          ...(extensions.length > 0 ? { extensions } : {}),
          debounce_ms,
        };
      }

      case "command_watch": {
        const command = asNonEmptyString(raw.command);
        if (!command) throw new Error("command_watch requires trigger_config.command");
        const interval_seconds = clampInt(raw.interval_seconds, DEFAULT_CMD_INTERVAL_S, MIN_CMD_INTERVAL_S);
        const match = asNonEmptyString(raw.match) ?? "non_empty";
        if (!VALID_CMD_MATCHES.has(match)) {
          throw new Error(`Invalid command_watch match mode: "${match}"`);
        }
        return {
          command,
          interval_seconds,
          match,
        };
      }

      case "event": {
        const event = asNonEmptyString(raw.event) as AutomationEventName | undefined;
        if (!event || !VALID_EVENT_NAMES.has(event)) {
          throw new Error(
            `event trigger requires trigger_config.event (${[...VALID_EVENT_NAMES].join(", ")})`,
          );
        }
        const filter_job_id = asNonEmptyString(raw.filter_job_id);
        return {
          event,
          ...(filter_job_id ? { filter_job_id } : {}),
        };
      }

      case "email": {
        const host = asNonEmptyString(raw.host);
        const username = asNonEmptyString(raw.username);
        if (!host) throw new Error("email trigger requires trigger_config.host");
        if (!username) throw new Error("email trigger requires trigger_config.username");
        const tls = raw.tls !== false;
        const port = typeof raw.port === "number" && Number.isFinite(raw.port) && raw.port > 0
          ? Math.floor(raw.port)
          : tls
            ? 993
            : 143;
        const providedPassword = typeof raw.password === "string" && raw.password.length > 0 ? raw.password : undefined;
        const existingPassword = typeof existing.password === "string" && existing.password.length > 0 ? existing.password : undefined;
        const password = providedPassword ?? existingPassword;
        const mailbox = asNonEmptyString(raw.mailbox) ?? "INBOX";
        const from_filter = asNonEmptyString(raw.from_filter);
        const subject_filter = asNonEmptyString(raw.subject_filter);
        const interval_seconds = clampInt(raw.interval_seconds, DEFAULT_EMAIL_INTERVAL_S, MIN_EMAIL_INTERVAL_S);
        return {
          host,
          port,
          tls,
          username,
          ...(password ? { password } : {}),
          mailbox,
          ...(from_filter ? { from_filter } : {}),
          ...(subject_filter ? { subject_filter } : {}),
          interval_seconds,
        };
      }
    }
  }

  #ensureUniqueWebhookSlug(baseSlug: string, excludeId: string): string {
    const taken = new Set<string>();
    for (const j of this.#readAllRows()) {
      if (j.id === excludeId || j.trigger_type !== "webhook") continue;
      if (typeof j.trigger_config.slug === "string") {
        taken.add(j.trigger_config.slug.toLowerCase());
      }
    }
    let candidate = baseSlug;
    while (taken.has(candidate.toLowerCase())) {
      candidate = `${baseSlug}-${randomBytes(2).toString("hex")}`;
    }
    return candidate;
  }

  #readRow(id: string): InternalCronJob | undefined {
    const row = this.#db
      .prepare(`SELECT * FROM cron_jobs WHERE id = ?`)
      .get(id) as Record<string, unknown> | undefined;
    return row ? rowToInternalJob(row) : undefined;
  }

  #readAllRows(): InternalCronJob[] {
    const rows = this.#db
      .prepare(`SELECT * FROM cron_jobs ORDER BY created_at ASC`)
      .all() as Array<Record<string, unknown>>;
    return rows.map(rowToInternalJob);
  }

  #hydratePublicJob(job: InternalCronJob): CronJob {
    let nextRunAt: number | undefined;
    if (job.enabled && job.trigger_type === "schedule") {
      if (job.one_shot) {
        const ts = Date.parse(job.schedule);
        nextRunAt = Number.isFinite(ts) && ts > Date.now() ? ts : undefined;
      } else {
        const active = this.#timers.get(job.id);
        if (active) {
          const next = active.nextRun();
          nextRunAt = next ? next.getTime() : undefined;
        } else {
          try {
            const probe = new Cron(job.schedule, { paused: true });
            const next = probe.nextRun();
            probe.stop();
            nextRunAt = next ? next.getTime() : undefined;
          } catch {
            nextRunAt = undefined;
          }
        }
      }
    }

    const publicConfig = redactTriggerConfig(job.trigger_type, job.trigger_config);
    const webhookSlug =
      job.trigger_type === "webhook" && typeof job.trigger_config.slug === "string"
        ? job.trigger_config.slug
        : undefined;
    const webhookSecret =
      job.trigger_type === "webhook" && typeof job.trigger_config.secret === "string"
        ? job.trigger_config.secret
        : undefined;

    return {
      id: job.id,
      name: job.name,
      schedule: job.schedule,
      prompt: job.prompt,
      ...(job.check_cmd ? { check_cmd: job.check_cmd } : {}),
      ...(job.script_only ? { script_only: true } : {}),
      ...(job.one_shot ? { one_shot: true } : {}),
      enabled: job.enabled,
      deliver_push: job.deliver_push,
      ...(job.model ? { model: job.model } : {}),
      ...(job.last_run_at !== undefined ? { last_run_at: job.last_run_at } : {}),
      ...(job.last_status !== undefined ? { last_status: job.last_status } : {}),
      ...(job.last_session_id !== undefined ? { last_session_id: job.last_session_id } : {}),
      ...(nextRunAt !== undefined ? { next_run_at: nextRunAt } : {}),
      created_at: job.created_at,
      trigger_type: job.trigger_type,
      ...(publicConfig !== undefined ? { trigger_config: publicConfig } : {}),
      trigger_summary: computeTriggerSummary(job),
      cooldown_seconds: job.cooldown_seconds,
      run_count: this.#runCount(job.id),
      ...(webhookSlug ? { webhook_url: `/api/hooks/${webhookSlug}` } : {}),
      ...(webhookSecret ? { webhook_secret: webhookSecret } : {}),
    };
  }
}

export function isOneShotSchedule(schedule: string): boolean {
  const s = schedule.trim();
  return /^\d{4}-\d{2}-\d{2}(?:[T ]\d{2}:\d{2}(?::\d{2})?(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?)?$/.test(s);
}

function normalizeTriggerType(raw: unknown): TriggerType {
  if (raw === undefined || raw === null || raw === "") return "schedule";
  if (typeof raw === "string" && VALID_TRIGGER_TYPES.has(raw as TriggerType)) {
    return raw as TriggerType;
  }
  throw new Error(`Invalid trigger_type: "${String(raw)}"`);
}

function normalizeCooldown(raw: unknown): number {
  if (raw === undefined || raw === null) return 0;
  const n = Number(raw);
  if (!Number.isFinite(n) || n <= 0) return 0;
  return Math.floor(n);
}

function clampInt(raw: unknown, fallback: number, min: number): number {
  const n = Number(raw);
  if (!Number.isFinite(n) || n <= 0) return fallback;
  return Math.max(min, Math.floor(n));
}

function asNonEmptyString(value: unknown): string | undefined {
  return typeof value === "string" && value.trim() ? value.trim() : undefined;
}

function sanitizeSlug(raw: string): string {
  return raw
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9_-]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 64);
}

function normalizeExtensions(raw: unknown): string[] {
  if (!Array.isArray(raw)) return [];
  const out = new Set<string>();
  for (const item of raw) {
    if (typeof item !== "string") continue;
    const trimmed = item.trim().toLowerCase();
    if (!trimmed) continue;
    out.add(trimmed.startsWith(".") ? trimmed : `.${trimmed}`);
  }
  return [...out];
}

function expandHomePath(p: string): string {
  if (p === "~") return homedir();
  if (p.startsWith("~/") || p.startsWith("~\\")) {
    return resolve(homedir(), p.slice(2));
  }
  return p;
}

function safeEqual(a: string, b: string): boolean {
  const ab = Buffer.from(a, "utf8");
  const bb = Buffer.from(b, "utf8");
  if (ab.length !== bb.length) return false;
  return timingSafeEqual(ab, bb);
}

function sha256(text: string): string {
  return createHash("sha256").update(text, "utf8").digest("hex");
}

function clipText(text: string, maxChars: number): string {
  return text.length > maxChars ? `${text.slice(0, maxChars)}\n...[truncated]` : text;
}

function serializePayload(payload: unknown): string {
  if (typeof payload === "string") return payload;
  try {
    return JSON.stringify(payload ?? {}, null, 2);
  } catch {
    return String(payload);
  }
}

function matchesWebhookFilter(filter: string, payload: unknown): boolean {
  const eqIdx = filter.indexOf("=");
  if (eqIdx > 0) {
    const keyPath = filter.slice(0, eqIdx).trim();
    const expected = filter.slice(eqIdx + 1).trim();
    let cur: unknown = payload;
    for (const part of keyPath.split(".")) {
      if (cur && typeof cur === "object" && !Array.isArray(cur) && part in (cur as Record<string, unknown>)) {
        cur = (cur as Record<string, unknown>)[part];
      } else {
        return false;
      }
    }
    if (cur === null || cur === undefined || typeof cur === "object") return false;
    return String(cur) === expected;
  }

  const hay = serializePayload(payload).toLowerCase();
  return hay.includes(filter.toLowerCase());
}

function formatInterval(seconds: number): string {
  if (seconds % 3600 === 0) return `${seconds / 3600}h`;
  if (seconds % 60 === 0) return `${seconds / 60}m`;
  return `${seconds}s`;
}

function computeTriggerSummary(job: InternalCronJob): string {
  const cfg = job.trigger_config;
  switch (job.trigger_type) {
    case "schedule":
      return job.schedule;
    case "webhook":
      return `POST /api/hooks/${String(cfg.slug ?? "")}`;
    case "http_watch": {
      const interval = clampInt(cfg.interval_seconds, DEFAULT_HTTP_INTERVAL_S, MIN_HTTP_INTERVAL_S);
      return `Every ${formatInterval(interval)} · ${String(cfg.url ?? "")}`;
    }
    case "file_watch": {
      const exts = normalizeExtensions(cfg.extensions);
      const extSuffix = exts.length > 0 ? ` (${exts.join(", ")})` : "";
      return `Watch ${String(cfg.path ?? "")}${extSuffix}`;
    }
    case "command_watch": {
      const interval = clampInt(cfg.interval_seconds, DEFAULT_CMD_INTERVAL_S, MIN_CMD_INTERVAL_S);
      const match = asNonEmptyString(cfg.match) ?? "non_empty";
      return `Every ${formatInterval(interval)} · ${match}`;
    }
    case "event": {
      const ev = String(cfg.event ?? "");
      const filter = asNonEmptyString(cfg.filter_job_id);
      return `On event: ${ev}${filter ? ` (${filter})` : ""}`;
    }
    case "email": {
      const host = String(cfg.host ?? "");
      const mailbox = asNonEmptyString(cfg.mailbox) ?? "INBOX";
      return `IMAP ${host} (${mailbox})`;
    }
  }
}

function redactTriggerConfig(
  triggerType: TriggerType,
  config: Record<string, unknown>,
): Record<string, unknown> | undefined {
  if (!config || Object.keys(config).length === 0) return undefined;
  if (triggerType === "email") {
    const out: Record<string, unknown> = { ...config };
    const hasPassword = typeof out.password === "string" && out.password.length > 0;
    delete out.password;
    if (hasPassword) {
      out.has_password = true;
    }
    return out;
  }
  return { ...config };
}

function decodeXmlEntities(value: string): string {
  return value
    .replace(/<!\[CDATA\[([\s\S]*?)\]\]>/g, "$1")
    .replace(/&amp;/g, "&")
    .replace(/&lt;/g, "<")
    .replace(/&gt;/g, ">")
    .replace(/&quot;/g, '"')
    .replace(/&#39;|&apos;/g, "'");
}

function extractTagText(block: string, tag: string): string | undefined {
  const re = new RegExp(`<${tag}(?:\\s[^>]*)?>([\\s\\S]*?)<\\/${tag}>`, "i");
  const m = re.exec(block);
  if (!m) return undefined;
  const cleaned = decodeXmlEntities(m[1]).replace(/<[^>]+>/g, "").replace(/\s+/g, " ").trim();
  return cleaned || undefined;
}

function extractAtomLink(block: string): string | undefined {
  const hrefMatch = /<link\b[^>]*\bhref=["']([^"']+)["'][^>]*\/?>/i.exec(block);
  if (hrefMatch?.[1]) return decodeXmlEntities(hrefMatch[1]).trim();
  return extractTagText(block, "link");
}

function parseFeedItems(xml: string): FeedItem[] {
  const items: FeedItem[] = [];
  const blockRe = /<(item|entry)(?:\s[^>]*)?>([\s\S]*?)<\/\1>/gi;
  let match: RegExpExecArray | null;
  while ((match = blockRe.exec(xml)) !== null) {
    const block = match[2];
    const title = extractTagText(block, "title") ?? "";
    const link = extractAtomLink(block) ?? "";
    const id = extractTagText(block, "guid") ?? extractTagText(block, "id") ?? link ?? title;
    if (!id) continue;
    items.push({ id, title, link });
  }
  return items;
}

function normalizeHtmlForHash(body: string): string {
  return body
    .replace(/<script\b[^>]*>[\s\S]*?<\/script>/gi, "")
    .replace(/<style\b[^>]*>[\s\S]*?<\/style>/gi, "")
    .replace(/<!--[\s\S]*?-->/g, "")
    .replace(/\s+/g, " ")
    .trim();
}

function extractReadableExcerpt(body: string, maxChars: number): string {
  const stripped = body
    .replace(/<script\b[^>]*>[\s\S]*?<\/script>/gi, " ")
    .replace(/<style\b[^>]*>[\s\S]*?<\/style>/gi, " ")
    .replace(/<[^>]+>/g, " ")
    .replace(/\s+/g, " ")
    .trim();
  return stripped.length > maxChars ? `${stripped.slice(0, maxChars)}…` : stripped;
}

function uniqueTail(items: string[], max: number): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (let i = items.length - 1; i >= 0; i--) {
    const val = items[i];
    if (seen.has(val)) continue;
    seen.add(val);
    out.push(val);
    if (out.length >= max) break;
  }
  return out.reverse();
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

function shouldCatchUp(job: InternalCronJob, now: number): boolean {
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

function parseJsonObject(raw: unknown): Record<string, unknown> {
  if (typeof raw !== "string" || !raw) return {};
  try {
    const parsed = JSON.parse(raw) as unknown;
    return parsed && typeof parsed === "object" && !Array.isArray(parsed)
      ? (parsed as Record<string, unknown>)
      : {};
  } catch {
    return {};
  }
}

function rowToInternalJob(row: Record<string, unknown>): InternalCronJob {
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

  const rawTrigger = typeof row.trigger_type === "string" ? row.trigger_type : "schedule";
  const triggerType: TriggerType = VALID_TRIGGER_TYPES.has(rawTrigger as TriggerType)
    ? (rawTrigger as TriggerType)
    : "schedule";

  return {
    id: String(row.id),
    name: String(row.name),
    schedule: String(row.schedule),
    prompt: String(row.prompt),
    ...(typeof row.check_cmd === "string" && row.check_cmd ? { check_cmd: row.check_cmd } : {}),
    script_only: Boolean(row.script_only),
    one_shot: Boolean(row.one_shot),
    enabled: Boolean(row.enabled),
    deliver_push: Boolean(row.deliver_push),
    ...(model ? { model } : {}),
    ...(typeof row.last_run_at === "number" ? { last_run_at: row.last_run_at } : {}),
    ...(typeof row.last_status === "string" ? { last_status: row.last_status } : {}),
    ...(typeof row.last_session_id === "string" ? { last_session_id: row.last_session_id } : {}),
    created_at: Number(row.created_at),
    trigger_type: triggerType,
    trigger_config: parseJsonObject(row.trigger_config_json),
    trigger_state: parseJsonObject(row.trigger_state_json),
    cooldown_seconds: typeof row.cooldown_seconds === "number" ? Math.max(0, row.cooldown_seconds) : 0,
  };
}
