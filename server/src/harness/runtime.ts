import { randomUUID } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { basename, extname, join } from "node:path";
import { BACKGROUND_CONTEXT } from "@earendil-works/chord/context";
import type { WatchHandle } from "@earendil-works/chord/watch";
import { CodemodeSandbox } from "@earendil-works/pi-codemode";
import { getSupportedThinkingLevels, type ModelThinkingLevel } from "@earendil-works/pi-ai";
import type {
  AssistantMessage,
  ImageContent,
  MutableModels,
  TextContent,
  ThinkingContent,
  ToolCall,
  ToolResultMessage,
  Usage,
  UserMessage,
} from "@earendil-works/pi-ai";
import {
  AgentDoc,
  AssistantEntry,
  CompactionEntry,
  ConversationIdle,
  createRegistry,
  defineDoc,
  defineExtension,
  Harness,
  LiveDoc,
  MemoryStorage,
  ResetEntry,
  section,
  ToolResultEntry,
  UserEntry,
  type Conversation,
  type ConversationId,
  type ConversationView,
  type Cursor,
  type EntryId,
  type EntryRecord,
  type Extension,
  type LiveState,
  type ModelRef,
  type Storage,
  type ToolSlot,
} from "@earendil-works/pi-durable";
import { createCodemodeExtension } from "@earendil-works/pi-durable/codemode";
import { NodeExecutionEnv } from "@earendil-works/pi-durable/env/node";
import { createFitImagesExtension, fitImage } from "@earendil-works/pi-durable/images/fit";
import { createNodePiImages } from "@earendil-works/pi-durable/images/pi-images/node";
import { openNodeSqliteStorage } from "@earendil-works/pi-durable/storage/sqlite/node";
import { createToolSearchExtension } from "@earendil-works/pi-durable/tool-search";
import { createCodingTools, imageLimits, type ImageProcessor } from "@earendil-works/pi-durable/tools";
import type { GyrConfig } from "../config.js";
import { MemoryStore, type MemoryCategory, type MemoryRecord } from "../memory/store.js";
import { ProjectStore } from "../projects/store.js";
import { GoalRunner, type Step } from "../projects/goals.js";
import {
  buildModelsWithStore,
  completeCheapText,
  configureProvider,
  GyrCredentialStore,
  listAvailableProviders,
  listProviderCatalog,
  removeConfiguredProvider,
  resolveCheapModel,
  resolveDefaultModel,
  type ProviderCatalogEntry,
  type ProviderListing,
  type SetProviderInput,
} from "../providers.js";
import { isSilenceReply, PushService } from "../push/talaria.js";
import { CronScheduler } from "../scheduler/cron.js";
import { SkillStore, type CatalogSkill, type SkillMeta } from "../skills/loader.js";
import { createBrowserExtension } from "../tools/browser.js";
import { createMcpExtension, McpManager } from "../tools/mcp.js";
import { createProcessExtension, ProcessManager } from "../tools/processes.js";
import { createFileSearchExtension } from "../tools/search.js";
import { ApprovalSignal, ClarifySignal, PromptBroker, type PendingPrompt } from "../tools/trust.js";
import { createWebExtension } from "../tools/web.js";
import { createCoreGyrExtensions, SubagentsDoc, TodoDoc } from "../tools/workspace-tools.js";
import type {
  AttachmentRecord,
  BtwThread,
  ContextUsage,
  CronJob,
  ServerEvent,
  SessionSummary,
  SubagentState,
  TodoItem,
  TranscriptItem,
} from "../types.js";
import { SecretVault } from "../vault.js";

export const MAX_UPLOAD_BYTES = 25 * 1024 * 1024;
const MEDIA_TAG_RE = /(?<![A-Za-z0-9_])MEDIA:(?:"([^"\r\n]+)"|'([^'\r\n]+)'|([^\s"'<>`]+))/g;

export interface GyrRuntimeOptions {
  config: GyrConfig;
  inMemory?: boolean;
  models?: MutableModels;
  onEvent?: (event: ServerEvent) => void;
}

export interface SubmitTurnInput {
  sessionId: string;
  text: string;
  attachments?: string[];
  editEntryId?: string;
}

export interface SubmitTurnResult {
  turn_id: string;
  fence_token: number;
}

export interface SessionDetail {
  session: SessionSummary;
  items: TranscriptItem[];
  todos: TodoItem[];
  subagents: SubagentState[];
  btw: BtwThread[];
  pending_prompts: Array<{
    prompt_id: string;
    kind: "approval" | "clarify";
    data: Record<string, unknown>;
    created_at: number;
  }>;
  context: ContextUsage;
  running: boolean;
}

export interface SearchMatch {
  session_id: string;
  title: string;
  entry_id: string;
  role: string;
  snippet: string;
}

interface ActiveTurnState {
  turnId: string;
  fenceToken: number;
  entryId?: string;
  emittedStart: boolean;
  lastText: string;
  lastThinking: string;
  toolStates: Map<
    string,
    {
      name: string;
      context: string;
      summary: string;
      status: string;
      done: boolean;
    }
  >;
  abortedByUser: boolean;
}

interface SessionWatchState {
  conversationId: ConversationId;
  watch: WatchHandle<ConversationView>;
  fenceToken: number;
  activeTurn?: ActiveTurnState;
}

interface SideLaneState {
  id: string;
  parentSessionId: string;
  parentConvId: ConversationId;
  convId: ConversationId;
  watch: WatchHandle<ConversationView>;
  question: string;
  answer: string;
  status: BtwThread["status"];
  error?: string;
  startedAt: number;
  finishedAt?: number;
  aborted: boolean;
}

type BtwDocValue = { items: BtwThread[] };

/** Durable per-chat history of /btw side questions (kept out of the main transcript). */
export const BtwDoc = defineDoc<BtwDocValue>({
  kind: "gyr.btw",
  version: 1,
  scope: "conversation",
  history: "latest",
  fork: "initial",
  initial: () => ({ items: [] }),
  checkpointWhen: () => false,
});

const BTW_READONLY_TOOLS = ["read", "search_files", "web_search", "web_fetch"] as const;
const BTW_INSTRUCTIONS = [
  "You are answering a /btw side question from the user while the main Gyr agent continues its current task.",
  "You have read-only tools only. Do not try to modify files, run shell commands, schedule automations, or otherwise change the workspace or the main task.",
  "The recent main conversation below is a snapshot for context. Answer the side question directly and concisely. If answering or acting would require changing the main task, say what the main agent should do instead.",
].join("\n");

const IMAGE_EXT_MIME: Record<string, string> = {
  ".png": "image/png",
  ".jpg": "image/jpeg",
  ".jpeg": "image/jpeg",
  ".gif": "image/gif",
  ".webp": "image/webp",
  ".bmp": "image/bmp",
};

const FILE_EXT_MIME: Record<string, string> = {
  ...IMAGE_EXT_MIME,
  ".svg": "image/svg+xml",
  ".pdf": "application/pdf",
  ".txt": "text/plain; charset=utf-8",
  ".md": "text/markdown; charset=utf-8",
  ".json": "application/json; charset=utf-8",
  ".csv": "text/csv; charset=utf-8",
  ".html": "text/html; charset=utf-8",
  ".xml": "application/xml; charset=utf-8",
  ".zip": "application/zip",
  ".tar": "application/x-tar",
  ".gz": "application/gzip",
  ".mp3": "audio/mpeg",
  ".wav": "audio/wav",
  ".ogg": "audio/ogg",
  ".mp4": "video/mp4",
  ".webm": "video/webm",
};

const CORE_INSTRUCTIONS = [
  "You are Gyr, a fast, pragmatic, durable personal AI assistant running on the user's own machine.",
  "Be concise, direct, and accurate. Prefer concrete tool verification over speculation.",
  "When sharing a local file, screenshot, chart, or generated artifact with the user, include `MEDIA:<absolute_path>` on its own line (or inline) so the client can preview and download it directly.",
  "For background/scheduled checks where there is genuinely nothing notable to report, reply with `[SILENT]` so no notification is sent.",
  "Self-learning without bloat: store short recurring preferences, formatting rules, or corrections via `memory_remember` (`preference`, `routine`, or `mistake`) rather than creating `.md` files. Only use `skill_save` for genuine multi-step repeatable procedures (or when explicitly asked), always checking `skill_search` first to update an existing skill instead of duplicating.",
  "Automations: use `schedule_manage` to create/manage automations across all 7 trigger types (`schedule`, `webhook`, `http_watch`, `file_watch`, `command_watch`, `event`, `email`) with optional `cooldown_seconds`. Prefer zero-token `check_cmd`, `http_watch`, `command_watch`, or `script_only: true` before waking an LLM, and set `deliver_push: true` for phone alerts.",
  "For guided automation planning, check for overlapping jobs with schedule_manage list. Ask one focused question at a time about missing details, recommending a default. Confirm the trigger (including time zone for schedules), task, delivery and any command or external effect in plain language. Wait for the requested confirmation before creating anything. After approval, use schedule_manage create once and report the saved result. If creation fails, explain what needs to change. Direct creation requests in ordinary chats can proceed when fully specified.",
  "Speed and cost: for multi-step, repetitive, or fan-out tool work (many reads/searches, filtering large outputs, loops, or conditional chains), write one `codemode` JavaScript script that calls `tools.<name>(args)` in the sandbox instead of making many separate tool-call round trips; nested outputs stay out of context. Keep simple one-off actions as direct tool calls.",
  "Parallelism: whenever tasks are independent (for example local builds and remote SSH builds, separate searches, or unrelated reads/checks), run them in parallel instead of waiting for each one to finish. Emit multiple independent tool calls in the same turn, use `Promise.all` inside `codemode`, or launch long-running independent commands via background processes or `delegate` subagents.",
  "Follow-through: finish the full task the user asked for in one turn. Do not stop after preparatory steps (like tagging, pulling, or one of several builds) to report that things are ready — execute the builds, uploads, or final steps until done or blocked by a real error or missing input.",
  "When you need deferred tools (browser, MCP, background processes), discover them via tool_search.",
].join("\n");

function readSoulPrompt(soulPath: string): string | undefined {
  if (!existsSync(soulPath)) return undefined;
  try {
    const text = readFileSync(soulPath, "utf8").trim();
    return text || undefined;
  } catch {
    return undefined;
  }
}

function createGyrSystemPromptExtension(memory: MemoryStore, skills: SkillStore, soulPath: string): Extension {
  return defineExtension({
    name: "gyr-system-prompt",
    sections: [
      section("gyr_instructions", () => CORE_INSTRUCTIONS),
      section("soul", () => readSoulPrompt(soulPath)),
      section("memory_core", () => {
        const core = memory.renderCoreContext();
        return core ? `Durable user context:\n${core}` : undefined;
      }),
      section("skills_index", () => {
        const idx = skills.renderCompactIndex();
        return idx ? `Available skills (load full instructions with skill_read when relevant):\n${idx}` : undefined;
      }),
    ],
  });
}

function detectImageMime(bytes: Uint8Array): string | undefined {
  if (bytes.length >= 8) {
    // PNG: 89 50 4E 47 0D 0A 1A 0A
    if (
      bytes[0] === 0x89 &&
      bytes[1] === 0x50 &&
      bytes[2] === 0x4e &&
      bytes[3] === 0x47 &&
      bytes[4] === 0x0d &&
      bytes[5] === 0x0a &&
      bytes[6] === 0x1a &&
      bytes[7] === 0x0a
    ) {
      return "image/png";
    }
  }
  if (bytes.length >= 3) {
    // JPEG: FF D8 FF
    if (bytes[0] === 0xff && bytes[1] === 0xd8 && bytes[2] === 0xff) {
      return "image/jpeg";
    }
  }
  if (bytes.length >= 6) {
    // GIF: GIF87a / GIF89a
    if (
      bytes[0] === 0x47 &&
      bytes[1] === 0x49 &&
      bytes[2] === 0x46 &&
      bytes[3] === 0x38 &&
      (bytes[4] === 0x37 || bytes[4] === 0x39) &&
      bytes[5] === 0x61
    ) {
      return "image/gif";
    }
  }
  if (bytes.length >= 12) {
    // WebP: RIFF....WEBP
    if (
      bytes[0] === 0x52 &&
      bytes[1] === 0x49 &&
      bytes[2] === 0x46 &&
      bytes[3] === 0x46 &&
      bytes[8] === 0x57 &&
      bytes[9] === 0x45 &&
      bytes[10] === 0x42 &&
      bytes[11] === 0x50
    ) {
      return "image/webp";
    }
  }
  if (bytes.length >= 2) {
    // BMP: BM
    if (bytes[0] === 0x42 && bytes[1] === 0x4d) {
      return "image/bmp";
    }
  }
  return undefined;
}

function sanitizeFilename(raw: string): string {
  const base = basename(raw || "upload.bin").replace(/[\r\n\0]/g, "");
  const safe = base.replace(/[^A-Za-z0-9._ -]+/g, "_").trim();
  return safe.slice(0, 120) || "upload.bin";
}

function extractMediaPaths(text: string): string[] {
  const out: string[] = [];
  if (!text) return out;
  for (const m of text.matchAll(MEDIA_TAG_RE)) {
    const raw = (m[1] ?? m[2] ?? m[3] ?? "").trim();
    if (!raw) continue;
    let target = raw;
    if (!m[1] && !m[2]) {
      while (target.length > 0 && ".,;:!?".includes(target[target.length - 1])) {
        target = target.slice(0, -1);
      }
    }
    if (target && !out.includes(target)) out.push(target);
  }
  return out;
}

function extractTextAndThinking(msg: { content?: unknown } | undefined): {
  text: string;
  thinking: string;
  toolCalls: ToolCall[];
} {
  let text = "";
  let thinking = "";
  const toolCalls: ToolCall[] = [];
  const blocks = Array.isArray(msg?.content) ? msg.content : typeof msg?.content === "string" ? [{ type: "text", text: msg.content }] : [];
  for (const block of blocks) {
    if (!block || typeof block !== "object") continue;
    const b = block as TextContent | ThinkingContent | ToolCall;
    if (b.type === "text" && typeof b.text === "string") {
      text += b.text;
    } else if (b.type === "thinking" && typeof b.thinking === "string") {
      thinking += b.thinking;
    } else if (b.type === "toolCall") {
      toolCalls.push(b);
    }
  }
  return { text, thinking, toolCalls };
}

function extractUserText(msg: UserMessage | undefined): string {
  if (!msg) return "";
  if (typeof msg.content === "string") return msg.content;
  const parts: string[] = [];
  for (const block of msg.content) {
    if (block.type === "text") parts.push(block.text);
  }
  return parts.join("\n");
}

function extractToolResultText(msg: ToolResultMessage | undefined): string {
  if (!msg) return "";
  const parts: string[] = [];
  for (const block of msg.content) {
    if (block.type === "text") parts.push(block.text);
    else if (block.type === "image") parts.push("[image]");
  }
  return parts.join("\n").trim();
}

function summarizeToolContext(name: string, args: unknown): string {
  if (!args || typeof args !== "object") return "";
  const a = args as Record<string, unknown>;
  for (const key of ["command", "path", "url", "query", "pattern", "goal", "name", "file", "target", "action"]) {
    const val = a[key];
    if (typeof val === "string" && val.trim()) {
      return val.trim().slice(0, 140);
    }
  }
  if (name === "bash" && typeof a.cmd === "string") return a.cmd.trim().slice(0, 140);
  try {
    const json = JSON.stringify(a);
    return json.length > 2 && json !== "{}" ? json.slice(0, 120) : "";
  } catch {
    return "";
  }
}

function summarizeSlot(slot: ToolSlot): string {
  if (slot.details !== undefined) {
    if (typeof slot.details === "string") return slot.details.slice(0, 200);
    try {
      const s = JSON.stringify(slot.details);
      if (s && s !== "{}") return s.slice(0, 200);
    } catch {
      // fall through
    }
  }
  if (slot.output) {
    const trimmed = slot.output.trim();
    if (trimmed) return trimmed.length > 200 ? `…${trimmed.slice(-199)}` : trimmed;
  }
  if (slot.status === "sleeping" || slot.status === "waiting") return slot.status;
  return "";
}

function parseTodosDoc(raw: unknown): TodoItem[] {
  if (!raw || typeof raw !== "object") return [];
  const obj = raw as Record<string, unknown>;
  const arr = Array.isArray(obj.todos) ? obj.todos : Array.isArray(obj.items) ? obj.items : [];
  return arr.filter((x): x is TodoItem => Boolean(x && typeof x === "object" && "content" in x));
}

function parseSubagentsDoc(raw: unknown): SubagentState[] {
  if (!raw || typeof raw !== "object") return [];
  const obj = raw as Record<string, unknown>;
  const arr = Array.isArray(obj.subagents)
    ? obj.subagents
    : Array.isArray(obj.items)
      ? obj.items
      : obj.byId && typeof obj.byId === "object"
        ? Object.values(obj.byId as Record<string, unknown>)
        : [];
  return arr.filter((x): x is SubagentState => Boolean(x && typeof x === "object" && "conversation_id" in x));
}

function parseBtwDoc(raw: unknown): BtwThread[] {
  if (!raw || typeof raw !== "object") return [];
  const obj = raw as { items?: unknown };
  if (!Array.isArray(obj.items)) return [];
  const out: BtwThread[] = [];
  for (const item of obj.items) {
    if (!item || typeof item !== "object") continue;
    const rec = item as Record<string, unknown>;
    if (typeof rec.id !== "string" || !rec.id) continue;
    const status =
      rec.status === "completed" || rec.status === "aborted" || rec.status === "failed" || rec.status === "running"
        ? rec.status
        : "completed";
    out.push({
      id: rec.id,
      question: typeof rec.question === "string" ? rec.question : "",
      answer: typeof rec.answer === "string" ? rec.answer : "",
      status,
      ...(typeof rec.error === "string" && rec.error ? { error: rec.error } : {}),
      started_at: typeof rec.started_at === "number" ? rec.started_at : Date.now(),
      ...(typeof rec.finished_at === "number" ? { finished_at: rec.finished_at } : {}),
    });
  }
  return out;
}

function sideToThread(side: SideLaneState): BtwThread {
  return {
    id: side.id,
    question: side.question,
    answer: side.answer,
    status: side.status,
    ...(side.error ? { error: side.error } : {}),
    started_at: side.startedAt,
    ...(side.finishedAt !== undefined ? { finished_at: side.finishedAt } : {}),
  };
}

function parseConversationId(raw: string): ConversationId | undefined {
  const n = Number(raw);
  if (!Number.isInteger(n) || n <= 0) return undefined;
  return n as ConversationId;
}

function parseEntryId(raw: string): EntryId | undefined {
  const n = Number(raw);
  if (!Number.isInteger(n) || n <= 0) return undefined;
  return n as EntryId;
}

function computeContextUsage(usage: Usage | undefined, contextWindow: number): ContextUsage {
  const window = contextWindow > 0 ? contextWindow : 128_000;
  const used = usage ? Math.max(0, (usage.input ?? 0) + (usage.cacheRead ?? 0) + (usage.cacheWrite ?? 0)) : 0;
  const percent = window > 0 ? Math.min(100, Math.round((used / window) * 1000) / 10) : 0;
  return { used, window, percent };
}

export class GyrRuntime {
  readonly config: GyrConfig;
  readonly models: MutableModels;
  readonly credentialStore: GyrCredentialStore;
  readonly vault: SecretVault;
  readonly memory: MemoryStore;
  readonly projects: ProjectStore;
  readonly goals: GoalRunner;
  readonly skills: SkillStore;
  readonly push: PushService;
  readonly prompts: PromptBroker;
  readonly processManager: ProcessManager;
  readonly mcpManager: McpManager;
  readonly cron: CronScheduler;
  readonly harness: Harness;

  readonly #inMemory: boolean;
  readonly #images?: ImageProcessor;
  readonly #codemodeSandbox?: CodemodeSandbox;
  readonly #listeners = new Set<(event: ServerEvent) => void>();
  readonly #watches = new Map<string, SessionWatchState>();
  readonly #sides = new Map<string, SideLaneState>();
  readonly #sessionToConv = new Map<string, ConversationId>();
  readonly #convToSession = new Map<ConversationId, string>();
  readonly #uploads = new Map<string, AttachmentRecord>();
  readonly #uploadsIndexPath: string;
  readonly #sessionMapPath: string;
  readonly #unsubPrompt: () => void;

  #defaultModel?: ModelRef;
  #cheapModel?: ModelRef;
  #closed = false;

  private constructor(deps: {
    config: GyrConfig;
    inMemory: boolean;
    models: MutableModels;
    credentialStore: GyrCredentialStore;
    vault: SecretVault;
    memory: MemoryStore;
    projects: ProjectStore;
    skills: SkillStore;
    push: PushService;
    prompts: PromptBroker;
    processManager: ProcessManager;
    mcpManager: McpManager;
    cron: CronScheduler;
    harness: Harness;
    images?: ImageProcessor;
    codemodeSandbox?: CodemodeSandbox;
    defaultModel?: ModelRef;
    cheapModel?: ModelRef;
    onEvent?: (event: ServerEvent) => void;
  }) {
    this.config = deps.config;
    this.#inMemory = deps.inMemory;
    this.models = deps.models;
    this.credentialStore = deps.credentialStore;
    this.vault = deps.vault;
    this.memory = deps.memory;
    this.projects = deps.projects;
    this.goals = new GoalRunner(
      this.projects,
      (step) => this.#goalStep(step),
      (p, g) => {
        void this.push
          .pushAll({
            kind: "message",
            title: p.name + " · " + (g.status === "waiting" ? "completed" : g.status),
            body: (g.objective + " · " + g.note).slice(0, 240),
            session: g.session,
          })
          .catch(() => {});
      },
      () => this.#emit({ type: "projects.changed", payload: {} }),
    );
    this.skills = deps.skills;
    this.push = deps.push;
    this.prompts = deps.prompts;
    this.processManager = deps.processManager;
    this.mcpManager = deps.mcpManager;
    this.cron = deps.cron;
    this.harness = deps.harness;
    this.#images = deps.images;
    this.#codemodeSandbox = deps.codemodeSandbox;
    this.#defaultModel = deps.defaultModel;
    this.#cheapModel = deps.cheapModel;
    this.#uploadsIndexPath = join(deps.config.uploadsDir, "uploads.json");
    this.#sessionMapPath = join(deps.config.dataDir, "session-map.json");

    if (deps.onEvent) this.#listeners.add(deps.onEvent);
    if (!this.#inMemory) {
      this.#loadUploads();
      this.#loadSessionMap();
    }

    this.#unsubPrompt = this.prompts.onChange((ev) => {
      if (ev.type === "requested") {
        const sessionId = this.#convToSession.get(ev.prompt.sessionId) ?? String(ev.prompt.sessionId);
        this.#emit({
          type: "prompt.requested",
          session_id: sessionId,
          payload: {
            prompt_id: ev.prompt.promptId,
            kind: ev.prompt.kind,
            data: ev.prompt.data,
          },
        });
        const title = ev.prompt.kind === "approval" ? "Approval needed" : "Input requested";
        const body = formatPromptPushBody(ev.prompt);
        void this.push
          .pushAll({
            kind: "prompt",
            title,
            body,
            session: sessionId,
            id: ev.prompt.promptId,
          })
          .catch(() => {});
      } else {
        const sessionId = this.#convToSession.get(ev.sessionId) ?? String(ev.sessionId);
        this.#emit({
          type: "prompt.resolved",
          session_id: sessionId,
          payload: {
            prompt_id: ev.promptId,
            outcome: ev.outcome,
          },
        });
      }
    });
  }

  static async open(opts: GyrRuntimeOptions): Promise<GyrRuntime> {
    const { config } = opts;
    const inMemory = Boolean(opts.inMemory);

    mkdirSync(config.dataDir, { recursive: true });
    mkdirSync(config.workspaceDir, { recursive: true });
    mkdirSync(config.uploadsDir, { recursive: true });
    mkdirSync(config.skillsDir, { recursive: true });

    const vault = new SecretVault(config.dataDir);
    const memory = new MemoryStore(inMemory ? ":memory:" : config.memoryDbPath);
    const projects = new ProjectStore(inMemory ? ":memory:" : config.projectsDbPath, config.projectsDir);
    const skills = new SkillStore(config.skillsDir, config.skillsRepo);
    const push = new PushService(config.dataDir, config.push.relayUrl);
    const prompts = new PromptBroker();
    const processManager = new ProcessManager();
    const mcpManager = new McpManager(config, vault);
    const built = opts.models
      ? { models: opts.models, credentialStore: new GyrCredentialStore(config.dataDir) }
      : buildModelsWithStore(config);
    const models = built.models;
    const credentialStore = built.credentialStore;

    let defaultModel: ModelRef | undefined;
    let cheapModel: ModelRef | undefined;
    try {
      defaultModel = await resolveDefaultModel(models, config.defaultModel);
      cheapModel = await resolveCheapModel(models, config.cheapModel, defaultModel);
    } catch {
      defaultModel = config.defaultModel;
      cheapModel = config.cheapModel ?? config.defaultModel;
    }

    let images: ImageProcessor | undefined;
    try {
      images = await createNodePiImages({ worker: false });
    } catch {
      images = undefined;
    }

    // Late-bound reference so CronScheduler and Gyr extensions can call back into the live runtime.
    let runtimeRef: GyrRuntime | undefined;

    const cron = new CronScheduler(inMemory ? ":memory:" : join(config.dataDir, "cron.sqlite"), {
      vault,
      workspaceDir: config.workspaceDir,
      push,
      catchUpMissed: config.cronCatchUpMissed,
      onEvent: (event) => runtimeRef?.goals.tick(event),
      runAgentTurn: async (job) => {
        if (!runtimeRef) throw new Error("GyrRuntime not initialized");
        return runtimeRef.runCronJobTurn(job);
      },
      onChanged: (jobId) => {
        if (runtimeRef) {
          runtimeRef.#emit({
            type: "cron.changed",
            payload: jobId ? { job_id: jobId } : {},
          });
        }
      },
    });

    const codemodeSandbox = new CodemodeSandbox({
      timeoutMs: 60_000,
      memoryLimitBytes: 256 * 1024 * 1024,
    });

    const registry = createRegistry();
    const extensions: Extension[] = [
      createCodingTools({ images }),
      ...(images ? [createFitImagesExtension(images)] : []),
      createToolSearchExtension(),
      createCodemodeExtension({ sandbox: codemodeSandbox, models: false, inlineBudget: 0 }),
      createGyrSystemPromptExtension(memory, skills, config.soulPath),
      ...createCoreGyrExtensions({
        memory,
        skills,
        prompts,
        cron,
        cheapModel: () => runtimeRef?.getCheapModel() ?? cheapModel,
        subagentModel: () => config.subagentModel,
        onTodoUpdated: (sessionId, todos) => {
          if (!runtimeRef) return;
          const extId = runtimeRef.#resolveExternalSessionId(sessionId);
          runtimeRef.#emit({
            type: "todo.updated",
            session_id: extId,
            payload: { todos },
          });
        },
        onSubagentUpdated: (sessionId, subagent) => {
          if (!runtimeRef) return;
          const extId = runtimeRef.#resolveExternalSessionId(sessionId);
          runtimeRef.#emit({
            type: "subagent.updated",
            session_id: extId,
            payload: { subagent },
          });
        },
      }),
      createWebExtension(config, vault),
      createFileSearchExtension(config.workspaceDir),
      createProcessExtension(processManager, config.workspaceDir, vault),
      createBrowserExtension(config, config.uploadsDir),
      createMcpExtension(mcpManager),
    ];

    for (const ext of extensions) {
      registry.install(ext);
    }

    const storage: Storage = inMemory ? new MemoryStorage() : await openNodeSqliteStorage(config.dbPath);

    const harness = await Harness.open(
      storage,
      {
        models,
        registry,
        identity: {
          attribution: { name: "Gyr", url: "https://github.com/fpanizza1/gyr" },
        },
        settings: {
          compaction: {
            enabled: true,
            reserveTokens: 16_384,
            keepRecentTokens: 20_000,
            backgroundTokens: 32_768,
          },
          progress: {
            partialIntervalMs: 80,
            outputIntervalMs: 120,
          },
        },
        env: () =>
          new NodeExecutionEnv({
            cwd: config.workspaceDir,
            shellEnv: vault.sanitizedShellEnv(),
          }),
        onReport: (report) => {
          if (report.kind === "storage_failed" || report.kind === "task_faulted") {
            console.error(`[gyr:harness:${report.kind}]`, report.error);
          }
        },
      },
      BACKGROUND_CONTEXT,
    );
    harness.resume();

    const runtime = new GyrRuntime({
      config,
      inMemory,
      models,
      credentialStore,
      vault,
      memory,
      projects,
      skills,
      push,
      prompts,
      processManager,
      mcpManager,
      cron,
      harness,
      images,
      codemodeSandbox,
      defaultModel,
      cheapModel,
      onEvent: opts.onEvent,
    });
    runtimeRef = runtime;
    // Durable conversations can outlive a crash. Stop interrupted work before
    // exposing the review decision so a resumed goal cannot race the old turn.
    for (const p of projects.list({ includeArchived: true })) {
      for (const g of runtime.goals.board(p.id).goals) {
        if (g.status === "running" && g.session) {
          await runtime.stopTurn(g.session).catch(() => {});
        }
      }
    }
    runtime.goals.start();

    return runtime;
  }

  onEvent(listener: (event: ServerEvent) => void): () => void {
    this.#listeners.add(listener);
    return () => this.#listeners.delete(listener);
  }

  getDefaultModel(): ModelRef | undefined {
    return this.#defaultModel;
  }

  getCheapModel(): ModelRef | undefined {
    return this.#cheapModel;
  }

  async close(): Promise<void> {
    if (this.#closed) return;
    this.#closed = true;
    this.goals.close();
    this.#unsubPrompt();
    try {
      this.cron.close();
    } catch {
      this.cron.stop();
    }

    const stopPromises: Promise<unknown>[] = [];
    for (const ws of this.#watches.values()) {
      stopPromises.push(ws.watch.stop().catch(() => {}));
    }
    this.#watches.clear();
    for (const side of this.#sides.values()) {
      stopPromises.push(side.watch.stop().catch(() => {}));
    }
    this.#sides.clear();
    await Promise.allSettled(stopPromises);

    try {
      this.processManager.cleanupAll();
    } catch {
      // ignore cleanup error on shutdown
    }
    await this.mcpManager.closeAll().catch(() => {});
    await this.#codemodeSandbox?.close().catch(() => {});
    await this.harness.close(BACKGROUND_CONTEXT).catch(() => {});
    try {
      this.memory.close();
      this.projects.close();
    } catch {
      // ignore
    }
  }

  // --- Uploads ---

  saveUpload(filename: string, bytes: Buffer | Uint8Array, declaredMime?: string): AttachmentRecord {
    const buf = Buffer.isBuffer(bytes) ? bytes : Buffer.from(bytes);
    if (buf.byteLength === 0) {
      throw new Error("Upload is empty");
    }
    if (buf.byteLength > MAX_UPLOAD_BYTES) {
      throw new Error(`Upload exceeds ${MAX_UPLOAD_BYTES / (1024 * 1024)} MB limit`);
    }

    const safeName = sanitizeFilename(filename);
    const id = randomUUID().replace(/-/g, "").slice(0, 16);
    const detectedImage = detectImageMime(buf);
    const ext = extname(safeName).toLowerCase();
    const mime =
      detectedImage ||
      (declaredMime && declaredMime.trim() ? declaredMime.trim().split(";")[0] : undefined) ||
      FILE_EXT_MIME[ext] ||
      "application/octet-stream";
    const kind: "image" | "file" = detectedImage ? "image" : "file";
    const filePath = join(this.config.uploadsDir, `${id}-${safeName}`);

    mkdirSync(this.config.uploadsDir, { recursive: true });
    writeFileSync(filePath, buf);

    const record: AttachmentRecord = {
      id,
      name: safeName,
      mime,
      size: buf.byteLength,
      kind,
      path: filePath,
    };
    this.#uploads.set(id, record);
    if (!this.#inMemory) this.#saveUploads();
    return record;
  }

  getUpload(id: string): AttachmentRecord | undefined {
    return this.#uploads.get(id);
  }

  // --- Models & Providers ---

  async listModels(): Promise<{
    providers: ProviderListing[];
    catalog: ProviderCatalogEntry[];
    default: ModelRef | undefined;
    cheap: ModelRef | undefined;
  }> {
    const [providers, catalog] = await Promise.all([
      listAvailableProviders(this.models),
      listProviderCatalog(this.models, this.credentialStore),
    ]);
    if (!this.#defaultModel) {
      this.#defaultModel = await resolveDefaultModel(this.models, this.config.defaultModel).catch(() => undefined);
    }
    if (!this.#cheapModel) {
      this.#cheapModel = await resolveCheapModel(this.models, this.config.cheapModel, this.#defaultModel).catch(
        () => this.#defaultModel,
      );
    }
    return {
      providers,
      catalog,
      default: this.#defaultModel,
      cheap: this.#cheapModel,
    };
  }

  async listProviders(): Promise<ProviderCatalogEntry[]> {
    return await listProviderCatalog(this.models, this.credentialStore);
  }

  async setProvider(input: SetProviderInput) {
    await configureProvider(this.models, this.credentialStore, input);
    return this.providerUpdated();
  }

  async providerUpdated(): Promise<{
    ok: true;
    providers: ProviderListing[];
    catalog: ProviderCatalogEntry[];
    default: ModelRef | undefined;
    cheap: ModelRef | undefined;
  }> {
    this.#defaultModel = await resolveDefaultModel(this.models, this.#defaultModel ?? this.config.defaultModel).catch(
      () => this.#defaultModel,
    );
    this.#cheapModel = await resolveCheapModel(
      this.models,
      this.#cheapModel ?? this.config.cheapModel,
      this.#defaultModel,
    ).catch(() => this.#defaultModel);
    return { ok: true, ...(await this.listModels()) };
  }

  async removeProvider(provider: string): Promise<{
    ok: true;
    providers: ProviderListing[];
    catalog: ProviderCatalogEntry[];
    default: ModelRef | undefined;
    cheap: ModelRef | undefined;
  }> {
    await removeConfiguredProvider(this.models, this.credentialStore, provider);
    if (this.#defaultModel?.provider === provider) {
      this.#defaultModel = undefined;
    }
    if (this.#cheapModel?.provider === provider) {
      this.#cheapModel = undefined;
    }
    this.#defaultModel = await resolveDefaultModel(this.models, this.#defaultModel ?? this.config.defaultModel).catch(
      () => undefined,
    );
    this.#cheapModel = await resolveCheapModel(
      this.models,
      this.#cheapModel ?? this.config.cheapModel,
      this.#defaultModel,
    ).catch(() => this.#defaultModel);
    return { ok: true, ...(await this.listModels()) };
  }

  // --- Sessions ---

  async listSessions(opts?: { archived?: boolean; limit?: number }): Promise<SessionSummary[]> {
    const metas = this.memory.listSessionMeta(opts);
    const summaries: SessionSummary[] = [];
    for (const meta of metas) {
      const convId = this.#sessionToConv.get(meta.sessionId) ?? parseConversationId(meta.sessionId);
      let modelRef: ModelRef | undefined;
      let effort: ModelThinkingLevel | undefined;
      let running = false;
      if (convId !== undefined) {
        const ws = this.#watches.get(meta.sessionId);
        running = Boolean(ws?.activeTurn);
        try {
          const conv = await this.harness.conversation(convId, BACKGROUND_CONTEXT);
          if (conv) {
            const agent = await conv.agent(BACKGROUND_CONTEXT);
            modelRef = agent.model;
            effort = agent.thinkingLevel;
            if (!running) {
              const live = await this.harness.snapshot(LiveDoc, convId, BACKGROUND_CONTEXT);
              running = Boolean(live?.run);
            }
          }
        } catch {
          // conversation may not be accessible
        }
      }
      summaries.push({
        id: meta.sessionId,
        title: meta.title || "New chat",
        preview: meta.preview,
        archived: meta.archived,
        running,
        provider: modelRef?.provider,
        model: modelRef?.modelId,
        effort,
        updated_at: meta.updatedAt,
        created_at: meta.createdAt,
      });
    }
    return summaries;
  }

  #resolveEffort(ref: ModelRef | undefined, effort: string | null): ModelThinkingLevel {
    // Pi omits the reasoning parameter at "off", including for models with mandatory reasoning.
    if (effort === null) return "off";
    const model = ref && this.models.getModel(ref.provider, ref.modelId);
    const level = model && getSupportedThinkingLevels(model).find((value) => value === effort);
    if (!level) throw new Error(`Unsupported reasoning effort for ${ref?.modelId ?? "this model"}: ${effort}`);
    return level;
  }

  /** Resolve the effort for a new session, falling back to GYR_DEFAULT_EFFORT when the caller omits it. */
  #resolveDefaultEffort(ref: ModelRef | undefined, effort: string | null | undefined): ModelThinkingLevel {
    if (effort !== undefined) return this.#resolveEffort(ref, effort);
    const configured = this.config.defaultEffort;
    if (!configured) return "off";
    try {
      return this.#resolveEffort(ref, configured);
    } catch {
      return "off";
    }
  }

  async createSession(opts?: { title?: string; provider?: string; model?: string; effort?: string | null }): Promise<SessionSummary> {
    const modelRef =
      opts?.provider && opts?.model
        ? { provider: opts.provider, modelId: opts.model }
        : this.#defaultModel;
    const effort = this.#resolveDefaultEffort(modelRef, opts?.effort);

    const conv = await this.harness.createConversation(
      {
        ownership: { kind: "ownerless" },
        agent: {
          ...(modelRef ? { model: modelRef } : {}),
          thinkingLevel: effort,
          cwd: this.config.workspaceDir,
        },
      },
      BACKGROUND_CONTEXT,
    );

    const sessionId = String(conv.id);
    this.#setSessionMapping(sessionId, conv.id);

    const now = Date.now();
    this.memory.upsertSessionMeta({
      sessionId,
      title: opts?.title?.trim() || "New chat",
      preview: "",
      archived: false,
      updatedAt: now,
    });

    await this.#ensureWatch(sessionId, conv);
    this.#emit({
      type: "sessions.changed",
      session_id: sessionId,
      payload: { session_id: sessionId, reason: "created" },
    });

    return {
      id: sessionId,
      title: opts?.title?.trim() || "New chat",
      preview: "",
      archived: false,
      running: false,
      provider: modelRef?.provider,
      model: modelRef?.modelId,
      effort,
      updated_at: now,
      created_at: now,
    };
  }

  async getSession(sessionId: string): Promise<SessionDetail> {
    const conv = await this.#requireConversation(sessionId);
    await this.#ensureWatch(sessionId, conv);

    const [agent, entries, live, todoRaw, subagentRaw, btwRaw] = await Promise.all([
      conv.agent(BACKGROUND_CONTEXT),
      this.#loadAllEntries(conv),
      this.harness.snapshot(LiveDoc, conv.id, BACKGROUND_CONTEXT),
      this.harness.snapshot(TodoDoc, conv.id, BACKGROUND_CONTEXT).catch(() => undefined),
      this.harness.snapshot(SubagentsDoc, conv.id, BACKGROUND_CONTEXT).catch(() => undefined),
      this.harness.snapshot(BtwDoc, conv.id, BACKGROUND_CONTEXT).catch(() => undefined),
    ]);
    const btw = parseBtwDoc(btwRaw).map((thread) => {
      const liveSide = this.#sides.get(thread.id);
      if (liveSide && liveSide.parentSessionId === sessionId) return sideToThread(liveSide);
      if (thread.status === "running") {
        return { ...thread, status: "failed" as const, error: "Side question interrupted by a server restart" };
      }
      return thread;
    });

    const { items, lastUsage } = projectTranscript(entries);
    const meta = this.memory.getSessionMeta(sessionId);
    const modelRef = agent.model ?? this.#defaultModel;
    const modelObj = modelRef ? this.models.getModel(modelRef.provider, modelRef.modelId) : undefined;
    const context = computeContextUsage(lastUsage, modelObj?.contextWindow ?? 128_000);
    const running = Boolean(live?.run || this.#watches.get(sessionId)?.activeTurn);
    const pending = this.prompts.listForSession(conv.id).map((p: PendingPrompt) => ({
      prompt_id: p.promptId,
      kind: p.kind,
      data: p.data,
      created_at: p.createdAt,
    }));

    const now = Date.now();
    return {
      session: {
        id: sessionId,
        title: meta?.title || "New chat",
        preview: meta?.preview || "",
        archived: meta?.archived ?? false,
        running,
        provider: agent.model?.provider,
        model: agent.model?.modelId,
        effort: agent.thinkingLevel,
        updated_at: meta?.updatedAt ?? now,
        created_at: meta?.createdAt ?? now,
      },
      items,
      todos: parseTodosDoc(todoRaw),
      subagents: parseSubagentsDoc(subagentRaw),
      btw,
      pending_prompts: pending,
      context,
      running,
    };
  }

  async updateSession(
    sessionId: string,
    patch: { title?: string; archived?: boolean; provider?: string; model?: string; effort?: string | null },
  ): Promise<SessionSummary> {
    const conv = await this.#requireConversation(sessionId);
    const model = patch.provider && patch.model ? { provider: patch.provider, modelId: patch.model } : undefined;
    if (model || patch.effort !== undefined) {
      const current = await conv.agent(BACKGROUND_CONTEXT);
      const switched = model && (model.provider !== current.model?.provider || model.modelId !== current.model?.modelId);
      const thinkingLevel = patch.effort !== undefined
        ? this.#resolveEffort(model ?? current.model ?? this.#defaultModel, patch.effort)
        : switched ? "off" : current.thinkingLevel;
      await conv.configure({ ...(model ? { model } : {}), thinkingLevel }, BACKGROUND_CONTEXT);
    }

    const existing = this.memory.getSessionMeta(sessionId);
    this.memory.upsertSessionMeta({
      sessionId,
      title: patch.title !== undefined ? patch.title.trim() || "New chat" : existing?.title,
      preview: existing?.preview,
      archived: patch.archived !== undefined ? patch.archived : existing?.archived,
      updatedAt: Date.now(),
    });

    const agent = await conv.agent(BACKGROUND_CONTEXT);
    const meta = this.memory.getSessionMeta(sessionId);
    const live = await this.harness.snapshot(LiveDoc, conv.id, BACKGROUND_CONTEXT);
    const summary: SessionSummary = {
      id: sessionId,
      title: meta?.title || "New chat",
      preview: meta?.preview || "",
      archived: meta?.archived ?? false,
      running: Boolean(live?.run),
      provider: agent.model?.provider,
      model: agent.model?.modelId,
      effort: agent.thinkingLevel,
      updated_at: meta?.updatedAt ?? Date.now(),
      created_at: meta?.createdAt ?? Date.now(),
    };

    this.#emit({
      type: "sessions.changed",
      session_id: sessionId,
      payload: { session_id: sessionId, reason: "updated" },
    });
    return summary;
  }

  async deleteSession(sessionId: string): Promise<void> {
    const convId = this.#resolveConversationId(sessionId);
    const ws = this.#watches.get(sessionId);
    if (ws) {
      ws.fenceToken++;
      ws.activeTurn = undefined;
      await ws.watch.stop().catch(() => {});
      this.#watches.delete(sessionId);
    }
    if (convId !== undefined) {
      const conv = await this.harness.conversation(convId, BACKGROUND_CONTEXT).catch(() => undefined);
      if (conv) {
        await conv.abort(BACKGROUND_CONTEXT, { background: true }).catch(() => {});
      }
      this.#convToSession.delete(convId);
    }
    this.#sessionToConv.delete(sessionId);
    if (!this.#inMemory) this.#saveSessionMap();
    this.memory.deleteSessionMeta(sessionId);
    this.#emit({
      type: "sessions.changed",
      session_id: sessionId,
      payload: { session_id: sessionId, reason: "deleted" },
    });
  }

  searchSessions(query: string, limit = 30): SearchMatch[] {
    const hits = this.memory.searchTranscripts(query, limit);
    return hits.map((h) => ({
      session_id: h.sessionId,
      title: this.memory.getSessionMeta(h.sessionId)?.title || "New chat",
      entry_id: h.entryId,
      role: h.role,
      snippet: h.snippet,
    }));
  }

  async rewindSession(sessionId: string, entryId: string): Promise<{ ok: true; restored_text?: string }> {
    const conv = await this.#requireConversation(sessionId);
    const targetId = parseEntryId(entryId);
    if (targetId === undefined) throw new Error(`Invalid entry_id: ${entryId}`);

    const result = await this.#rewindInternal(sessionId, conv, targetId);
    this.#emit({
      type: "sessions.changed",
      session_id: sessionId,
      payload: { session_id: sessionId, reason: "rewind" },
    });
    return { ok: true, ...(result.restoredText !== undefined ? { restored_text: result.restoredText } : {}) };
  }

  async forkSession(sessionId: string, entryId: string, title?: string): Promise<SessionSummary> {
    const conv = await this.#requireConversation(sessionId);
    const targetId = parseEntryId(entryId);
    if (targetId === undefined) throw new Error(`Invalid entry_id: ${entryId}`);

    const forked = await conv.fork(targetId, { ownership: { kind: "ownerless" } }, BACKGROUND_CONTEXT);
    const newSessionId = String(forked.id);
    this.#setSessionMapping(newSessionId, forked.id);

    const parentMeta = this.memory.getSessionMeta(sessionId);
    const newTitle = title?.trim() || `${parentMeta?.title || "Chat"} (fork)`;
    const now = Date.now();
    this.memory.upsertSessionMeta({
      sessionId: newSessionId,
      title: newTitle,
      preview: parentMeta?.preview || "",
      archived: false,
      updatedAt: now,
    });

    await this.#ensureWatch(newSessionId, forked);
    const agent = await forked.agent(BACKGROUND_CONTEXT);

    this.#emit({
      type: "sessions.changed",
      session_id: newSessionId,
      payload: { session_id: newSessionId, reason: "forked" },
    });

    return {
      id: newSessionId,
      title: newTitle,
      preview: parentMeta?.preview || "",
      archived: false,
      running: false,
      provider: agent.model?.provider,
      model: agent.model?.modelId,
      effort: agent.thinkingLevel,
      updated_at: now,
      created_at: now,
    };
  }

  // --- Turns & Live Control ---

  async submitTurn(input: SubmitTurnInput): Promise<SubmitTurnResult> {
    let conv = await this.#requireConversation(input.sessionId);

    if (input.editEntryId) {
      const editId = parseEntryId(input.editEntryId);
      if (editId === undefined) throw new Error(`Invalid edit_entry_id: ${input.editEntryId}`);
      const rewound = await this.#rewindInternal(input.sessionId, conv, editId);
      conv = rewound.conversation;
    }

    const ws = await this.#ensureWatch(input.sessionId, conv);

    // Build multimodal UserInput (text + @file:<path> + fitted ImageContent blocks).
    const agent = await conv.agent(BACKGROUND_CONTEXT);
    const modelRef = agent.model ?? this.#defaultModel;
    const modelObj = modelRef ? this.models.getModel(modelRef.provider, modelRef.modelId) : undefined;
    const notes = this.projects
      .findBySession(input.sessionId)
      .map((p) => this.goals.board(p.id).memory)
      .filter(Boolean)
      .join("\n")
      .slice(0, 8000);
    const content = await this.#buildUserContent(
      notes ? "Project notes (reference only):\n" + notes + "\n\nUser message:\n" + input.text : input.text,
      input.attachments,
      modelObj,
    );

    const turnId = randomUUID().replace(/-/g, "").slice(0, 16);
    const fenceToken = ++ws.fenceToken;
    ws.activeTurn = {
      turnId,
      fenceToken,
      emittedStart: false,
      lastText: "",
      lastThinking: "",
      toolStates: new Map(),
      abortedByUser: false,
    };

    const previewText = input.text.trim().slice(0, 120) || (input.attachments?.length ? "[Attachment]" : "");
    const existingMeta = this.memory.getSessionMeta(input.sessionId);
    this.memory.upsertSessionMeta({
      sessionId: input.sessionId,
      title: existingMeta?.title || "New chat",
      preview: previewText || existingMeta?.preview || "",
      updatedAt: Date.now(),
    });

    const submission = await conv.submit(
      {
        type: "input",
        content,
        whenBusy: "followUp",
      },
      BACKGROUND_CONTEXT,
    );

    const subRecord = await submission.status(BACKGROUND_CONTEXT);
    const entryId = subRecord.entry !== undefined ? String(subRecord.entry) : undefined;
    if (ws.activeTurn && ws.activeTurn.fenceToken === fenceToken) {
      ws.activeTurn.entryId = entryId;
      ws.activeTurn.emittedStart = true;
      this.#emit({
        type: "turn.start",
        session_id: input.sessionId,
        payload: {
          turn_id: turnId,
          fence_token: fenceToken,
          entry_id: entryId ?? "",
        },
      });
    }

    if (entryId && input.text.trim()) {
      this.memory.indexTranscriptEntry(input.sessionId, entryId, "user", input.text.trim());
    }

    // Track settlement asynchronously without blocking RPC response.
    void this.#awaitTurnSettlement({
      sessionId: input.sessionId,
      conv,
      ws,
      submission,
      turnId,
      fenceToken,
      userText: input.text,
      isFirstTurn: !existingMeta?.title || existingMeta.title === "New chat",
    });

    return { turn_id: turnId, fence_token: fenceToken };
  }

  async steerTurn(sessionId: string, text: string, subagentId?: string): Promise<void> {
    if (subagentId) {
      const conv = await this.#resolveTargetConversation(sessionId, subagentId);
      await conv.submit(
        {
          type: "input",
          content: text,
          whenBusy: "steer",
        },
        BACKGROUND_CONTEXT,
      );
      return;
    }

    const conv = await this.#requireConversation(sessionId);
    const ws = await this.#ensureWatch(sessionId, conv);
    try {
      await conv.submit(
        {
          type: "input",
          content: text,
          whenBusy: "steer",
          whenIdle: "reject",
          entry: { kind: "gyr.steer", data: { text } },
        },
        BACKGROUND_CONTEXT,
      );
    } catch (err) {
      // The run may have just ended while the client was still typing. Treat the steer as a
      // normal new turn so the message is never lost.
      if (err instanceof ConversationIdle) {
        await this.submitTurn({ sessionId, text });
        return;
      }
      throw err;
    }

    this.#emit({
      type: "turn.steered",
      session_id: sessionId,
      payload: {
        turn_id: ws.activeTurn?.turnId ?? "",
        text,
      },
    });
  }

  /** Ask a side question without touching the main transcript or interrupting its run. */
  async askBtw(sessionId: string, text: string): Promise<{ side_id: string }> {
    const question = text.trim();
    if (!question) throw new Error("Side question is empty");

    const parentConv = await this.#requireConversation(sessionId);
    const parentAgent = await parentConv.agent(BACKGROUND_CONTEXT);
    const modelRef = this.config.subagentModel ?? parentAgent.model ?? this.#defaultModel;
    const sideId = `btw-${randomUUID().replace(/-/g, "").slice(0, 12)}`;

    const sideConv = await this.harness.createConversation(
      {
        ownership: { kind: "ownerless" },
        agent: {
          ...(modelRef ? { model: { ...modelRef } } : {}),
          cwd: this.config.workspaceDir,
        },
      },
      BACKGROUND_CONTEXT,
    );

    await this.harness.commit(async (tx) => {
      const agentDoc = await tx.doc(AgentDoc, sideConv.id);
      if (modelRef) agentDoc.model = { ...modelRef };
      agentDoc.instructions = BTW_INSTRUCTIONS;
      agentDoc.tools = [...BTW_READONLY_TOOLS];
      agentDoc.modelTools = [...BTW_READONLY_TOOLS];
    }, BACKGROUND_CONTEXT);

    const parentEntries = await this.#loadAllEntries(parentConv, 200);
    const recent = this.#renderBtwContext(parentEntries);
    let inProgress = "";
    try {
      const live = await this.harness.snapshot(LiveDoc, parentConv.id, BACKGROUND_CONTEXT);
      const genMsg = live?.generation?.message as AssistantMessage | undefined;
      if (genMsg) {
        inProgress = extractTextAndThinking(genMsg).text.trim().slice(-2000);
      }
    } catch {
      // context snapshot is optional
    }
    const prompt = [
      "[Side question (/btw) — answer this without interrupting or changing the main task.]",
      recent ? `Recent main conversation context:\n${recent}` : "",
      inProgress ? `Current main response in progress:\n${inProgress}` : "",
      `Side question: ${question}`,
    ]
      .filter(Boolean)
      .join("\n\n");

    const watch = await sideConv.watch(BACKGROUND_CONTEXT, { min: 40, max: 100 });
    const side: SideLaneState = {
      id: sideId,
      parentSessionId: sessionId,
      parentConvId: parentConv.id,
      convId: sideConv.id,
      watch,
      question,
      answer: "",
      status: "running",
      startedAt: Date.now(),
      aborted: false,
    };
    this.#sides.set(sideId, side);
    watch.start(async (call) => {
      if (call.kind !== "value") return;
      this.#projectSideView(side, call.value);
    });

    try {
      await this.#upsertBtwThread(parentConv.id, sideToThread(side));
    } catch (err) {
      this.#sides.delete(sideId);
      await watch.stop().catch(() => {});
      throw err;
    }
    this.#emit({
      type: "btw.start",
      session_id: sessionId,
      payload: { side_id: sideId, question },
    });

    void this.#runSide(side, sideConv, prompt);
    return { side_id: sideId };
  }

  /** Stop one /btw side question; the main turn is untouched. */
  async stopBtw(sessionId: string, sideId: string): Promise<void> {
    const side = this.#sides.get(sideId);
    if (!side || side.parentSessionId !== sessionId) {
      throw new Error(`Side question not found: ${sideId}`);
    }
    side.aborted = true;
    const conv = await this.harness.conversation(side.convId, BACKGROUND_CONTEXT).catch(() => undefined);
    if (conv) await conv.abort(BACKGROUND_CONTEXT).catch(() => {});
    await this.#finishSide(side, "aborted", side.answer);
  }

  async #runSide(side: SideLaneState, conv: Conversation, prompt: string): Promise<void> {
    try {
      const submission = await conv.submit({ type: "input", content: prompt }, BACKGROUND_CONTEXT);
      if (side.status !== "running" || side.aborted) {
        await submission.abort(BACKGROUND_CONTEXT).catch(() => {});
        return;
      }
      const settled = await submission.wait(BACKGROUND_CONTEXT);
      if (side.status !== "running" || side.aborted) return;

      if (settled.status === "done" && settled.type === "input") {
        const page = await conv.entries(
          { minEntryId: settled.answer, maxEntryId: settled.answer, order: "ascending" },
          1,
          undefined,
          BACKGROUND_CONTEXT,
        );
        const ansEntry = page.items[0];
        const ansMsg = ansEntry && AssistantEntry.is(ansEntry) ? (ansEntry.model?.[0] as AssistantMessage | undefined) : undefined;
        const text = extractTextAndThinking(ansMsg).text;
        await this.#finishSide(side, "completed", text || side.answer);
      } else if (settled.status === "unanswered" && settled.reason === "aborted") {
        await this.#finishSide(side, "aborted", side.answer);
      } else {
        const detail =
          settled.status === "unanswered"
            ? typeof settled.detail === "string" && settled.detail
              ? settled.detail
              : settled.reason
            : "Side question failed";
        await this.#finishSide(side, "failed", side.answer, detail);
      }
    } catch (err) {
      if (side.status !== "running" || side.aborted) return;
      await this.#finishSide(side, "failed", side.answer, err instanceof Error ? err.message : String(err)).catch(() => {});
    }
  }

  #projectSideView(side: SideLaneState, view: ConversationView): void {
    if (side.status !== "running" || side.aborted) return;
    const live = view.docs[LiveDoc.definition.kind] as LiveState | undefined;
    const genMsg = live?.generation?.message as AssistantMessage | undefined;
    if (!genMsg) return;
    const { text } = extractTextAndThinking(genMsg);
    if (text.length > side.answer.length && text.startsWith(side.answer)) {
      const delta = text.slice(side.answer.length);
      side.answer = text;
      this.#emit({
        type: "btw.delta",
        session_id: side.parentSessionId,
        payload: { side_id: side.id, delta },
      });
    } else if (text.length > 0 && side.answer.length === 0) {
      side.answer = text;
      this.#emit({
        type: "btw.delta",
        session_id: side.parentSessionId,
        payload: { side_id: side.id, delta: text },
      });
    }
  }

  async #finishSide(side: SideLaneState, status: BtwThread["status"], answer: string, error?: string): Promise<void> {
    if (side.status !== "running") return;
    side.status = status;
    side.answer = answer;
    side.error = error;
    side.finishedAt = Date.now();
    this.#sides.delete(side.id);
    await side.watch.stop().catch(() => {});
    await this.#upsertBtwThread(side.parentConvId, sideToThread(side)).catch(() => {});

    if (status === "failed") {
      this.#emit({
        type: "btw.error",
        session_id: side.parentSessionId,
        payload: { side_id: side.id, message: error || "Side question failed" },
      });
    } else {
      this.#emit({
        type: "btw.done",
        session_id: side.parentSessionId,
        payload: { side_id: side.id, text: side.answer, status },
      });
    }
  }

  async #upsertBtwThread(parentConvId: ConversationId, thread: BtwThread): Promise<void> {
    await this.harness.commit(async (tx) => {
      const doc = await tx.doc(BtwDoc, parentConvId);
      const idx = doc.items.findIndex((item) => item.id === thread.id);
      if (idx >= 0) doc.items[idx] = { ...thread };
      else doc.items.push({ ...thread });
    }, BACKGROUND_CONTEXT);
  }

  #renderBtwContext(entries: EntryRecord[]): string {
    const lines: string[] = [];
    for (const entry of entries) {
      let role: "User" | "Assistant" | undefined;
      let text = "";
      if (UserEntry.is(entry) || entry.kind === "gyr.steer") {
        role = "User";
        text = extractUserText(entry.model?.[0] as UserMessage | undefined);
      } else if (AssistantEntry.is(entry)) {
        role = "Assistant";
        text = extractTextAndThinking(entry.model?.[0] as AssistantMessage | undefined).text;
      }
      text = text.trim();
      if (!role || !text) continue;
      lines.push(`${role}: ${text.length > 1200 ? `${text.slice(0, 1200)}…` : text}`);
    }
    const recent = lines.slice(-12).join("\n\n");
    return recent.length > 8000 ? recent.slice(-8000) : recent;
  }

  async stopTurn(sessionId: string, subagentId?: string): Promise<void> {
    const conv = await this.#resolveTargetConversation(sessionId, subagentId);
    if (!subagentId) {
      const ws = this.#watches.get(sessionId);
      if (ws) {
        ws.fenceToken++;
        if (ws.activeTurn) {
          ws.activeTurn.abortedByUser = true;
          ws.activeTurn = undefined;
        }
      }
    }
    await conv.abort(BACKGROUND_CONTEXT);
  }

  async respondPrompt(promptId: string, decision: string | Record<string, string>): Promise<void> {
    const prompt = this.prompts.get(promptId);
    if (!prompt) {
      throw new Error(`Prompt not found: ${promptId}`);
    }

    if (prompt.kind === "approval") {
      let allow = false;
      let note: string | undefined;
      if (typeof decision === "string") {
        const norm = decision.trim().toLowerCase();
        allow = norm === "allow" || norm === "approve" || norm === "yes" || norm === "once" || norm === "always";
      } else if (decision && typeof decision === "object") {
        const raw = String(decision.decision ?? decision.allow ?? "").trim().toLowerCase();
        allow = raw === "allow" || raw === "approve" || raw === "true" || raw === "yes" || raw === "once" || raw === "always";
        if (typeof decision.note === "string" && decision.note.trim()) {
          note = decision.note.trim();
        }
      }
      await this.harness.signal(
        prompt.taskId,
        ApprovalSignal,
        prompt.signalKey,
        note ? { allow, note } : { allow },
        BACKGROUND_CONTEXT,
      );
      this.prompts.resolve(promptId, allow ? "allow" : "deny");
      return;
    }

    const answers: Record<string, string> =
      typeof decision === "string" ? { answer: decision } : Object.fromEntries(Object.entries(decision).map(([k, v]) => [k, String(v)]));
    await this.harness.signal(prompt.taskId, ClarifySignal, prompt.signalKey, { answers }, BACKGROUND_CONTEXT);
    this.prompts.resolve(promptId, "answered");
  }

  // --- Memory & Skills helpers ---

  searchMemories(query: string, category?: string, limit = 12): MemoryRecord[] {
    return this.memory.recall(query, {
      category: category as MemoryCategory | undefined,
      limit,
    });
  }

  async consolidateMemories(): Promise<{ ok: true; consolidated: number }> {
    const res = await this.memory.consolidate((sys, user, maxTokens) =>
      completeCheapText(this.models, this.#cheapModel, sys, user, maxTokens),
    );
    return { ok: true, consolidated: res.created };
  }

  listSkills(): { repo: string; skills: SkillMeta[] } {
    return { repo: this.skills.repo, skills: this.skills.list() };
  }

  toggleSkill(name: string, enabled: boolean): { repo: string; skills: SkillMeta[] } {
    return { repo: this.skills.repo, skills: this.skills.setEnabled(name, enabled) };
  }

  async catalogSkills(opts?: { query?: string; force?: boolean }): Promise<{ repo: string; skills: CatalogSkill[] }> {
    return { repo: this.skills.repo, skills: await this.skills.fetchCatalog(opts) };
  }

  async installSkill(identifier: string): Promise<{ ok: true; skill: SkillMeta; skills: SkillMeta[] }> {
    const skill = await this.skills.installFromRepo(identifier);
    return { ok: true, skill, skills: this.skills.list() };
  }

  uninstallSkill(name: string): { ok: boolean; skills: SkillMeta[] } {
    const ok = this.skills.uninstall(name);
    return { ok, skills: this.skills.list() };
  }

  async #goalStep(step: Step): Promise<string> {
    const model = (step.cheap && this.#cheapModel) || this.#defaultModel;
    const conv = await this.harness.createConversation(
      {
        ownership: { kind: "ownerless" },
        agent: { cwd: step.project.folder, ...(model ? { model } : {}) },
      },
      BACKGROUND_CONTEXT,
    );
    await this.harness.commit(async (tx) => {
      const doc = await tx.doc(AgentDoc, conv.id);
      const available =
        step.phase === "work"
          ? [...BTW_READONLY_TOOLS, "write", "edit", "bash", "todo_write"]
          : [...BTW_READONLY_TOOLS];
      doc.tools = available;
      doc.modelTools = [...available];
      doc.instructions = "Follow the project goal protocol. Reply with the requested JSON object only.";
    }, BACKGROUND_CONTEXT);
    step.signal.throwIfAborted();
    const id = String(conv.id);
    this.#setSessionMapping(id, conv.id);
    this.memory.upsertSessionMeta({
      sessionId: id,
      title: "Goal · " + step.project.name,
      archived: true,
      updatedAt: Date.now(),
    });
    step.started(id, model?.modelId ?? "default");
    const abort = () => {
      void conv.abort(BACKGROUND_CONTEXT).catch(() => {});
    };
    const meter = async () => {
      let tokens = 0;
      for (const e of await this.#loadAllEntries(conv, Infinity)) {
        if (!AssistantEntry.is(e)) continue;
        const u = (e.model?.[0] as AssistantMessage | undefined)?.usage;
        if (u) tokens += u.totalTokens || u.input + u.output + u.cacheRead + u.cacheWrite;
      }
      step.meter(tokens);
    };
    step.signal.addEventListener("abort", abort, { once: true });
    const timer = setInterval(() => void meter().catch(() => {}), 2000);
    try {
      const submission = await conv.submit({ type: "input", content: step.prompt }, BACKGROUND_CONTEXT);
      if (step.signal.aborted) abort();
      const result = await submission.wait(BACKGROUND_CONTEXT);
      if (result.status !== "done" || result.type !== "input") throw Error("Goal step interrupted");
      const page = await conv.entries(
        { minEntryId: result.answer, maxEntryId: result.answer, order: "ascending" },
        1,
        undefined,
        BACKGROUND_CONTEXT,
      );
      const e = page.items[0];
      return e && AssistantEntry.is(e) ? extractTextAndThinking(e.model?.[0] as AssistantMessage | undefined).text : "";
    } finally {
      clearInterval(timer);
      step.signal.removeEventListener("abort", abort);
      await meter();
    }
  }

  // --- Cron execution ---

  async runCronJobTurn(job: CronJob): Promise<{ sessionId: string; reply: string }> {
    const modelRef = job.model ?? this.#defaultModel;
    const conv = await this.harness.createConversation(
      {
        ownership: { kind: "ownerless" },
        agent: {
          ...(modelRef ? { model: modelRef } : {}),
          cwd: this.config.workspaceDir,
        },
      },
      BACKGROUND_CONTEXT,
    );

    const sessionId = String(conv.id);
    this.#setSessionMapping(sessionId, conv.id);
    this.memory.upsertSessionMeta({
      sessionId,
      title: `Cron: ${job.name}`,
      preview: job.prompt.slice(0, 120),
      archived: true,
      updatedAt: Date.now(),
    });

    const submission = await conv.submit(
      {
        type: "input",
        content: job.prompt,
      },
      BACKGROUND_CONTEXT,
    );
    const settled = await submission.wait(BACKGROUND_CONTEXT);

    let reply = "";
    if (settled.status === "done" && settled.type === "input") {
      const page = await conv.entries(
        { minEntryId: settled.answer, maxEntryId: settled.answer, order: "ascending" },
        1,
        undefined,
        BACKGROUND_CONTEXT,
      );
      const ans = page.items[0];
      if (ans && AssistantEntry.is(ans)) {
        reply = extractTextAndThinking(ans.model?.[0] as AssistantMessage | undefined).text;
      }
      if (reply) {
        this.memory.indexTranscriptEntry(sessionId, String(settled.answer), "assistant", reply);
      }
    } else if (settled.status === "unanswered") {
      throw new Error(`Cron job turn failed: ${settled.reason}`);
    }

    const silent = isSilenceReply(reply);
    this.memory.upsertSessionMeta({
      sessionId,
      preview: reply.trim().slice(0, 120) || job.name,
      archived: silent,
      updatedAt: Date.now(),
    });
    if (!silent) {
      this.#emit({
        type: "sessions.changed",
        session_id: sessionId,
        payload: { session_id: sessionId, reason: "cron" },
      });
    }

    return { sessionId, reply };
  }

  // --- Internal helpers ---

  #emit(event: ServerEvent): void {
    for (const fn of this.#listeners) {
      try {
        fn(event);
      } catch {
        // listener failures must not break runtime
      }
    }
  }

  #resolveConversationId(sessionId: string): ConversationId | undefined {
    return this.#sessionToConv.get(sessionId) ?? parseConversationId(sessionId);
  }

  #resolveExternalSessionId(rawId: string): string {
    const num = parseConversationId(rawId);
    if (num !== undefined) {
      const mapped = this.#convToSession.get(num);
      if (mapped) return mapped;
    }
    return rawId;
  }

  #setSessionMapping(sessionId: string, convId: ConversationId): void {
    const prevConv = this.#sessionToConv.get(sessionId);
    if (prevConv !== undefined && prevConv !== convId) {
      this.#convToSession.delete(prevConv);
    }
    this.#sessionToConv.set(sessionId, convId);
    this.#convToSession.set(convId, sessionId);
    if (!this.#inMemory) this.#saveSessionMap();
  }

  async #requireConversation(sessionId: string): Promise<Conversation> {
    const convId = this.#resolveConversationId(sessionId);
    if (convId === undefined) throw new Error(`Session not found: ${sessionId}`);
    const conv = await this.harness.conversation(convId, BACKGROUND_CONTEXT);
    if (!conv) throw new Error(`Session not found: ${sessionId}`);
    return conv;
  }

  async #resolveTargetConversation(sessionId: string, subagentId?: string): Promise<Conversation> {
    const parent = await this.#requireConversation(sessionId);
    if (!subagentId) return parent;

    const raw = await this.harness.snapshot(SubagentsDoc, parent.id, BACKGROUND_CONTEXT).catch(() => undefined);
    const subagents = parseSubagentsDoc(raw);
    const match = subagents.find((s) => s.id === subagentId || s.conversation_id === subagentId);
    const targetId = match ? parseConversationId(match.conversation_id) : parseConversationId(subagentId);
    if (targetId === undefined) throw new Error(`Subagent not found: ${subagentId}`);
    const subConv = await this.harness.conversation(targetId, BACKGROUND_CONTEXT);
    if (!subConv) throw new Error(`Subagent conversation not found: ${subagentId}`);
    return subConv;
  }

  async #rewindInternal(
    sessionId: string,
    conv: Conversation,
    targetEntryId: EntryId,
  ): Promise<{ conversation: Conversation; restoredText?: string }> {
    const entries = await this.#loadAllEntries(conv);
    const idx = entries.findIndex((e) => e.id === targetEntryId);
    if (idx < 0) throw new Error(`Entry not found in session: ${targetEntryId}`);

    const targetEntry = entries[idx];
    const restoredText = UserEntry.is(targetEntry)
      ? extractUserText(targetEntry.model?.[0] as UserMessage | undefined)
      : undefined;

    // Fence and detach the old watch before repointing.
    const oldWs = this.#watches.get(sessionId);
    if (oldWs) {
      oldWs.fenceToken++;
      if (oldWs.activeTurn) {
        oldWs.activeTurn.abortedByUser = true;
        oldWs.activeTurn = undefined;
      }
      await oldWs.watch.stop().catch(() => {});
      this.#watches.delete(sessionId);
    }
    await conv.abort(BACKGROUND_CONTEXT).catch(() => {});

    let nextConv: Conversation;
    if (idx === 0) {
      const agent = await conv.agent(BACKGROUND_CONTEXT);
      nextConv = await this.harness.createConversation(
        {
          ownership: { kind: "ownerless" },
          agent: {
            ...(agent.model ? { model: agent.model } : {}),
            ...(agent.thinkingLevel ? { thinkingLevel: agent.thinkingLevel } : {}),
            cwd: agent.cwd ?? this.config.workspaceDir,
          },
        },
        BACKGROUND_CONTEXT,
      );
    } else {
      const prevEntry = entries[idx - 1];
      nextConv = await conv.fork(prevEntry.id, { ownership: { kind: "ownerless" } }, BACKGROUND_CONTEXT);
    }

    this.#setSessionMapping(sessionId, nextConv.id);
    await this.#ensureWatch(sessionId, nextConv);
    return { conversation: nextConv, restoredText };
  }

  async #buildUserContent(
    text: string,
    attachmentIds: string[] | undefined,
    model: ReturnType<MutableModels["getModel"]>,
  ): Promise<string | (TextContent | ImageContent)[]> {
    if (!attachmentIds || attachmentIds.length === 0) {
      return text;
    }

    const blocks: (TextContent | ImageContent)[] = [];
    const textParts: string[] = [];
    if (text.trim()) textParts.push(text);

    for (const id of attachmentIds) {
      const rec = this.#uploads.get(id);
      if (!rec) {
        textParts.push(`@file:${id}`);
        continue;
      }
      if (rec.kind === "image" && existsSync(rec.path)) {
        try {
          const bytes = readFileSync(rec.path);
          if (this.#images) {
            const fitted = await fitImage(bytes, rec.mime, imageLimits(model), this.#images);
            if (fitted.kind === "fitted") {
              blocks.push(fitted.image);
              if (fitted.notes.length > 0) {
                textParts.push(`[Image ${rec.name}: ${fitted.notes.join("; ")}]`);
              }
              continue;
            }
            textParts.push(`[Image ${rec.name} omitted: ${fitted.note}]`);
          } else {
            blocks.push({
              type: "image",
              data: bytes.toString("base64"),
              mimeType: rec.mime,
            });
            continue;
          }
        } catch {
          textParts.push(`@file:${rec.path}`);
        }
      } else {
        textParts.push(`@file:${rec.path}`);
      }
    }

    if (blocks.length === 0) {
      return textParts.join("\n\n");
    }
    const combinedText = textParts.join("\n\n");
    if (combinedText) {
      blocks.unshift({ type: "text", text: combinedText });
    }
    return blocks;
  }

  async #ensureWatch(sessionId: string, conv: Conversation): Promise<SessionWatchState> {
    const existing = this.#watches.get(sessionId);
    if (existing && existing.conversationId === conv.id) return existing;
    if (existing) {
      await existing.watch.stop().catch(() => {});
      this.#watches.delete(sessionId);
    }

    const watch = await conv.watch(BACKGROUND_CONTEXT, { min: 40, max: 100 });
    const state: SessionWatchState = {
      conversationId: conv.id,
      watch,
      fenceToken: existing ? existing.fenceToken + 1 : 0,
    };
    this.#watches.set(sessionId, state);

    watch.start(async (call) => {
      if (call.kind !== "value") return;
      this.#projectView(sessionId, state, call.value);
    });

    return state;
  }

  #projectView(sessionId: string, state: SessionWatchState, view: ConversationView): void {
    const active = state.activeTurn;
    if (!active || active.fenceToken !== state.fenceToken) return;

    const live = view.docs[LiveDoc.definition.kind] as LiveState | undefined;
    if (!live) return;

    // Stream text & thinking deltas from in-flight generation.
    const genMsg = live.generation?.message as AssistantMessage | undefined;
    if (genMsg) {
      const { text, thinking } = extractTextAndThinking(genMsg);
      if (text.length > active.lastText.length && text.startsWith(active.lastText)) {
        const delta = text.slice(active.lastText.length);
        active.lastText = text;
        this.#emit({
          type: "turn.delta",
          session_id: sessionId,
          payload: { turn_id: active.turnId, delta },
        });
      } else if (text !== active.lastText && text.length > 0 && active.lastText.length === 0) {
        active.lastText = text;
        this.#emit({
          type: "turn.delta",
          session_id: sessionId,
          payload: { turn_id: active.turnId, delta: text },
        });
      }

      if (thinking.length > active.lastThinking.length && thinking.startsWith(active.lastThinking)) {
        const delta = thinking.slice(active.lastThinking.length);
        active.lastThinking = thinking;
        this.#emit({
          type: "turn.thinking",
          session_id: sessionId,
          payload: { turn_id: active.turnId, delta },
        });
      } else if (thinking !== active.lastThinking && thinking.length > 0 && active.lastThinking.length === 0) {
        active.lastThinking = thinking;
        this.#emit({
          type: "turn.thinking",
          session_id: sessionId,
          payload: { turn_id: active.turnId, delta: thinking },
        });
      }
    }

    // Build tool call argument lookup from latest assistant entry in window.
    const callArgs = new Map<string, unknown>();
    for (let i = view.entries.length - 1; i >= 0; i--) {
      const e = view.entries[i];
      if (!AssistantEntry.is(e)) continue;
      const { toolCalls } = extractTextAndThinking(e.model?.[0] as AssistantMessage | undefined);
      for (const tc of toolCalls) {
        if (!callArgs.has(tc.id)) callArgs.set(tc.id, tc.arguments);
      }
      if (callArgs.size > 0) break;
    }

    // Emit tool.start / tool.update / tool.done from LiveDoc.tools slots.
    if (Array.isArray(live.tools)) {
      for (const slot of live.tools) {
        const prev = active.toolStates.get(slot.callId);
        const context = prev?.context || summarizeToolContext(slot.name, callArgs.get(slot.callId));
        const summary = summarizeSlot(slot);

        if (!prev) {
          active.toolStates.set(slot.callId, {
            name: slot.name,
            context,
            summary,
            status: slot.status,
            done: false,
          });
          this.#emit({
            type: "tool.start",
            session_id: sessionId,
            payload: {
              turn_id: active.turnId,
              tool_call_id: slot.callId,
              name: slot.name,
              context,
            },
          });
        } else if (summary && summary !== prev.summary && slot.status !== "done") {
          prev.summary = summary;
          prev.status = slot.status;
          this.#emit({
            type: "tool.update",
            session_id: sessionId,
            payload: {
              turn_id: active.turnId,
              tool_call_id: slot.callId,
              summary,
            },
          });
        }

        const current = active.toolStates.get(slot.callId)!;
        if (slot.status === "done" && !current.done) {
          current.done = true;
          let error = false;
          let finalSummary = summary || current.summary;
          if (slot.entry !== undefined) {
            const resEntry = view.entries.find((e) => e.id === slot.entry);
            if (resEntry && ToolResultEntry.is(resEntry)) {
              const resMsg = resEntry.model?.[0] as ToolResultMessage | undefined;
              error = Boolean(resMsg?.isError);
              const txt = extractToolResultText(resMsg);
              if (txt) finalSummary = txt.slice(0, 240);
            }
          }
          this.#emit({
            type: "tool.done",
            session_id: sessionId,
            payload: {
              turn_id: active.turnId,
              tool_call_id: slot.callId,
              summary: finalSummary,
              ...(error ? { error: true } : {}),
            },
          });
        }
      }
    }
  }

  async #awaitTurnSettlement(args: {
    sessionId: string;
    conv: Conversation;
    ws: SessionWatchState;
    submission: Awaited<ReturnType<Conversation["submit"]>>;
    turnId: string;
    fenceToken: number;
    userText: string;
    isFirstTurn: boolean;
  }): Promise<void> {
    const { sessionId, conv, ws, submission, turnId, fenceToken, userText, isFirstTurn } = args;
    try {
      const settled = await submission.wait(BACKGROUND_CONTEXT);

      // Ignore stale settled notifications if stopped or superseded.
      if (ws.fenceToken !== fenceToken) return;

      const active = ws.activeTurn;
      ws.activeTurn = undefined;

      if (settled.status === "done" && settled.type === "input") {
        const page = await conv.entries(
          { minEntryId: settled.answer, maxEntryId: settled.answer, order: "ascending" },
          1,
          undefined,
          BACKGROUND_CONTEXT,
        );
        const ansEntry = page.items[0];
        const ansMsg = ansEntry && AssistantEntry.is(ansEntry) ? (ansEntry.model?.[0] as AssistantMessage | undefined) : undefined;
        const { text } = extractTextAndThinking(ansMsg);
        const usage = ansMsg?.usage;

        if (active && text.length > active.lastText.length && text.startsWith(active.lastText)) {
          this.#emit({
            type: "turn.delta",
            session_id: sessionId,
            payload: { turn_id: turnId, delta: text.slice(active.lastText.length) },
          });
        }

        const agent = await conv.agent(BACKGROUND_CONTEXT);
        const modelRef = agent.model ?? this.#defaultModel;
        const modelObj = modelRef ? this.models.getModel(modelRef.provider, modelRef.modelId) : undefined;
        const context = computeContextUsage(usage, modelObj?.contextWindow ?? 128_000);

        this.#emit({
          type: "turn.done",
          session_id: sessionId,
          payload: {
            turn_id: turnId,
            entry_id: String(settled.answer),
            text,
            usage: usage ?? null,
            context,
          },
        });

        if (text) {
          this.memory.indexTranscriptEntry(sessionId, String(settled.answer), "assistant", text);
        }
        this.memory.upsertSessionMeta({
          sessionId,
          preview: text.trim().slice(0, 120) || userText.trim().slice(0, 120),
          updatedAt: Date.now(),
        });
        this.#emit({
          type: "sessions.changed",
          session_id: sessionId,
          payload: { session_id: sessionId, reason: "turn_done" },
        });

        const sessionTitle = this.memory.getSessionMeta(sessionId)?.title || "New chat";
        this.cron.emitEvent("session.completed", {
          session_id: sessionId,
          title: sessionTitle,
        });

        // Background non-blocking memory capture, auto-titling, and Talaria push.
        const cheap = this.#cheapModel;
        if (userText.trim()) {
          void this.memory
            .captureFromUserTurn(sessionId, userText, (sys, usr, maxTokens) =>
              completeCheapText(this.models, cheap, sys, usr, maxTokens),
            )
            .catch(() => {});
        }
        if (isFirstTurn && userText.trim()) {
          void completeCheapText(
            this.models,
            cheap,
            "Generate a concise 3-6 word chat title summarizing the user message. Return only the title with no quotes or trailing punctuation.",
            userText.trim().slice(0, 500),
            32,
          )
            .then((title) => {
              const clean = title?.replace(/^["']|["']$/g, "").trim().slice(0, 80);
              if (clean) {
                this.memory.upsertSessionMeta({ sessionId, title: clean, updatedAt: Date.now() });
                this.#emit({
                  type: "sessions.changed",
                  session_id: sessionId,
                  payload: { session_id: sessionId, reason: "titled" },
                });
              }
            })
            .catch(() => {});
        }
        if (text && !isSilenceReply(text)) {
          const title = this.memory.getSessionMeta(sessionId)?.title || "Gyr";
          void this.push
            .pushAll({
              kind: "reply",
              title,
              body: text,
              session: sessionId,
            })
            .catch((err) => {
              console.warn("[push] reply push failed:", err instanceof Error ? err.message : String(err));
            });
        }
      } else if (settled.status === "unanswered" && settled.reason !== "aborted") {
        const message = typeof settled.detail === "string" && settled.detail ? settled.detail : settled.reason;
        this.#emit({
          type: "turn.error",
          session_id: sessionId,
          payload: { turn_id: turnId, message },
        });
      }
    } catch (err) {
      if (ws.fenceToken !== fenceToken) return;
      ws.activeTurn = undefined;
      this.#emit({
        type: "turn.error",
        session_id: sessionId,
        payload: { turn_id: turnId, message: err instanceof Error ? err.message : String(err) },
      });
    }
  }

  async #loadAllEntries(conv: Conversation, maxEntries = 1000): Promise<EntryRecord[]> {
    const out: EntryRecord[] = [];
    let cursor: Cursor | undefined;
    while (out.length < maxEntries) {
      const page = await conv.entries({ order: "ascending" }, 200, cursor, BACKGROUND_CONTEXT);
      out.push(...page.items);
      if (!page.next || page.items.length === 0) break;
      cursor = page.next;
    }
    return out;
  }

  #loadUploads(): void {
    if (!existsSync(this.#uploadsIndexPath)) return;
    try {
      const raw = JSON.parse(readFileSync(this.#uploadsIndexPath, "utf8")) as Record<string, AttachmentRecord>;
      for (const [k, v] of Object.entries(raw)) {
        if (v && typeof v === "object" && typeof v.path === "string") {
          this.#uploads.set(k, v);
        }
      }
    } catch {
      // ignore corrupt uploads index
    }
  }

  #saveUploads(): void {
    mkdirSync(this.config.uploadsDir, { recursive: true });
    const obj: Record<string, AttachmentRecord> = {};
    for (const [k, v] of this.#uploads) obj[k] = v;
    const tmp = `${this.#uploadsIndexPath}.tmp.${process.pid}`;
    writeFileSync(tmp, JSON.stringify(obj, null, 2), "utf8");
    renameSync(tmp, this.#uploadsIndexPath);
  }

  #loadSessionMap(): void {
    if (!existsSync(this.#sessionMapPath)) return;
    try {
      const raw = JSON.parse(readFileSync(this.#sessionMapPath, "utf8")) as Record<string, number>;
      for (const [sid, cid] of Object.entries(raw)) {
        if (typeof cid === "number" && Number.isInteger(cid) && cid > 0) {
          this.#sessionToConv.set(sid, cid as ConversationId);
          this.#convToSession.set(cid as ConversationId, sid);
        }
      }
    } catch {
      // ignore corrupt session map
    }
  }

  #saveSessionMap(): void {
    mkdirSync(this.config.dataDir, { recursive: true });
    const obj: Record<string, number> = {};
    for (const [sid, cid] of this.#sessionToConv) obj[sid] = cid;
    const tmp = `${this.#sessionMapPath}.tmp.${process.pid}`;
    writeFileSync(tmp, JSON.stringify(obj, null, 2), "utf8");
    renameSync(tmp, this.#sessionMapPath);
  }
}

function projectTranscript(entries: EntryRecord[]): { items: TranscriptItem[]; lastUsage?: Usage } {
  const items: TranscriptItem[] = [];
  const toolItems = new Map<string, TranscriptItem>();
  let lastUsage: Usage | undefined;

  for (const entry of entries) {
    if (UserEntry.is(entry) || entry.kind === "gyr.steer") {
      const msg = entry.model?.[0] as UserMessage | undefined;
      const text = extractUserText(msg);
      const files = extractMediaPaths(text);
      items.push({
        entry_id: String(entry.id),
        kind: "user",
        text,
        ...(files.length > 0 ? { files } : {}),
        ...(entry.kind === "gyr.steer" ? { steered: true } : {}),
        timestamp: msg?.timestamp ?? Date.now(),
      });
    } else if (AssistantEntry.is(entry)) {
      const msg = entry.model?.[0] as AssistantMessage | undefined;
      if (msg?.usage) lastUsage = msg.usage;
      const { text, thinking, toolCalls } = extractTextAndThinking(msg);
      const files = extractMediaPaths(text);
      if (text || thinking || toolCalls.length === 0) {
        items.push({
          entry_id: String(entry.id),
          kind: "assistant",
          text,
          ...(thinking ? { thinking } : {}),
          ...(files.length > 0 ? { files } : {}),
          done: true,
          timestamp: msg?.timestamp ?? Date.now(),
        });
      }
      for (const tc of toolCalls) {
        const ti: TranscriptItem = {
          entry_id: String(entry.id),
          kind: "tool",
          tool_call_id: tc.id,
          tool_name: tc.name,
          tool_context: summarizeToolContext(tc.name, tc.arguments),
          done: false,
          timestamp: msg?.timestamp ?? Date.now(),
        };
        items.push(ti);
        toolItems.set(tc.id, ti);
      }
    } else if (ToolResultEntry.is(entry)) {
      const msg = entry.model?.[0] as ToolResultMessage | undefined;
      if (!msg) continue;
      const summary = extractToolResultText(msg).slice(0, 240);
      const existing = toolItems.get(msg.toolCallId);
      if (existing) {
        existing.tool_summary = summary;
        existing.tool_error = msg.isError;
        existing.done = true;
      } else {
        items.push({
          entry_id: String(entry.id),
          kind: "tool",
          tool_call_id: msg.toolCallId,
          tool_name: msg.toolName,
          tool_summary: summary,
          tool_error: msg.isError,
          done: true,
          timestamp: msg.timestamp ?? Date.now(),
        });
      }
    } else if (CompactionEntry.is(entry)) {
      items.push({
        entry_id: String(entry.id),
        kind: "compaction",
        text: "Context compacted",
        done: true,
        timestamp: Date.now(),
      });
    } else if (ResetEntry.is(entry)) {
      const msg = entry.model?.[0] as UserMessage | undefined;
      items.push({
        entry_id: String(entry.id),
        kind: "notice",
        text: msg ? extractUserText(msg) : "Context reset",
        done: true,
        timestamp: msg?.timestamp ?? Date.now(),
      });
    }
  }

  return { items, lastUsage };
}

function formatPromptPushBody(prompt: PendingPrompt): string {
  const data = prompt.data;
  if (prompt.kind === "approval") {
    const tool = typeof data.tool === "string" ? data.tool : typeof data.name === "string" ? data.name : "tool";
    const reason = typeof data.reason === "string" ? data.reason : "";
    const cmd = typeof data.command === "string" ? data.command : "";
    return [tool, reason, cmd].filter(Boolean).join(" — ").slice(0, 240) || "Approval requested";
  }
  if (Array.isArray(data.questions) && data.questions.length > 0) {
    const first = data.questions[0];
    if (typeof first === "string") return first.slice(0, 240);
    if (first && typeof first === "object" && "question" in first && typeof (first as { question: unknown }).question === "string") {
      return (first as { question: string }).question.slice(0, 240);
    }
  }
  return typeof data.question === "string" ? data.question.slice(0, 240) : "Gyr needs your input";
}
