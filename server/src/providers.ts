import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join } from "node:path";
import {
  createProvider,
  type Api,
  type Credential,
  type CredentialInfo,
  type CredentialStore,
  type Model,
  type MutableModels,
  type OAuthCredential,
  type Provider,
} from "@earendil-works/pi-ai";
import { googleGenerativeAIApi } from "@earendil-works/pi-ai/api/google-generative-ai.lazy";
import { openAICompletionsApi } from "@earendil-works/pi-ai/api/openai-completions.lazy";
import { builtinModels } from "@earendil-works/pi-ai/providers/all";
import type { ModelRef } from "@earendil-works/pi-durable";
import type { GyrConfig } from "./config.js";

/**
 * Preferred provider display order for the app model picker.
 * Covers all user-requested providers: OpenRouter, DeepSeek, Google/Vertex, OpenAI,
 * Anthropic, OpenCode, Kimi, GLM (Z.AI), and Local (Ollama/llama.cpp/vLLM).
 */
export const PREFERRED_PROVIDER_ORDER = [
  "anthropic",
  "openai",
  "openai-codex",
  "google",
  "google-vertex",
  "openrouter",
  "deepseek",
  "opencode",
  "opencode-go",
  "kimi-coding",
  "moonshotai",
  "zai",
  "zai-coding-cn",
  "local",
] as const;

export interface ProviderListing {
  slug: string;
  name: string;
  models: string[];
}

function makeLocalModel(id: string, baseUrl: string): Model<"openai-completions"> {
  return {
    id,
    name: id,
    api: "openai-completions",
    provider: "local",
    baseUrl,
    reasoning: /r1|qwq|qwen3|think|reason|o1|o3|gpt-oss/i.test(id),
    input: ["text", "image"],
    cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
    contextWindow: 128_000,
    maxTokens: 16_384,
  };
}

function createLocalProvider(cfg: NonNullable<GyrConfig["localLlm"]>): Provider<"openai-completions"> {
  const staticModels = cfg.models.map((id) => makeLocalModel(id, cfg.baseUrl));
  return createProvider({
    id: "local",
    name: "Local (OpenAI-Compatible)",
    baseUrl: cfg.baseUrl,
    auth: {
      apiKey: {
        name: "Local LLM",
        resolve: async () => ({
          auth: { apiKey: cfg.apiKey, baseUrl: cfg.baseUrl },
          source: "LOCAL_LLM_BASE_URL",
        }),
      },
    },
    models: staticModels,
    fetchModels: async ({ signal }) => {
      try {
        const res = await fetch(`${cfg.baseUrl}/models`, {
          headers: cfg.apiKey ? { Authorization: `Bearer ${cfg.apiKey}` } : undefined,
          signal,
        });
        if (!res.ok) return staticModels;
        const json = (await res.json()) as { data?: Array<{ id?: string }> };
        const discovered = (json.data ?? [])
          .map((m) => m.id)
          .filter((id): id is string => typeof id === "string" && id.length > 0);
        const ids = [...new Set([...cfg.models, ...discovered])];
        return ids.map((id) => makeLocalModel(id, cfg.baseUrl));
      } catch {
        return staticModels;
      }
    },
    api: openAICompletionsApi(),
  });
}

function readClaudeCodeOAuth(): OAuthCredential | undefined {
  const credPath = join(homedir(), ".claude", ".credentials.json");
  if (!existsSync(credPath)) return undefined;
  try {
    const raw = JSON.parse(readFileSync(credPath, "utf8")) as {
      claudeAiOauth?: { accessToken?: string; refreshToken?: string; expiresAt?: number };
    };
    const oauth = raw.claudeAiOauth;
    if (!oauth?.accessToken || !oauth?.refreshToken) return undefined;
    return {
      type: "oauth",
      access: oauth.accessToken,
      refresh: oauth.refreshToken,
      expires: typeof oauth.expiresAt === "number" ? oauth.expiresAt : 0,
    };
  } catch {
    return undefined;
  }
}

/**
 * File-backed CredentialStore for `<dataDir>/credentials.json` that also adopts
 * external Claude Code OAuth credentials (`~/.claude/.credentials.json`) when present,
 * persisting refreshed tokens back to `<dataDir>/credentials.json`.
 */
class GyrCredentialStore implements CredentialStore {
  readonly #filePath: string;
  readonly #locks = new Map<string, Promise<unknown>>();

  constructor(dataDir: string) {
    this.#filePath = join(dataDir, "credentials.json");
  }

  #readAll(): Record<string, Credential> {
    if (!existsSync(this.#filePath)) return {};
    try {
      const parsed = JSON.parse(readFileSync(this.#filePath, "utf8")) as Record<string, Credential>;
      return parsed && typeof parsed === "object" ? parsed : {};
    } catch {
      return {};
    }
  }

  #writeAll(map: Record<string, Credential>): void {
    mkdirSync(dirname(this.#filePath), { recursive: true });
    const tmp = `${this.#filePath}.tmp`;
    writeFileSync(tmp, JSON.stringify(map, null, 2), { encoding: "utf8", mode: 0o600 });
    renameSync(tmp, this.#filePath);
  }

  #readEffective(providerId: string): Credential | undefined {
    const stored = this.#readAll()[providerId];
    if (providerId === "anthropic") {
      const external = readClaudeCodeOAuth();
      if (external) {
        if (!stored) return external;
        if (stored.type === "oauth" && external.expires > stored.expires) {
          return external;
        }
      }
    }
    return stored;
  }

  async read(providerId: string): Promise<Credential | undefined> {
    return this.#readEffective(providerId);
  }

  async list(): Promise<readonly CredentialInfo[]> {
    const all = this.#readAll();
    const out = new Map<string, CredentialInfo>();
    for (const [providerId, cred] of Object.entries(all)) {
      out.set(providerId, { providerId, type: cred.type });
    }
    if (!out.has("anthropic") && readClaudeCodeOAuth()) {
      out.set("anthropic", { providerId: "anthropic", type: "oauth" });
    }
    return [...out.values()];
  }

  async modify(
    providerId: string,
    fn: (current: Credential | undefined) => Promise<Credential | undefined>,
  ): Promise<Credential | undefined> {
    const prev = this.#locks.get(providerId) ?? Promise.resolve();
    const run = prev.catch(() => undefined).then(async () => {
      const current = this.#readEffective(providerId);
      const next = await fn(current);
      if (next !== undefined) {
        const all = this.#readAll();
        all[providerId] = next;
        this.#writeAll(all);
        return next;
      }
      return current;
    });
    this.#locks.set(providerId, run);
    try {
      return await run;
    } finally {
      if (this.#locks.get(providerId) === run) {
        this.#locks.delete(providerId);
      }
    }
  }

  async delete(providerId: string): Promise<void> {
    const prev = this.#locks.get(providerId) ?? Promise.resolve();
    const run = prev.catch(() => undefined).then(() => {
      const all = this.#readAll();
      if (providerId in all) {
        delete all[providerId];
        this.#writeAll(all);
      }
    });
    this.#locks.set(providerId, run);
    await run;
  }
}

export function buildModels(config: GyrConfig): MutableModels {
  const models = builtinModels({
    identity: {
      attribution: { name: "Gyr", url: "https://github.com/fpanizza1/gyr" },
    },
    credentials: new GyrCredentialStore(config.dataDir),
  });

  // Extend the built-in Google provider with GOOGLE_API_KEY fallback and extra preview models
  // (e.g. gemini-helium or comma-separated GYR_EXTRA_GOOGLE_MODELS).
  const existingGoogle = models.getProvider("google");
  if (existingGoogle) {
    const baseModels = [...existingGoogle.getModels()] as Model<"google-generative-ai">[];
    const template =
      baseModels.find((m) => m.id === "gemini-4-neon") ??
      baseModels.find((m) => m.id === "gemini-2.5-pro") ??
      baseModels[0];
    const extraIds = [
      "gemini-helium",
      ...(process.env.GYR_EXTRA_GOOGLE_MODELS?.split(",")
        .map((s) => s.trim())
        .filter(Boolean) ?? []),
    ];
    for (const id of extraIds) {
      if (template && !baseModels.some((m) => m.id === id)) {
        baseModels.push({ ...template, id, name: id });
      }
    }
    models.setProvider(
      createProvider({
        id: "google",
        name: "Google",
        baseUrl: existingGoogle.baseUrl ?? "https://generativelanguage.googleapis.com/v1beta",
        auth: {
          apiKey: {
            name: "Gemini API key",
            resolve: async ({ ctx }) => {
              const gemini = await ctx.env("GEMINI_API_KEY");
              if (gemini) return { auth: { apiKey: gemini }, source: "GEMINI_API_KEY" };
              const google = await ctx.env("GOOGLE_API_KEY");
              if (google) return { auth: { apiKey: google }, source: "GOOGLE_API_KEY" };
              return undefined;
            },
          },
        },
        models: baseModels,
        api: googleGenerativeAIApi(),
      }),
    );
  }

  if (config.localLlm) {
    models.setProvider(createLocalProvider(config.localLlm));
  }

  return models;
}

/** Resolve the best available default model when none is explicitly configured. */
export async function resolveDefaultModel(
  models: MutableModels,
  preferred?: ModelRef,
): Promise<ModelRef | undefined> {
  if (preferred) {
    const found = models.getModel(preferred.provider, preferred.modelId);
    if (found) return preferred;
  }
  const available = await models.getAvailable();
  if (available.length === 0) return preferred;

  // Prefer flagship conversational models from our preferred provider order.
  for (const prov of PREFERRED_PROVIDER_ORDER) {
    const provModels = available.filter((m) => m.provider === prov);
    if (provModels.length === 0) continue;
    const pick =
      provModels.find((m) => /gemini-helium|sonnet|gpt-5|gpt-4o|gemini-2\.5-pro|deepseek-chat|kimi|glm/i.test(m.id)) ??
      provModels[0];
    return { provider: pick.provider, modelId: pick.id };
  }
  return { provider: available[0].provider, modelId: available[0].id };
}

/** Resolve the cheapest/fastest available model for background tasks (memory sleep, titles, compaction). */
export async function resolveCheapModel(
  models: MutableModels,
  preferred?: ModelRef,
  fallback?: ModelRef,
): Promise<ModelRef | undefined> {
  if (preferred && models.getModel(preferred.provider, preferred.modelId)) {
    return preferred;
  }
  const available = await models.getAvailable();
  if (available.length === 0) return fallback;

  const cheap = available.find((m) =>
    /haiku|flash-lite|flash|mini|nano|deepseek-chat|glm-4\.5-air|qwen3/i.test(m.id),
  );
  if (cheap) return { provider: cheap.provider, modelId: cheap.id };
  return fallback ?? { provider: available[0].provider, modelId: available[0].id };
}

/** List configured providers and their available chat models for the app picker. */
export async function listAvailableProviders(models: MutableModels): Promise<ProviderListing[]> {
  const available = await models.getAvailable();
  const byProvider = new Map<string, Model<Api>[]>();
  for (const m of available) {
    const list = byProvider.get(m.provider) ?? [];
    list.push(m);
    byProvider.set(m.provider, list);
  }

  const orderIndex = (slug: string): number => {
    const idx = (PREFERRED_PROVIDER_ORDER as readonly string[]).indexOf(slug);
    return idx === -1 ? 999 : idx;
  };

  return [...byProvider.entries()]
    .sort(([a], [b]) => orderIndex(a) - orderIndex(b) || a.localeCompare(b))
    .map(([slug, list]) => ({
      slug,
      name: models.getProvider(slug)?.name ?? slug,
      models: list.map((m) => m.id),
    }));
}

/** Run a one-shot text completion on the cheap background model (returns null if no model configured). */
export async function completeCheapText(
  models: MutableModels,
  cheapRef: ModelRef | undefined,
  systemPrompt: string,
  userPrompt: string,
  maxTokens = 1024,
): Promise<string | null> {
  if (!cheapRef) return null;
  const model = models.getModel(cheapRef.provider, cheapRef.modelId);
  if (!model) return null;
  const res = await models.completeSimple(
    model,
    {
      systemPrompt,
      messages: [{ role: "user", content: userPrompt, timestamp: Date.now() }],
    },
    { maxTokens },
  );
  const text = res.content
    .filter((b): b is { type: "text"; text: string } => b.type === "text")
    .map((b) => b.text)
    .join("")
    .trim();
  return text || null;
}
