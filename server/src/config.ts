import { existsSync, mkdirSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join, resolve } from "node:path";
import type { ModelRef } from "@earendil-works/pi-durable";

export interface GyrConfig {
  host: string;
  port: number;
  dataDir: string;
  workspaceDir: string;
  projectsDir: string;
  uploadsDir: string;
  skillsDir: string;
  skillsRepo: string;
  soulPath: string;
  dbPath: string;
  memoryDbPath: string;
  projectsDbPath: string;
  auth: {
    token?: string;
    user?: string;
    pass?: string;
  };
  defaultModel?: ModelRef;
  defaultEffort?: string;
  cheapModel?: ModelRef;
  subagentModel?: ModelRef;
  cronCatchUpMissed: boolean;
  localLlm?: {
    baseUrl: string;
    apiKey: string;
    models: string[];
  };
  search: {
    backend?: "brave" | "searxng" | "exa" | "tavily";
    braveApiKey?: string;
    searxngUrl?: string;
    exaApiKey?: string;
    tavilyApiKey?: string;
  };
  browser: {
    engine: "lightpanda" | "chrome" | "auto";
    bin: string;
  };
  push: {
    relayUrl: string;
  };
  mcpConfigPath: string;
}

/** Expand leading `~/` to the current user's home directory. */
export function expandHome(p: string): string {
  if (p === "~") return homedir();
  if (p.startsWith("~/") || p.startsWith("~\\")) {
    return join(homedir(), p.slice(2));
  }
  return resolve(p);
}

/** Parse a `provider/modelId` string into a `ModelRef`. */
export function parseModelRef(raw: string | undefined): ModelRef | undefined {
  const s = raw?.trim();
  if (!s) return undefined;
  const slash = s.indexOf("/");
  if (slash <= 0 || slash === s.length - 1) return undefined;
  return {
    provider: s.slice(0, slash).trim(),
    modelId: s.slice(slash + 1).trim(),
  };
}

/** Lightweight `.env` file loader (never overwrites already-set process.env keys). */
export function loadDotEnv(filePath: string): void {
  if (!existsSync(filePath)) return;
  const text = readFileSync(filePath, "utf8");
  for (const rawLine of text.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line || line.startsWith("#")) continue;
    const eq = line.indexOf("=");
    if (eq <= 0) continue;
    const key = line.slice(0, eq).trim();
    let val = line.slice(eq + 1).trim();
    if (
      (val.startsWith('"') && val.endsWith('"')) ||
      (val.startsWith("'") && val.endsWith("'"))
    ) {
      val = val.slice(1, -1);
    }
    if (key && process.env[key] === undefined && val !== "") {
      process.env[key] = val;
    }
  }
}

export function loadConfig(overrides?: Partial<{ dataDir: string; port: number; host: string; workspaceDir: string }>): GyrConfig {
  const cwd = process.cwd();
  loadDotEnv(join(cwd, ".env"));
  loadDotEnv(join(dirname(cwd), ".env"));

  const dataDir = expandHome(overrides?.dataDir ?? process.env.GYR_DATA_DIR ?? "~/.gyr");
  loadDotEnv(join(dataDir, ".env"));

  // Convenient aliases for Z.AI (GLM) and Google Gemini so users don't have to memorize pi-ai's exact env names.
  if (process.env.GLM_API_KEY && !process.env.ZAI_API_KEY) {
    process.env.ZAI_API_KEY = process.env.GLM_API_KEY;
  }
  if (process.env.GOOGLE_API_KEY && !process.env.GEMINI_API_KEY) {
    process.env.GEMINI_API_KEY = process.env.GOOGLE_API_KEY;
  }
  if (process.env.KIMI_API_KEY && !process.env.MOONSHOT_API_KEY) {
    process.env.MOONSHOT_API_KEY = process.env.KIMI_API_KEY;
  }

  const workspaceDir = expandHome(overrides?.workspaceDir ?? process.env.GYR_WORKSPACE_DIR ?? join(dataDir, "workspace"));
  const projectsDir = expandHome(process.env.GYR_PROJECTS_DIR ?? join(workspaceDir, "projects"));
  const uploadsDir = join(dataDir, "uploads");
  const skillsDir = join(dataDir, "skills");

  for (const dir of [dataDir, workspaceDir, projectsDir, uploadsDir, skillsDir]) {
    mkdirSync(dir, { recursive: true });
  }

  const localBase = process.env.LOCAL_LLM_BASE_URL?.trim();
  const localModels = (process.env.LOCAL_LLM_MODELS ?? "")
    .split(",")
    .map((m) => m.trim())
    .filter(Boolean);

  const engineRaw = (process.env.GYR_BROWSER_ENGINE ?? "lightpanda").trim().toLowerCase();
  const engine = engineRaw === "chrome" || engineRaw === "auto" ? engineRaw : "lightpanda";

  const searchRaw = process.env.GYR_SEARCH_BACKEND?.trim().toLowerCase();
  const searchBackend =
    searchRaw === "brave" || searchRaw === "searxng" || searchRaw === "exa" || searchRaw === "tavily"
      ? searchRaw
      : undefined;

  return {
    host: overrides?.host ?? process.env.GYR_HOST ?? "127.0.0.1",
    port: overrides?.port ?? (Number(process.env.GYR_PORT) || 9130),
    dataDir,
    workspaceDir,
    projectsDir,
    uploadsDir,
    skillsDir,
    skillsRepo: (process.env.GYR_SKILLS_REPO ?? "fpanizza1/gyr-skills").trim(),
    soulPath: join(dataDir, "SOUL.md"),
    dbPath: join(dataDir, "gyr.sqlite"),
    memoryDbPath: join(dataDir, "memory.sqlite"),
    projectsDbPath: join(dataDir, "projects.sqlite"),
    auth: {
      token: process.env.GYR_KEY?.trim() || process.env.GYR_AUTH_TOKEN?.trim() || undefined,
      user: process.env.GYR_AUTH_USER?.trim() || undefined,
      pass: process.env.GYR_AUTH_PASS?.trim() || undefined,
    },
    defaultModel: parseModelRef(process.env.GYR_DEFAULT_MODEL),
    defaultEffort: process.env.GYR_DEFAULT_EFFORT?.trim() || undefined,
    cheapModel: parseModelRef(process.env.GYR_CHEAP_MODEL),
    subagentModel: parseModelRef(process.env.GYR_SUBAGENT_MODEL),
    cronCatchUpMissed: (process.env.GYR_CRON_CATCH_UP_MISSED ?? "true").trim().toLowerCase() !== "false",
    localLlm: localBase
      ? {
          baseUrl: localBase.replace(/\/+$/, ""),
          apiKey: process.env.LOCAL_LLM_API_KEY?.trim() || "local",
          models: localModels,
        }
      : undefined,
    search: {
      backend: searchBackend,
      braveApiKey: process.env.BRAVE_API_KEY?.trim() || undefined,
      searxngUrl: process.env.SEARXNG_URL?.trim()?.replace(/\/+$/, "") || undefined,
      exaApiKey: process.env.EXA_API_KEY?.trim() || undefined,
      tavilyApiKey: process.env.TAVILY_API_KEY?.trim() || undefined,
    },
    browser: {
      engine,
      bin: process.env.GYR_BROWSER_BIN?.trim() || "agent-browser",
    },
    push: {
      relayUrl: (process.env.GYR_PUSH_RELAY_URL ?? "https://gyr-push.fpanizza.workers.dev").trim().replace(/\/+$/, ""),
    },
    mcpConfigPath: join(dataDir, "mcp.json"),
  };
}
