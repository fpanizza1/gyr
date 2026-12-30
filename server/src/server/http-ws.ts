import { timingSafeEqual } from "node:crypto";
import { createReadStream, existsSync, realpathSync, statSync } from "node:fs";
import { createServer, type IncomingMessage, type Server, type ServerResponse } from "node:http";
import { homedir, tmpdir } from "node:os";
import { basename, extname, isAbsolute, relative, resolve } from "node:path";
import type { ModelRef } from "@earendil-works/pi-durable";
import { WebSocket, WebSocketServer } from "ws";
import { MAX_UPLOAD_BYTES, type GyrRuntime } from "../harness/runtime.js";
import type { UpdateCronJobPatch } from "../scheduler/cron.js";
import type { ProjectStatus, ServerEvent, TriggerType } from "../types.js";
import { applyServerUpdate, checkServerUpdate } from "../update.js";
import { ProviderLogin } from "./provider-login.js";

const SERVER_VERSION = "0.0.3";
const HEARTBEAT_INTERVAL_MS = 15_000;
const MAX_WEBHOOK_BYTES = 1024 * 1024;

const MIME_TYPES: Record<string, string> = {
  ".png": "image/png",
  ".jpg": "image/jpeg",
  ".jpeg": "image/jpeg",
  ".gif": "image/gif",
  ".webp": "image/webp",
  ".bmp": "image/bmp",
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

interface JsonRpcRequest {
  jsonrpc?: string;
  id?: string | number | null;
  method?: string;
  params?: Record<string, unknown>;
}

interface AliveWebSocket extends WebSocket {
  isAlive?: boolean;
}

function safeEqual(a: string, b: string): boolean {
  const ab = Buffer.from(a, "utf8");
  const bb = Buffer.from(b, "utf8");
  if (ab.length !== bb.length) return false;
  return timingSafeEqual(ab, bb);
}

function isLoopback(addr: string | undefined): boolean {
  if (!addr) return false;
  return addr === "127.0.0.1" || addr === "::1" || addr === "::ffff:127.0.0.1";
}

function encodeRfc5987(name: string): string {
  return encodeURIComponent(name).replace(/['()*]/g, (c) => `%${c.charCodeAt(0).toString(16).toUpperCase()}`);
}

function isWithinRoot(targetPath: string, root: string): boolean {
  const rel = relative(root, targetPath);
  return rel === "" || (!rel.startsWith("..") && !isAbsolute(rel));
}

function sendJson(res: ServerResponse, status: number, body: unknown): void {
  const payload = JSON.stringify(body);
  res.writeHead(status, {
    "Content-Type": "application/json; charset=utf-8",
    "Content-Length": Buffer.byteLength(payload),
    "Cache-Control": "no-store",
  });
  res.end(payload);
}

async function readBody(req: IncomingMessage, maxBytes: number): Promise<Buffer> {
  const chunks: Buffer[] = [];
  let total = 0;
  for await (const chunk of req) {
    const buf = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk);
    total += buf.byteLength;
    if (total > maxBytes) {
      throw new HttpError(413, `Payload exceeds ${maxBytes} bytes`);
    }
    chunks.push(buf);
  }
  return Buffer.concat(chunks);
}

class HttpError extends Error {
  constructor(
    readonly status: number,
    message: string,
  ) {
    super(message);
  }
}

export class GyrServer {
  readonly #runtime: GyrRuntime;
  readonly #startedAt = Date.now();
  readonly #server: Server;
  readonly #wss: WebSocketServer;
  readonly #clients = new Set<AliveWebSocket>();
  // Both OpenAI browser flows share the same loopback callback port.
  #login?: { owner: AliveWebSocket; flow: ProviderLogin };
  readonly #unsubEvents: () => void;
  #heartbeat?: NodeJS.Timeout;

  constructor(runtime: GyrRuntime) {
    this.#runtime = runtime;
    this.#server = createServer((req, res) => {
      void this.#handleHttp(req, res);
    });
    this.#wss = new WebSocketServer({ noServer: true });

    this.#server.on("upgrade", (req, socket, head) => {
      const url = new URL(req.url ?? "/", `http://${req.headers.host ?? "localhost"}`);
      if (url.pathname !== "/api/ws") {
        socket.write("HTTP/1.1 404 Not Found\r\n\r\n");
        socket.destroy();
        return;
      }
      if (!this.#isAuthorized(req, url)) {
        socket.write("HTTP/1.1 401 Unauthorized\r\n\r\n");
        socket.destroy();
        return;
      }
      this.#wss.handleUpgrade(req, socket, head, (ws) => {
        this.#wss.emit("connection", ws, req);
      });
    });

    this.#wss.on("connection", (rawWs) => {
      const ws = rawWs as AliveWebSocket;
      ws.isAlive = true;
      this.#clients.add(ws);

      ws.on("pong", () => {
        ws.isAlive = true;
      });
      ws.on("message", (data) => {
        void this.#handleWsMessage(ws, data.toString("utf8"));
      });
      ws.on("close", () => {
        if (this.#login?.owner === ws) this.#login.flow.cancel();
        this.#clients.delete(ws);
      });
      ws.on("error", () => {
        this.#clients.delete(ws);
      });
    });

    this.#unsubEvents = this.#runtime.onEvent((event) => {
      this.#broadcastEvent(event);
    });
  }

  async start(): Promise<{ host: string; port: number }> {
    const { host, port } = this.#runtime.config;
    await new Promise<void>((res, rej) => {
      this.#server.once("error", rej);
      this.#server.listen(port, host, () => {
        this.#server.off("error", rej);
        res();
      });
    });

    this.#heartbeat = setInterval(() => {
      for (const ws of this.#clients) {
        if (ws.isAlive === false) {
          this.#clients.delete(ws);
          ws.terminate();
          continue;
        }
        ws.isAlive = false;
        try {
          ws.ping();
        } catch {
          this.#clients.delete(ws);
          ws.terminate();
        }
      }
    }, HEARTBEAT_INTERVAL_MS);
    this.#heartbeat.unref();

    const addr = this.#server.address();
    if (addr && typeof addr === "object") {
      return { host: addr.address, port: addr.port };
    }
    return { host, port };
  }

  async stop(): Promise<void> {
    this.#login?.flow.cancel();
    this.#unsubEvents();
    if (this.#heartbeat) {
      clearInterval(this.#heartbeat);
      this.#heartbeat = undefined;
    }
    for (const ws of this.#clients) {
      try {
        ws.close(1001, "Server shutting down");
      } catch {
        ws.terminate();
      }
    }
    this.#clients.clear();

    await new Promise<void>((res) => {
      this.#wss.close(() => res());
    });
    await new Promise<void>((res) => {
      this.#server.close(() => res());
    });
  }

  #isAuthorized(req: IncomingMessage, url: URL): boolean {
    const { token, user, pass } = this.#runtime.config.auth;
    const hasToken = Boolean(token);
    const hasBasic = Boolean(user && pass);

    if (!hasToken && !hasBasic) {
      return isLoopback(req.socket.remoteAddress);
    }

    const authHeader = typeof req.headers.authorization === "string" ? req.headers.authorization.trim() : "";
    const xToken = typeof req.headers["x-gyr-token"] === "string" ? req.headers["x-gyr-token"].trim() : "";
    const qToken = url.searchParams.get("token")?.trim() ?? "";

    if (hasToken && token) {
      if (authHeader.toLowerCase().startsWith("bearer ")) {
        const provided = authHeader.slice(7).trim();
        if (safeEqual(provided, token)) return true;
      }
      if (xToken && safeEqual(xToken, token)) return true;
      if (qToken && safeEqual(qToken, token)) return true;
    }

    if (hasBasic && user && pass && authHeader.toLowerCase().startsWith("basic ")) {
      try {
        const decoded = Buffer.from(authHeader.slice(6).trim(), "base64").toString("utf8");
        const colon = decoded.indexOf(":");
        if (colon > 0) {
          const u = decoded.slice(0, colon);
          const p = decoded.slice(colon + 1);
          if (safeEqual(u, user) && safeEqual(p, pass)) return true;
        }
      } catch {
        return false;
      }
    }

    return false;
  }

  #broadcastEvent(event: ServerEvent): void {
    const frame = JSON.stringify({
      jsonrpc: "2.0",
      method: "event",
      params: event,
    });
    for (const ws of this.#clients) {
      if (ws.readyState === WebSocket.OPEN) {
        try {
          ws.send(frame);
        } catch {
          // ignore send errors on closing socket
        }
      }
    }
  }

  async #handleHttp(req: IncomingMessage, res: ServerResponse): Promise<void> {
    const url = new URL(req.url ?? "/", `http://${req.headers.host ?? "localhost"}`);
    const method = (req.method ?? "GET").toUpperCase();
    const path = url.pathname;

    try {
      // Unauthenticated health probe.
      if (method === "GET" && path === "/api/health") {
        sendJson(res, 200, {
          ok: true,
          name: "gyr",
          version: SERVER_VERSION,
          uptime_s: Math.floor((Date.now() - this.#startedAt) / 1000),
        });
        return;
      }

      // Per-webhook secret authenticated inbound trigger route (before global auth check).
      if (method === "POST" && path.startsWith("/api/hooks/")) {
        await this.#handleWebhook(req, res, url, path);
        return;
      }

      if (!this.#isAuthorized(req, url)) {
        sendJson(res, 401, { error: "Unauthorized" });
        return;
      }

      if (method === "POST" && path === "/api/uploads") {
        await this.#handleUpload(req, res);
        return;
      }

      if (method === "GET" && path === "/api/files") {
        this.#handleFileByPath(res, url);
        return;
      }

      if (method === "GET" && path.startsWith("/api/files/")) {
        const id = decodeURIComponent(path.slice("/api/files/".length));
        this.#handleFileById(res, id, url.searchParams.get("download") === "1");
        return;
      }

      if (method === "POST" && (path === "/api/push/register" || path === "/api/plugins/talaria/register")) {
        const buf = await readBody(req, 64 * 1024);
        const body = JSON.parse(buf.toString("utf8")) as {
          device?: string;
          token?: string;
          key?: string;
          name?: string;
        };
        this.#runtime.push.register(body.device ?? "", body.token ?? "", body.key ?? "", body.name);
        sendJson(res, 200, { ok: true });
        return;
      }

      if (method === "DELETE" && path.startsWith("/api/push/register/")) {
        const device = decodeURIComponent(path.slice("/api/push/register/".length));
        const ok = this.#runtime.push.forget(device);
        sendJson(res, ok ? 200 : 404, { ok });
        return;
      }

      sendJson(res, 404, { error: "Not found" });
    } catch (err) {
      if (err instanceof HttpError) {
        sendJson(res, err.status, { error: err.message });
      } else {
        sendJson(res, 400, { error: err instanceof Error ? err.message : String(err) });
      }
    }
  }

  async #handleWebhook(req: IncomingMessage, res: ServerResponse, url: URL, path: string): Promise<void> {
    const slug = decodeURIComponent(path.slice("/api/hooks/".length)).trim();
    if (!slug) {
      sendJson(res, 400, { error: "Webhook slug is required" });
      return;
    }

    const buf = await readBody(req, MAX_WEBHOOK_BYTES);
    const rawBody = buf.toString("utf8");
    const contentType = String(req.headers["content-type"] ?? "").toLowerCase();

    let payload: unknown = {};
    if (rawBody.trim()) {
      if (contentType.includes("application/json") || rawBody.trimStart().startsWith("{") || rawBody.trimStart().startsWith("[")) {
        try {
          payload = JSON.parse(rawBody);
        } catch {
          sendJson(res, 400, { error: "Invalid JSON payload" });
          return;
        }
      } else {
        payload = rawBody;
      }
    }

    const headerSecret =
      typeof req.headers["x-gyr-hook-secret"] === "string" ? req.headers["x-gyr-hook-secret"].trim() : "";
    const authHeader = typeof req.headers.authorization === "string" ? req.headers.authorization.trim() : "";
    const bearerSecret = authHeader.toLowerCase().startsWith("bearer ") ? authHeader.slice(7).trim() : "";
    const querySecret = url.searchParams.get("secret")?.trim() ?? "";
    const secret = headerSecret || bearerSecret || querySecret;

    const result = this.#runtime.cron.handleWebhook(slug, {
      secret,
      payload,
      headers: req.headers,
    });
    sendJson(res, result.status, result);
  }

  async #handleUpload(req: IncomingMessage, res: ServerResponse): Promise<void> {
    const contentType = String(req.headers["content-type"] ?? "").toLowerCase();

    if (contentType.includes("application/json")) {
      // Base64 overhead is ~4/3 of binary max size.
      const buf = await readBody(req, Math.ceil(MAX_UPLOAD_BYTES * 1.4) + 64 * 1024);
      const body = JSON.parse(buf.toString("utf8")) as {
        filename?: string;
        mime?: string;
        content_base64?: string;
      };
      if (!body.content_base64) {
        throw new HttpError(400, "content_base64 is required");
      }
      const b64 = body.content_base64.includes(",") ? body.content_base64.split(",").pop()! : body.content_base64;
      const bytes = Buffer.from(b64, "base64");
      const rec = this.#runtime.saveUpload(body.filename || "upload.bin", bytes, body.mime);
      sendJson(res, 200, rec);
      return;
    }

    const bytes = await readBody(req, MAX_UPLOAD_BYTES);
    const rawHeaderName = req.headers["x-filename"];
    const filename = typeof rawHeaderName === "string" ? decodeURIComponent(rawHeaderName) : "upload.bin";
    const rec = this.#runtime.saveUpload(filename, bytes, contentType || undefined);
    sendJson(res, 200, rec);
  }

  #handleFileByPath(res: ServerResponse, url: URL): void {
    const rawPath = url.searchParams.get("path");
    if (!rawPath) throw new HttpError(400, "path query parameter is required");

    const cfg = this.#runtime.config;
    const candidate = resolve(rawPath);
    if (!existsSync(candidate)) {
      throw new HttpError(404, "File not found");
    }

    const realCandidate = realpathSync(candidate);
    const allowedRoots = [cfg.workspaceDir, cfg.dataDir, cfg.uploadsDir, tmpdir(), homedir()].map((r) => {
      try {
        return realpathSync(r);
      } catch {
        return resolve(r);
      }
    });

    if (!allowedRoots.some((root) => isWithinRoot(realCandidate, root))) {
      throw new HttpError(403, "Path outside allowed roots");
    }

    const st = statSync(realCandidate);
    if (!st.isFile()) {
      throw new HttpError(400, "Not a file");
    }

    const mime = MIME_TYPES[extname(realCandidate).toLowerCase()] ?? "application/octet-stream";
    const download = url.searchParams.get("download") === "1";
    this.#streamFile(res, realCandidate, basename(realCandidate), mime, st.size, download);
  }

  #handleFileById(res: ServerResponse, id: string, download: boolean): void {
    const rec = this.#runtime.getUpload(id);
    if (!rec || !existsSync(rec.path)) {
      throw new HttpError(404, "File not found");
    }
    const st = statSync(rec.path);
    this.#streamFile(res, rec.path, rec.name, rec.mime, st.size, download);
  }

  #streamFile(
    res: ServerResponse,
    filePath: string,
    filename: string,
    mime: string,
    size: number,
    download: boolean,
  ): void {
    const disp = download ? "attachment" : "inline";
    const asciiFallback = filename.replace(/[^\x20-\x7e]/g, "_").replace(/["\\]/g, "_");
    res.writeHead(200, {
      "Content-Type": mime,
      "Content-Length": size,
      "Content-Disposition": `${disp}; filename="${asciiFallback}"; filename*=UTF-8''${encodeRfc5987(filename)}`,
      "X-Content-Type-Options": "nosniff",
    });
    createReadStream(filePath).pipe(res);
  }

  async #handleWsMessage(ws: AliveWebSocket, raw: string): Promise<void> {
    let req: JsonRpcRequest;
    try {
      req = JSON.parse(raw) as JsonRpcRequest;
    } catch {
      ws.send(JSON.stringify({ jsonrpc: "2.0", id: null, error: { code: -32700, message: "Parse error" } }));
      return;
    }

    const id = req.id ?? null;
    const method = req.method;
    const params = req.params && typeof req.params === "object" ? req.params : {};

    if (!method || typeof method !== "string") {
      if (id !== null) {
        ws.send(JSON.stringify({ jsonrpc: "2.0", id, error: { code: -32600, message: "Invalid Request" } }));
      }
      return;
    }

    try {
      const result = await this.#dispatchRpc(ws, method, params);
      if (id !== null && ws.readyState === WebSocket.OPEN) {
        ws.send(JSON.stringify({ jsonrpc: "2.0", id, result }));
      }
    } catch (err) {
      const code = err instanceof RpcError ? err.code : -32000;
      const message = err instanceof Error ? err.message : String(err);
      if (id !== null && ws.readyState === WebSocket.OPEN) {
        ws.send(JSON.stringify({ jsonrpc: "2.0", id, error: { code, message } }));
      }
    }
  }

  async #dispatchRpc(ws: AliveWebSocket, method: string, params: Record<string, unknown>): Promise<unknown> {
    const rt = this.#runtime;

    switch (method) {
      case "ping":
        return { pong: Date.now() };

      // Sessions
      case "session.list": {
        const sessions = await rt.listSessions({
          archived: typeof params.archived === "boolean" ? params.archived : undefined,
          limit: typeof params.limit === "number" ? params.limit : undefined,
        });
        return { sessions };
      }
      case "session.create": {
        const session = await rt.createSession({
          title: asOptionalString(params.title),
          provider: asOptionalString(params.provider),
          model: asOptionalString(params.model),
          effort: parseEffort(params.effort),
        });
        return { session };
      }
      case "session.get": {
        const sessionId = requireString(params.session_id, "session_id");
        return await rt.getSession(sessionId);
      }
      case "session.update": {
        const sessionId = requireString(params.session_id, "session_id");
        const session = await rt.updateSession(sessionId, {
          title: asOptionalString(params.title),
          archived: typeof params.archived === "boolean" ? params.archived : undefined,
          provider: asOptionalString(params.provider),
          model: asOptionalString(params.model),
          effort: parseEffort(params.effort),
        });
        return { session };
      }
      case "session.delete": {
        const sessionId = requireString(params.session_id, "session_id");
        await rt.deleteSession(sessionId);
        return { ok: true };
      }
      case "session.search": {
        const query = requireString(params.query, "query");
        const limit = typeof params.limit === "number" ? params.limit : undefined;
        return { matches: rt.searchSessions(query, limit) };
      }
      case "session.rewind": {
        const sessionId = requireString(params.session_id, "session_id");
        const entryId = requireString(params.entry_id, "entry_id");
        return await rt.rewindSession(sessionId, entryId);
      }
      case "session.fork": {
        const sessionId = requireString(params.session_id, "session_id");
        const entryId = requireString(params.entry_id, "entry_id");
        const session = await rt.forkSession(sessionId, entryId, asOptionalString(params.title));
        return { session };
      }

      // Turns & Live Control
      case "turn.submit": {
        const sessionId = requireString(params.session_id, "session_id");
        const text = typeof params.text === "string" ? params.text : "";
        const attachments = Array.isArray(params.attachments)
          ? params.attachments.filter((x): x is string => typeof x === "string")
          : undefined;
        const editEntryId = asOptionalString(params.edit_entry_id);
        return await rt.submitTurn({ sessionId, text, attachments, editEntryId });
      }
      case "turn.steer": {
        const sessionId = requireString(params.session_id, "session_id");
        const text = requireString(params.text, "text");
        await rt.steerTurn(sessionId, text, asOptionalString(params.subagent_id));
        return { ok: true };
      }
      case "turn.stop": {
        const sessionId = requireString(params.session_id, "session_id");
        await rt.stopTurn(sessionId, asOptionalString(params.subagent_id));
        return { ok: true };
      }
      case "btw.ask": {
        const sessionId = requireString(params.session_id, "session_id");
        const text = requireString(params.text, "text");
        return await rt.askBtw(sessionId, text);
      }
      case "btw.stop": {
        const sessionId = requireString(params.session_id, "session_id");
        const sideId = requireString(params.side_id, "side_id");
        await rt.stopBtw(sessionId, sideId);
        return { ok: true };
      }
      case "prompt.respond": {
        const promptId = requireString(params.prompt_id, "prompt_id");
        const decision = params.decision;
        if (typeof decision !== "string" && (!decision || typeof decision !== "object")) {
          throw new RpcError(-32602, "decision must be a string or object");
        }
        await rt.respondPrompt(promptId, decision as string | Record<string, string>);
        return { ok: true };
      }

      // Server self-update
      case "server.update.check":
        return await checkServerUpdate();
      case "server.update.apply":
        return await applyServerUpdate();

      // Models & Providers
      case "model.list":
        return await rt.listModels();
      case "provider.list":
        return { providers: await rt.listProviders() };
      case "provider.login": {
        if (this.#login) throw new Error("Another ChatGPT sign-in is already in progress.");
        const provider = requireString(params.provider, "provider");
        const flow = new ProviderLogin(provider);
        this.#login = { owner: ws, flow };
        try {
          await flow.run(rt.models, rt.credentialStore, (url) => {
            if (ws.readyState === WebSocket.OPEN) {
              ws.send(JSON.stringify({ jsonrpc: "2.0", method: "provider.login.url", params: { provider, url } }));
            }
          });
          return await rt.providerUpdated();
        } finally {
          this.#login = undefined;
        }
      }
      case "provider.login.cancel":
      case "provider.login.submit": {
        if (this.#login?.owner !== ws) throw new Error("No sign-in pending on this connection.");
        if (method === "provider.login.cancel") this.#login.flow.cancel();
        else this.#login.flow.submit(requireString(params.url, "url"));
        return { ok: true };
      }
      case "provider.set": {
        const provider = requireString(params.provider, "provider");
        if (this.#login?.flow.provider === provider.trim()) throw new Error("Sign-in in progress.");
        const apiKey = asOptionalString(params.api_key);
        const baseUrl = asOptionalString(params.base_url);
        const modelsRaw = Array.isArray(params.models)
          ? params.models.filter((m): m is string => typeof m === "string")
          : asOptionalString(params.models)
              ?.split(",")
              .map((s: string) => s.trim())
              .filter(Boolean);
        const adoptExternal = Boolean(params.adopt_external);
        return await rt.setProvider({
          provider,
          api_key: apiKey,
          base_url: baseUrl,
          models: modelsRaw,
          adopt_external: adoptExternal,
        });
      }
      case "provider.remove": {
        const provider = requireString(params.provider, "provider");
        if (this.#login?.flow.provider === provider.trim()) throw new Error("Sign-in in progress.");
        return await rt.removeProvider(provider);
      }

      // Scheduled Jobs / Automations (cron.* and automation.* aliases)
      case "cron.list":
      case "automation.list":
        return { jobs: rt.cron.list() };
      case "cron.create":
      case "automation.create": {
        const triggerType = (asOptionalString(params.trigger_type) ?? "schedule") as TriggerType;
        const scriptOnly = Boolean(params.script_only);
        const schedule = triggerType === "schedule"
          ? requireString(params.schedule, "schedule")
          : (asOptionalString(params.schedule) ?? "");
        const prompt = scriptOnly ? (asOptionalString(params.prompt) ?? "") : requireString(params.prompt, "prompt");
        const job = rt.cron.create({
          name: requireString(params.name, "name"),
          schedule,
          prompt,
          check_cmd: asOptionalString(params.check_cmd),
          script_only: scriptOnly,
          enabled: typeof params.enabled === "boolean" ? params.enabled : undefined,
          deliver_push: typeof params.deliver_push === "boolean" ? params.deliver_push : undefined,
          model: isModelRef(params.model) ? params.model : undefined,
          trigger_type: triggerType,
          trigger_config: isPlainObject(params.trigger_config) ? params.trigger_config : undefined,
          cooldown_seconds: typeof params.cooldown_seconds === "number" ? params.cooldown_seconds : undefined,
        });
        return { job };
      }
      case "cron.update":
      case "automation.update": {
        const id = requireString(params.id, "id");
        const patch: UpdateCronJobPatch = {};
        if (typeof params.enabled === "boolean") patch.enabled = params.enabled;
        if (typeof params.name === "string") patch.name = params.name;
        if (typeof params.schedule === "string") patch.schedule = params.schedule;
        if (typeof params.prompt === "string") patch.prompt = params.prompt;
        if (typeof params.check_cmd === "string" || params.check_cmd === null) patch.check_cmd = params.check_cmd;
        if (typeof params.script_only === "boolean") patch.script_only = params.script_only;
        if (typeof params.deliver_push === "boolean") patch.deliver_push = params.deliver_push;
        if (typeof params.trigger_type === "string") patch.trigger_type = params.trigger_type as TriggerType;
        if (isPlainObject(params.trigger_config) || params.trigger_config === null) {
          patch.trigger_config = params.trigger_config;
        }
        if (typeof params.cooldown_seconds === "number") patch.cooldown_seconds = params.cooldown_seconds;
        const job = rt.cron.update(id, patch);
        if (!job) throw new RpcError(-32004, `Automation not found: ${id}`);
        return { job };
      }
      case "cron.runs":
      case "automation.runs": {
        const id = requireString(params.id, "id");
        const limit = typeof params.limit === "number" ? params.limit : undefined;
        return { runs: rt.cron.listRuns(id, limit) };
      }
      case "cron.run":
      case "automation.run": {
        const id = requireString(params.id, "id");
        const res = await rt.cron.runNow(id);
        return { session_id: res.sessionId ?? "", skipped: Boolean(res.skipped), reply: res.reply ?? "" };
      }
      case "cron.delete":
      case "automation.delete": {
        const id = requireString(params.id, "id");
        const ok = rt.cron.delete(id);
        if (!ok) throw new RpcError(-32004, `Automation not found: ${id}`);
        return { ok: true };
      }

      // Skills & Memory
      case "skill.list":
        return rt.listSkills();
      case "skill.toggle": {
        const name = requireString(params.name, "name");
        const enabled = Boolean(params.enabled);
        return rt.toggleSkill(name, enabled);
      }
      case "skill.catalog": {
        const query = asOptionalString(params.query);
        const force = Boolean(params.force);
        return rt.catalogSkills({ query, force });
      }
      case "skill.install": {
        const identifier = requireString(params.identifier, "identifier");
        return rt.installSkill(identifier);
      }
      case "skill.uninstall": {
        const name = requireString(params.name, "name");
        return rt.uninstallSkill(name);
      }
      case "memory.search": {
        const query = typeof params.query === "string" ? params.query : "";
        const category = asOptionalString(params.category);
        const limit = typeof params.limit === "number" ? params.limit : undefined;
        return { memories: rt.searchMemories(query, category, limit) };
      }
      case "memory.consolidate":
        return await rt.consolidateMemories();

      case "goal.command":
        return { board: rt.goals.command(requireString(params.project_id, "project_id"), params) };
      case "project.list": {
        const includeArchived = Boolean(params.include_archived);
        const projects = rt.projects.list({ includeArchived }).map((p) => ({ ...p, board: rt.goals.board(p.id) }));
        return { projects };
      }
      case "project.get": {
        const projectId = requireString(params.project_id, "project_id");
        const project = rt.projects.get(projectId);
        if (!project) throw new RpcError(-32004, `Project not found: ${projectId}`);
        return { project: { ...project, board: rt.goals.board(projectId) } };
      }
      case "project.create": {
        const sessionId = asOptionalString(params.session_id);
        let name = asOptionalString(params.name);
        let description = typeof params.description === "string" ? params.description.trim() : "";
        if (sessionId && (!name || !description)) {
          try {
            const detail = await rt.getSession(sessionId);
            const title = detail.session.title;
            if (!name) name = title || "Untitled project";
            if (!description) {
              const snippet = detail.items
                .filter((i) => i.kind === "user" || i.kind === "assistant")
                .slice(0, 4)
                .map((i) => (i.text ?? "").trim())
                .filter(Boolean)
                .join(" ")
                .slice(0, 180);
              description = snippet || title || "";
            }
          } catch {
            // session not found or empty; keep provided/default values
          }
        }
        const status = asOptionalString(params.status) as ProjectStatus | undefined;
        const project = rt.projects.create({
          name: name ?? "Untitled project",
          description,
          status,
          sessionId,
        });
        return { project };
      }
      case "project.update": {
        const projectId = requireString(params.project_id, "project_id");
        const project = rt.projects.update(projectId, {
          name: asOptionalString(params.name),
          description: typeof params.description === "string" ? params.description : undefined,
          status: asOptionalString(params.status) as ProjectStatus | undefined,
          archived: typeof params.archived === "boolean" ? params.archived : undefined,
        });
        if (!project) throw new RpcError(-32004, `Project not found: ${projectId}`);
        rt.goals.tick();
        return { project };
      }
      case "project.delete": {
        const projectId = requireString(params.project_id, "project_id");
        rt.goals.stopProject(projectId);
        return { ok: rt.projects.delete(projectId) };
      }
      case "project.session.add": {
        const projectId = requireString(params.project_id, "project_id");
        const sessionId = requireString(params.session_id, "session_id");
        const project = rt.projects.addSession(projectId, sessionId);
        if (!project) throw new RpcError(-32004, `Project not found: ${projectId}`);
        return { project };
      }
      case "project.session.remove": {
        const projectId = requireString(params.project_id, "project_id");
        const sessionId = requireString(params.session_id, "session_id");
        const project = rt.projects.removeSession(projectId, sessionId);
        if (!project) throw new RpcError(-32004, `Project not found: ${projectId}`);
        return { project };
      }
      case "project.session.create": {
        const projectId = requireString(params.project_id, "project_id");
        const existing = rt.projects.get(projectId);
        if (!existing) throw new RpcError(-32004, `Project not found: ${projectId}`);
        const title = asOptionalString(params.title) ?? `${existing.name} chat`;
        const session = await rt.createSession({ title });
        const project = rt.projects.addSession(projectId, session.id) ?? existing;
        return { session, project };
      }

      default:
        throw new RpcError(-32601, `Method not found: ${method}`);
    }
  }
}

class RpcError extends Error {
  constructor(
    readonly code: number,
    message: string,
  ) {
    super(message);
  }
}

function requireString(value: unknown, field: string): string {
  if (typeof value !== "string" || !value.trim()) {
    throw new RpcError(-32602, `${field} is required`);
  }
  return value.trim();
}

function parseEffort(value: unknown): string | null | undefined {
  return value == null ? value : requireString(value, "effort");
}

function asOptionalString(value: unknown): string | undefined {
  return typeof value === "string" && value.trim() ? value.trim() : undefined;
}

function isModelRef(value: unknown): value is ModelRef {
  return Boolean(
    value &&
      typeof value === "object" &&
      typeof (value as ModelRef).provider === "string" &&
      typeof (value as ModelRef).modelId === "string",
  );
}

function isPlainObject(value: unknown): value is Record<string, unknown> {
  return Boolean(value && typeof value === "object" && !Array.isArray(value));
}
