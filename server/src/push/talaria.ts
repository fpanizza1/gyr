import { createCipheriv, randomBytes, randomUUID } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { basename, dirname, join } from "node:path";
import { deflateSync } from "node:zlib";

const AAD = Buffer.from("gyr-push-v1", "utf8");
const MAX_SEALED_B64 = 3600;
const MAX_BODY = 3000;
const MAX_DEVICES = 20;

const MEDIA_TAG_RE = /(?<![A-Za-z0-9_])MEDIA:(?:"([^"\r\n]+)"|'([^'\r\n]+)'|([^\s"'<>`]+))/g;
const SILENCE_MARKERS = new Set(["[SILENT]", "SILENT", "NO_REPLY", "NO REPLY"]);

export interface RegisteredDevice {
  token: string;
  key: string; // 32-byte base64 AES-256-GCM key
  name: string;
  updated: number;
}

export interface PushPayload {
  kind: "reply" | "prompt" | "cron" | "message";
  title: string;
  body: string;
  session?: string;
  job_id?: string;
  id?: string;
}

export interface SealedEnvelope {
  v: "1";
  n: string;
  c: string;
}

export function isSilenceReply(text: string): boolean {
  const norm = text
    .trim()
    .toUpperCase()
    .replace(/\s+/g, " ")
    .replace(/\[\s+/g, "[")
    .replace(/\s+\]/g, "]");
  return SILENCE_MARKERS.has(norm);
}

/** Replace inline `MEDIA:/path/to/file` tokens with just the basename for push previews. */
export function stripMediaTags(text: string): string {
  return (text || "").replace(MEDIA_TAG_RE, (_m, q1?: string, q2?: string, raw?: string) => {
    let target = q1 ?? q2 ?? raw ?? "";
    let trail = "";
    if (!q1 && !q2) {
      while (target.length > 0) {
        const last = target[target.length - 1];
        const unmatched =
          ".,;:!?".includes(last) ||
          (last === ")" && countChar(target, ")") > countChar(target, "(")) ||
          (last === "]" && countChar(target, "]") > countChar(target, "[")) ||
          (last === "}" && countChar(target, "}") > countChar(target, "{"));
        if (!unmatched) break;
        trail = last + trail;
        target = target.slice(0, -1);
      }
    }
    const clean = target.replace(/[/\\]+$/, "");
    return (basename(clean) || clean) + trail;
  });
}

function countChar(s: string, ch: string): number {
  let n = 0;
  for (let i = 0; i < s.length; i++) if (s[i] === ch) n++;
  return n;
}

/** Seal a push payload for a specific phone using AES-256-GCM + zlib, auto-clipping body to fit FCM's 4 KB limit. */
export function sealPushEnvelope(keyB64: string, data: Record<string, string>): SealedEnvelope {
  const key = Buffer.from(keyB64, "base64");
  if (key.length !== 32) throw new Error("Push device key must be 32 bytes");

  let body = data.body ?? "";
  while (true) {
    const plain = deflateSync(Buffer.from(JSON.stringify({ ...data, body }), "utf8"), { level: 9 });
    const nonce = randomBytes(12);
    const cipher = createCipheriv("aes-256-gcm", key, nonce);
    cipher.setAAD(AAD);
    const enc = Buffer.concat([cipher.update(plain), cipher.final(), cipher.getAuthTag()]);
    const sealed = enc.toString("base64");
    if (sealed.length <= MAX_SEALED_B64 || body.length === 0) {
      return { v: "1", n: nonce.toString("base64"), c: sealed };
    }
    body = body.slice(0, Math.floor(body.length * 0.8)).trimEnd() + "…";
  }
}

export class PushService {
  readonly #storePath: string;
  readonly #relayUrl: string;

  constructor(dataDir: string, relayUrl: string) {
    this.#storePath = join(dataDir, "push-devices.json");
    this.#relayUrl = relayUrl.replace(/\/+$/, "");
  }

  load(): Record<string, RegisteredDevice> {
    if (!existsSync(this.#storePath)) return {};
    try {
      const parsed = JSON.parse(readFileSync(this.#storePath, "utf8")) as unknown;
      return parsed && typeof parsed === "object" ? (parsed as Record<string, RegisteredDevice>) : {};
    } catch {
      return {};
    }
  }

  #save(devices: Record<string, RegisteredDevice>): void {
    mkdirSync(dirname(this.#storePath), { recursive: true });
    const tmp = `${this.#storePath}.tmp.${process.pid}`;
    writeFileSync(tmp, JSON.stringify(devices, null, 2), { encoding: "utf8", mode: 0o600 });
    renameSync(tmp, this.#storePath);
  }

  register(device: string, token: string, keyB64: string, name = "Phone"): void {
    const dev = device.trim();
    const tok = token.trim();
    const label = (name.trim() || "Phone").slice(0, 80);
    if (!dev || dev.length > 64 || !tok || tok.length > 1024) {
      throw new Error("device and token are required");
    }
    const key = Buffer.from(keyB64 || "", "base64");
    if (key.length !== 32) {
      throw new Error("key must be 32 bytes base64");
    }

    const devices = this.load();
    for (const [id, entry] of Object.entries(devices)) {
      if (id !== dev && entry.token === tok) delete devices[id];
    }
    devices[dev] = { token: tok, key: keyB64, name: label, updated: Math.floor(Date.now() / 1000) };

    const ids = Object.keys(devices);
    if (ids.length > MAX_DEVICES) {
      ids
        .sort((a, b) => (devices[a].updated ?? 0) - (devices[b].updated ?? 0))
        .slice(0, ids.length - MAX_DEVICES)
        .forEach((old) => delete devices[old]);
    }
    this.#save(devices);
  }

  forget(device: string): boolean {
    const devices = this.load();
    if (!(device in devices)) return false;
    delete devices[device];
    this.#save(devices);
    return true;
  }

  list(): Array<{ device: string; name: string; updated: number }> {
    return Object.entries(this.load()).map(([device, d]) => ({
      device,
      name: d.name,
      updated: d.updated,
    }));
  }

  async pushAll(payload: PushPayload): Promise<{ ok: boolean; detail: string }> {
    const devices = this.load();
    const entries = Object.entries(devices);
    if (entries.length === 0) {
      return { ok: false, detail: "no push devices registered" };
    }

    const rawBody = stripMediaTags(payload.body).trim();
    const clippedBody = rawBody.length <= MAX_BODY ? rawBody : rawBody.slice(0, MAX_BODY).trimEnd() + "…";
    const data: Record<string, string> = {
      id: payload.id ?? randomUUID().replace(/-/g, "").slice(0, 12),
      kind: payload.kind,
      title: payload.title.trim() || "Gyr",
      body: clippedBody || "Finished",
    };
    if (payload.session) data.session = payload.session;
    if (payload.job_id) data.job_id = payload.job_id;

    const sent: string[] = [];
    const errors: string[] = [];
    const gone: string[] = [];

    await Promise.all(
      entries.map(async ([deviceId, entry]) => {
        try {
          const resp = await fetch(`${this.#relayUrl}/v1/push`, {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({
              token: entry.token,
              data: sealPushEnvelope(entry.key, data),
            }),
            signal: AbortSignal.timeout(20_000),
          });
          if (resp.status === 410) {
            gone.push(deviceId);
          } else if (resp.status >= 300) {
            const txt = await resp.text().catch(() => "");
            errors.push(`${entry.name}: HTTP ${resp.status} ${txt.slice(0, 160)}`);
          } else {
            const json = (await resp.json().catch(() => ({}))) as { id?: string };
            sent.push(String(json.id ?? data.id));
          }
        } catch (err) {
          errors.push(`${entry.name}: ${err instanceof Error ? err.message : String(err)}`);
        }
      }),
    );

    for (const id of gone) this.forget(id);

    if (sent.length > 0) return { ok: true, detail: sent.join(",") };
    if (gone.length > 0 && errors.length === 0) {
      return { ok: false, detail: "registered push devices expired; open app to re-register" };
    }
    return { ok: false, detail: errors.join("; ") || "push failed" };
  }
}
