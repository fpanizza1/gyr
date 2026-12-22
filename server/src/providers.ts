import { randomUUID } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join } from "node:path";
import {
  createProvider,
  getSupportedThinkingLevels,
  type Api,
  type Credential,
  type CredentialInfo,
  type CredentialStore,
  type Model,
  type ModelThinkingLevel,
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
 * Preferred provider display order for the app model picker and provider manager.
 */
export const PREFERRED_PROVIDER_ORDER = [
  "anthropic",
  "openai",
  "openai-codex",
  "google",
  "openrouter",
  "deepseek",
  "xai",
  "groq",
  "mistral",
  "opencode",
  "opencode-go",
  "kimi-coding",
  "moonshotai",
  "zai",
  "zai-coding-cn",
  "cerebras",
  "together",
  "fireworks",
  "minimax",
  "nvidia",
  "huggingface",
  "local",
] as const;

/** Known environment variable names per provider (cleared when removing a provider from the UI). */
const PROVIDER_ENV_VARS: Record<string, string[]> = {
  anthropic: ["ANTHROPIC_API_KEY", "ANTHROPIC_OAUTH_TOKEN", "ANTHROPIC_AUTH_TOKEN"],
  openai: ["OPENAI_API_KEY"],
  google: ["GEMINI_API_KEY", "GOOGLE_API_KEY"],
  openrouter: ["OPENROUTER_API_KEY"],
  deepseek: ["DEEPSEEK_API_KEY"],
  opencode: ["OPENCODE_API_KEY"],
  "opencode-go": ["OPENCODE_API_KEY"],
  "kimi-coding": ["KIMI_API_KEY"],
  moonshotai: ["MOONSHOT_API_KEY", "KIMI_API_KEY"],
  "moonshotai-cn": ["MOONSHOT_API_KEY"],
  zai: ["ZAI_API_KEY", "GLM_API_KEY"],
  "zai-coding-cn": ["ZAI_API_KEY", "GLM_API_KEY"],
  xai: ["XAI_API_KEY"],
  groq: ["GROQ_API_KEY"],
  mistral: ["MISTRAL_API_KEY"],
  cerebras: ["CEREBRAS_API_KEY"],
  together: ["TOGETHER_API_KEY"],
  fireworks: ["FIREWORKS_API_KEY"],
  huggingface: ["HF_TOKEN", "HUGGINGFACE_API_KEY"],
  nvidia: ["NVIDIA_API_KEY"],
  minimax: ["MINIMAX_API_KEY"],
  "minimax-cn": ["MINIMAX_CN_API_KEY"],
  local: ["LOCAL_LLM_BASE_URL", "LOCAL_LLM_API_KEY", "LOCAL_LLM_MODELS"],
};

export interface ProviderListing {
  slug: string;
  name: string;
  models: string[];
  effort_levels: Record<string, ModelThinkingLevel[]>;
}

export interface LocalProviderConfig {
  baseUrl: string;
  apiKey: string;
  models: string[];
}

export interface ProviderCatalogEntry {
  id: string;
  name: string;
  configured: boolean;
  source?: string;
  model_count: number;
  kind: "api_key" | "oauth" | "local";
  chatgpt_login?: boolean;
  base_url?: string;
  external_available?: boolean;
}

export interface SetProviderInput {
  provider: string;
  api_key?: string;
  base_url?: string;
  models?: string[];
  adopt_external?: boolean;
}

interface StoredCredentialsFile {
  version: 2;
  deviceId?: string;
  credentials: Record<string, Credential>;
  disabledExternal: string[];
  local?: LocalProviderConfig;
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

function createLocalProvider(cfg: LocalProviderConfig): Provider<"openai-completions"> {
  const staticModels = cfg.models.map((id) => makeLocalModel(id, cfg.baseUrl));
  return createProvider({
    id: "local",
    name: "Local (OpenAI-Compatible)",
    baseUrl: cfg.baseUrl,
    auth: {
      apiKey: {
        name: "Local LLM",
        resolve: async () => ({
          auth: { apiKey: cfg.apiKey || "local", baseUrl: cfg.baseUrl },
          source: "Local server",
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

function stripEnvVarsFromDotEnv(envPath: string, vars: string[]): void {
  if (vars.length === 0 || !existsSync(envPath)) return;
  try {
    const varSet = new Set(vars);
    const lines = readFileSync(envPath, "utf8").split(/\r?\n/);
    const filtered = lines.filter((line) => {
      const trimmed = line.trim();
      if (!trimmed || trimmed.startsWith("#")) return true;
      const eq = trimmed.indexOf("=");
      if (eq <= 0) return true;
      const key = trimmed.slice(0, eq).trim();
      return !varSet.has(key);
    });
    if (filtered.length !== lines.length) {
      const tmp = `${envPath}.tmp`;
      writeFileSync(tmp, `${filtered.join("\n")}\n`, { encoding: "utf8", mode: 0o600 });
      renameSync(tmp, envPath);
    }
  } catch {
    // Best-effort cleanup of .env
  }
}

/**
 * File-backed CredentialStore for `<dataDir>/credentials.json` that also:
 * - Adopts external Claude Code OAuth credentials (`~/.claude/.credentials.json`) unless disabled
 * - Stores local OpenAI-compatible server configs added from the UI
 * - Persists refreshed OAuth tokens back to `<dataDir>/credentials.json`
 */
export class GyrCredentialStore implements CredentialStore {
  readonly #dataDir: string;
  readonly #filePath: string;
  readonly #locks = new Map<string, Promise<unknown>>();

  constructor(dataDir: string) {
    this.#dataDir = dataDir;
    this.#filePath = join(dataDir, "credentials.json");
  }

  #readFile(): StoredCredentialsFile {
    const empty: StoredCredentialsFile = { version: 2, credentials: {}, disabledExternal: [] };
    if (!existsSync(this.#filePath)) return empty;
    try {
      const raw = JSON.parse(readFileSync(this.#filePath, "utf8")) as Record<string, unknown>;
      if (!raw || typeof raw !== "object") return empty;
      if (raw.version === 2 && raw.credentials && typeof raw.credentials === "object") {
        return {
          version: 2,
          credentials: raw.credentials as Record<string, Credential>,
          deviceId: typeof raw.deviceId === "string" ? raw.deviceId : undefined,
          disabledExternal: Array.isArray(raw.disabledExternal)
            ? raw.disabledExternal.filter((x): x is string => typeof x === "string")
            : [],
          local:
            raw.local && typeof raw.local === "object"
              ? (raw.local as LocalProviderConfig)
              : undefined,
        };
      }
      // Backward compatibility with flat v1 credentials.json (`{ providerId: Credential }`)
      return {
        version: 2,
        credentials: raw as Record<string, Credential>,
        disabledExternal: [],
      };
    } catch {
      return empty;
    }
  }

  #writeFile(state: StoredCredentialsFile): void {
    mkdirSync(dirname(this.#filePath), { recursive: true });
    const tmp = `${this.#filePath}.tmp`;
    writeFileSync(tmp, JSON.stringify(state, null, 2), { encoding: "utf8", mode: 0o600 });
    renameSync(tmp, this.#filePath);
  }

  #readEffective(providerId: string): Credential | undefined {
    const file = this.#readFile();
    const stored = file.credentials[providerId];
    if (providerId === "anthropic" && !file.disabledExternal.includes("anthropic")) {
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

  /** One stable installation ID for ChatGPT, including after sign-out. */
  getDeviceId(): string {
    const file = this.#readFile();
    if (!file.deviceId) {
      file.deviceId = randomUUID();
      this.#writeFile(file);
    }
    return file.deviceId;
  }

  getLocal(): LocalProviderConfig | undefined {
    return this.#readFile().local;
  }

  setLocal(cfg: LocalProviderConfig): void {
    const file = this.#readFile();
    file.local = cfg;
    file.disabledExternal = file.disabledExternal.filter((p) => p !== "local");
    this.#writeFile(file);
  }

  hasExternalAvailable(providerId: string): boolean {
    if (providerId !== "anthropic") return false;
    return Boolean(readClaudeCodeOAuth());
  }

  isExternalAdopted(providerId: string): boolean {
    if (providerId !== "anthropic") return false;
    const file = this.#readFile();
    if (file.disabledExternal.includes("anthropic")) return false;
    const stored = file.credentials.anthropic;
    if (stored?.type === "api_key") return false;
    return Boolean(readClaudeCodeOAuth());
  }

  adoptExternal(providerId: string): void {
    const file = this.#readFile();
    file.disabledExternal = file.disabledExternal.filter((p) => p !== providerId);
    delete file.credentials[providerId];
    this.#writeFile(file);
  }

  async setApiKey(providerId: string, apiKey: string): Promise<void> {
    await this.modify(providerId, async () => ({ type: "api_key", key: apiKey }));
    const file = this.#readFile();
    if (file.disabledExternal.includes(providerId)) {
      file.disabledExternal = file.disabledExternal.filter((p) => p !== providerId);
      this.#writeFile(file);
    }
  }

  async removeProvider(providerId: string): Promise<void> {
    // A refresh already in progress must not restore credentials after removal.
    await this.#withLock(providerId, () => {
      const file = this.#readFile();
      delete file.credentials[providerId];
      if (providerId === "local") {
        delete file.local;
      }
      if (this.hasExternalAvailable(providerId) && !file.disabledExternal.includes(providerId)) {
        file.disabledExternal.push(providerId);
      }
      this.#writeFile(file);
    });

    // Clear environment variables in memory and in <dataDir>/.env so the removal sticks.
    const envVars = PROVIDER_ENV_VARS[providerId] ?? [];
    for (const key of envVars) {
      delete process.env[key];
    }
    stripEnvVarsFromDotEnv(join(this.#dataDir, ".env"), envVars);
  }

  async read(providerId: string): Promise<Credential | undefined> {
    return this.#readEffective(providerId);
  }

  async list(): Promise<readonly CredentialInfo[]> {
    const file = this.#readFile();
    const out = new Map<string, CredentialInfo>();
    for (const [providerId, cred] of Object.entries(file.credentials)) {
      out.set(providerId, { providerId, type: cred.type });
    }
    if (!out.has("anthropic") && this.isExternalAdopted("anthropic")) {
      out.set("anthropic", { providerId: "anthropic", type: "oauth" });
    }
    return [...out.values()];
  }

  async #withLock<T>(providerId: string, action: () => T | Promise<T>): Promise<T> {
    const prev = this.#locks.get(providerId) ?? Promise.resolve();
    const run = prev.catch(() => undefined).then(action);
    this.#locks.set(providerId, run);
    try {
      return await run;
    } finally {
      if (this.#locks.get(providerId) === run) this.#locks.delete(providerId);
    }
  }

  async modify(
    providerId: string,
    fn: (current: Credential | undefined) => Promise<Credential | undefined>,
    options?: { signal?: AbortSignal },
  ): Promise<Credential | undefined> {
    return this.#withLock(providerId, async () => {
      options?.signal?.throwIfAborted();
      const current = this.#readEffective(providerId);
      const next = await fn(current);
      if (next !== undefined) {
        const file = this.#readFile();
        file.credentials[providerId] = next;
        this.#writeFile(file);
        return next;
      }
      return current;
    });
  }

  async delete(providerId: string): Promise<void> {
    return this.#withLock(providerId, () => {
      const file = this.#readFile();
      if (providerId in file.credentials) {
        delete file.credentials[providerId];
        this.#writeFile(file);
      }
    });
  }
}

export function buildModelsWithStore(config: GyrConfig): {
  models: MutableModels;
  credentialStore: GyrCredentialStore;
} {
  const credentialStore = new GyrCredentialStore(config.dataDir);
  const models = builtinModels({
    identity: {
      attribution: { name: "Gyr", url: "https://github.com/fpanizza1/gyr" },
    },
    credentials: credentialStore,
  });

  // Extend the built-in Google provider with stored-key support, GOOGLE_API_KEY fallback,
  // and extra preview models (e.g. gemini-helium or comma-separated GYR_EXTRA_GOOGLE_MODELS).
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
            resolve: async ({ ctx, credential }) => {
              if (credential?.key) {
                return { auth: { apiKey: credential.key }, env: credential.env, source: "stored credential" };
              }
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

  const localCfg = credentialStore.getLocal() ?? config.localLlm;
  if (localCfg) {
    models.setProvider(createLocalProvider(localCfg));
  }

  return { models, credentialStore };
}

export function buildModels(config: GyrConfig): MutableModels {
  return buildModelsWithStore(config).models;
}

function friendlySource(source: string | undefined, providerId: string, store?: GyrCredentialStore): string | undefined {
  if (!source) return undefined;
  const s = source.toLowerCase();
  if (providerId === "local") return "Local server";
  if (providerId === "anthropic" && (s.includes("oauth") || store?.isExternalAdopted("anthropic"))) return "Claude Pro OAuth";
  if (s.includes("oauth")) return supportsChatGPTLogin(providerId) ? "ChatGPT subscription" : "OAuth";
  if (s.includes("stored")) return "Saved key";
  return "Environment";
}

function providerOrderIndex(slug: string): number {
  const idx = (PREFERRED_PROVIDER_ORDER as readonly string[]).indexOf(slug);
  return idx === -1 ? 999 : idx;
}

export function supportsChatGPTLogin(id: string): boolean {
  return id === "openai" || id === "openai-codex";
}

/** List all supported providers (both configured and available to add) for the UI. */
export async function listProviderCatalog(
  models: MutableModels,
  store?: GyrCredentialStore,
): Promise<ProviderCatalogEntry[]> {
  const entries: ProviderCatalogEntry[] = [];
  const all = models.getProviders();

  for (const p of all) {
    if (p.id === "local") continue;
    const chatgptLogin = supportsChatGPTLogin(p.id) && Boolean(p.auth.oauth?.login);
    const modelCount = p.getModels().length;
    if (modelCount === 0 || (!p.auth.apiKey && !chatgptLogin)) continue;

    const check = await models.checkAuth(p.id).catch(() => undefined);
    const configured = Boolean(check);
    entries.push({
      id: p.id,
      name: p.name || p.id,
      configured,
      source: configured ? friendlySource(check?.source, p.id, store) : undefined,
      model_count: modelCount,
      kind: p.auth.apiKey ? "api_key" : "oauth",
      chatgpt_login: chatgptLogin || undefined,
      external_available: !configured && store?.hasExternalAvailable(p.id) ? true : undefined,
    });
  }

  // Always offer the Local (Ollama / vLLM / llama.cpp) OpenAI-compatible provider entry.
  const localProvider = models.getProvider("local");
  const localCfg = store?.getLocal();
  const localConfigured = Boolean(localProvider);
  entries.push({
    id: "local",
    name: "Local (Ollama / vLLM)",
    configured: localConfigured,
    source: localConfigured ? "Local server" : undefined,
    model_count: localProvider ? localProvider.getModels().length : 0,
    kind: "local",
    base_url: localCfg?.baseUrl ?? localProvider?.baseUrl,
  });

  entries.sort(
    (a, b) =>
      Number(b.configured) - Number(a.configured) ||
      providerOrderIndex(a.id) - providerOrderIndex(b.id) ||
      a.name.localeCompare(b.name),
  );
  return entries;
}

/** Add or update a provider's credentials (or local server config) live without restarting. */
export async function configureProvider(
  models: MutableModels,
  store: GyrCredentialStore,
  input: SetProviderInput,
): Promise<void> {
  const id = input.provider.trim();
  if (!id) throw new Error("provider is required");

  if (id === "local") {
    const rawUrl = (input.base_url ?? "").trim().replace(/\/+$/, "");
    if (!rawUrl || !/^https?:\/\/.+/i.test(rawUrl)) {
      throw new Error("Local provider requires a valid http:// or https:// base URL");
    }
    const modelIds = (input.models ?? []).map((m) => m.trim()).filter(Boolean);
    const cfg: LocalProviderConfig = {
      baseUrl: rawUrl,
      apiKey: (input.api_key ?? "").trim() || "local",
      models: modelIds,
    };
    store.setLocal(cfg);
    models.setProvider(createLocalProvider(cfg));
    try {
      await models.refresh({
        providers: ["local"],
        allowNetwork: true,
        force: true,
        signal: AbortSignal.timeout(5000),
      });
    } catch {
      // Best-effort discovery; static models remain available.
    }
    return;
  }

  const provider = models.getProvider(id);
  if (!provider) {
    throw new Error(`Unknown provider: ${id}`);
  }
  if (!provider.auth.apiKey) {
    throw new Error(`${provider.name || id} requires sign-in`);
  }

  if (input.adopt_external && store.hasExternalAvailable(id)) {
    store.adoptExternal(id);
    return;
  }

  const apiKey = (input.api_key ?? "").trim();
  if (!apiKey) {
    throw new Error(`API key is required for ${provider.name || id}`);
  }
  await store.setApiKey(id, apiKey);
}

/** Remove a configured provider live without restarting. */
export async function removeConfiguredProvider(
  models: MutableModels,
  store: GyrCredentialStore,
  providerId: string,
): Promise<void> {
  const id = providerId.trim();
  if (!id) throw new Error("provider is required");
  await store.removeProvider(id);
  if (id === "local") {
    models.deleteProvider("local");
  }
}

/** Resolve the best available default model when none is explicitly configured. */
export async function resolveDefaultModel(
  models: MutableModels,
  preferred?: ModelRef,
): Promise<ModelRef | undefined> {
  if (preferred) {
    const found = models.getModel(preferred.provider, preferred.modelId);
    if (found) {
      const auth = await models.checkAuth(preferred.provider).catch(() => undefined);
      if (auth) return preferred;
    }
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
    const auth = await models.checkAuth(preferred.provider).catch(() => undefined);
    if (auth) return preferred;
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

  return [...byProvider.entries()]
    .sort(([a], [b]) => providerOrderIndex(a) - providerOrderIndex(b) || a.localeCompare(b))
    .map(([slug, list]) => ({
      slug,
      name: models.getProvider(slug)?.name ?? slug,
      models: list.map((m) => m.id),
      effort_levels: Object.fromEntries(
        list.filter((m) => m.reasoning).map((m) => [m.id, getSupportedThinkingLevels(m)]),
      ),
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
