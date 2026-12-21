import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";

/**
 * Env var patterns stripped from child shell environments so LLM-invoked bash commands
 * never see provider API keys, auth tokens, or vault secrets (Nod-style vault boundary).
 */
const SENSITIVE_KEY_RE =
  /(?:^|_)(?:API_KEY|SECRET|TOKEN|PASSWORD|PASS|CREDENTIAL|PRIVATE_KEY|AUTH_KEY)(?:$|_)/i;

const EXPLICIT_STRIP_KEYS = new Set([
  "GYR_AUTH_TOKEN",
  "GYR_AUTH_PASS",
  "ANTHROPIC_API_KEY",
  "OPENAI_API_KEY",
  "GEMINI_API_KEY",
  "GOOGLE_API_KEY",
  "OPENROUTER_API_KEY",
  "DEEPSEEK_API_KEY",
  "OPENCODE_API_KEY",
  "KIMI_API_KEY",
  "MOONSHOT_API_KEY",
  "ZAI_API_KEY",
  "GLM_API_KEY",
  "BRAVE_API_KEY",
  "EXA_API_KEY",
  "TAVILY_API_KEY",
]);

/**
 * Host-side secret vault. Secrets live on disk (0600 on POSIX) and are injected only by
 * trusted host tools (HTTP/MCP/search), never passed into the LLM prompt or shell env.
 */
export class SecretVault {
  readonly #path: string;
  #secrets = new Map<string, string>();

  constructor(dataDir: string) {
    this.#path = join(dataDir, "vault.json");
    this.reload();
  }

  reload(): void {
    this.#secrets.clear();
    if (!existsSync(this.#path)) return;
    try {
      const raw = JSON.parse(readFileSync(this.#path, "utf8")) as Record<string, unknown>;
      for (const [k, v] of Object.entries(raw)) {
        if (typeof v === "string") this.#secrets.set(k, v);
      }
    } catch {
      // Ignore corrupt/empty file rather than crashing boot.
    }
  }

  get(name: string): string | undefined {
    return this.#secrets.get(name) ?? process.env[name];
  }

  set(name: string, value: string): void {
    this.#secrets.set(name, value);
    this.#save();
  }

  delete(name: string): boolean {
    const ok = this.#secrets.delete(name);
    if (ok) this.#save();
    return ok;
  }

  listNames(): string[] {
    return [...this.#secrets.keys()].sort();
  }

  /** Build a sanitized process env for child shells: keeps PATH/HOME/LANG, strips secrets. */
  sanitizedShellEnv(extra?: Record<string, string>): NodeJS.ProcessEnv {
    const env: NodeJS.ProcessEnv = {};
    for (const [k, v] of Object.entries(process.env)) {
      if (v === undefined) continue;
      if (EXPLICIT_STRIP_KEYS.has(k) || SENSITIVE_KEY_RE.test(k)) continue;
      if (this.#secrets.has(k)) continue;
      env[k] = v;
    }
    if (extra) Object.assign(env, extra);
    return env;
  }

  /** Replace `{{vault:NAME}}` placeholders inside trusted host tool headers/configs. */
  interpolate(template: string): string {
    return template.replace(/\{\{vault:([A-Za-z0-9_.-]+)\}\}/g, (_m, name: string) => {
      const val = this.get(name);
      if (val === undefined) throw new Error(`Vault secret "${name}" is not set`);
      return val;
    });
  }

  #save(): void {
    mkdirSync(dirname(this.#path), { recursive: true });
    const tmp = `${this.#path}.tmp.${process.pid}`;
    const obj: Record<string, string> = {};
    for (const [k, v] of this.#secrets) obj[k] = v;
    writeFileSync(tmp, JSON.stringify(obj, null, 2), { encoding: "utf8", mode: 0o600 });
    renameSync(tmp, this.#path);
  }
}
