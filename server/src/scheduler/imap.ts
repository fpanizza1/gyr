import { connect as netConnect, type Socket } from "node:net";
import { connect as tlsConnect } from "node:tls";

const DEFAULT_TIMEOUT_MS = 15_000;
const MAX_FETCH_MESSAGES = 20;

export interface ImapPollOptions {
  host: string;
  port?: number;
  tls?: boolean;
  username: string;
  password: string;
  mailbox?: string;
  lastUid?: number;
  fromFilter?: string;
  subjectFilter?: string;
  timeoutMs?: number;
}

export interface ImapMessageHeader {
  uid: number;
  from: string;
  subject: string;
  date: string;
  snippet?: string;
}

export interface ImapPollResult {
  highestUid: number;
  messages: ImapMessageHeader[];
  isBaseline: boolean;
}

/** Safely quote an IMAP string literal (RFC 3501 quoted-string). */
export function quoteImapString(value: string): string {
  const sanitized = value.replace(/[\r\n]/g, "");
  return `"${sanitized.replace(/\\/g, "\\\\").replace(/"/g, '\\"')}"`;
}

/** Parse numeric UIDs from an IMAP `UID SEARCH` response payload. */
export function parseUidSearchResponse(raw: string): number[] {
  const uids: number[] = [];
  for (const line of raw.split(/\r?\n/)) {
    const match = /^\*\s+SEARCH(?:\s+(.*))?$/i.exec(line.trim());
    if (!match || !match[1]) continue;
    for (const token of match[1].trim().split(/\s+/)) {
      if (/^\d+$/.test(token)) {
        const n = Number(token);
        if (Number.isSafeInteger(n) && n > 0) {
          uids.push(n);
        }
      }
    }
  }
  return uids.sort((a, b) => a - b);
}

/** Parse `UIDNEXT` from an IMAP `SELECT` response payload if present. */
export function parseSelectUidNext(raw: string): number | undefined {
  const match = /\[UIDNEXT\s+(\d+)\]/i.exec(raw);
  if (!match) return undefined;
  const n = Number(match[1]);
  return Number.isSafeInteger(n) && n > 0 ? n : undefined;
}

/** Decode RFC 2047 encoded-word sequences (`=?charset?B|Q?...?=`) in email headers. */
export function decodeMimeHeaderWord(value: string): string {
  if (!value.includes("=?")) return value;
  return value.replace(/=\?([^?]+)\?([bBqQ])\?([^?]*)\?=/g, (_m, charsetRaw: string, enc: string, body: string) => {
    const charset = charsetRaw.toLowerCase();
    try {
      let bytes: Buffer;
      if (enc.toUpperCase() === "B") {
        bytes = Buffer.from(body, "base64");
      } else {
        const qp = body.replace(/_/g, " ");
        const out: number[] = [];
        for (let i = 0; i < qp.length; i++) {
          if (qp[i] === "=" && i + 2 < qp.length && /^[0-9a-fA-F]{2}$/.test(qp.slice(i + 1, i + 3))) {
            out.push(parseInt(qp.slice(i + 1, i + 3), 16));
            i += 2;
          } else {
            out.push(qp.charCodeAt(i));
          }
        }
        bytes = Buffer.from(out);
      }
      if (charset === "utf-8" || charset === "utf8" || charset === "us-ascii" || charset === "ascii") {
        return bytes.toString("utf8");
      }
      return bytes.toString("latin1");
    } catch {
      return _m;
    }
  });
}

function parseHeaderBlock(block: string): { from: string; subject: string; date: string } {
  // Unfold RFC 5322 continuation lines (CRLF + WSP).
  const unfolded = block.replace(/\r?\n[ \t]+/g, " ");
  let from = "";
  let subject = "";
  let date = "";
  for (const line of unfolded.split(/\r?\n/)) {
    const colon = line.indexOf(":");
    if (colon <= 0) continue;
    const key = line.slice(0, colon).trim().toLowerCase();
    const val = decodeMimeHeaderWord(line.slice(colon + 1).trim());
    if (key === "from") from = val;
    else if (key === "subject") subject = val;
    else if (key === "date") date = val;
  }
  return { from, subject, date };
}

function extractLiterals(section: string): Array<{ label: string; value: string }> {
  const literals: Array<{ label: string; value: string }> = [];
  const re = /(BODY\[[^\]]*\](?:<\d+>)?)\s+\{(\d+)\}\r?\n/gi;
  let match: RegExpExecArray | null;
  while ((match = re.exec(section)) !== null) {
    const label = match[1].toUpperCase();
    const len = Number(match[2]);
    const start = match.index + match[0].length;
    const value = section.slice(start, start + len);
    literals.push({ label, value });
    re.lastIndex = Math.max(re.lastIndex, start + len);
  }
  return literals;
}

/**
 * Parse IMAP `UID FETCH` untagged responses into structured message headers/snippets.
 * Handles both RFC 3501 literal blocks (`{N}\r\n...`) and optional `BODY[TEXT]` snippets.
 */
export function parseFetchResponse(raw: string): ImapMessageHeader[] {
  const messages: ImapMessageHeader[] = [];
  // Split at each untagged `* <seq> FETCH (` marker while keeping literal bodies intact.
  const markers: number[] = [];
  let cursor = 0;
  while (cursor < raw.length) {
    const literalSkip = /\{(\d+)\}\r?\n/g;
    literalSkip.lastIndex = cursor;
    const lineStart = raw.indexOf("* ", cursor);
    if (lineStart < 0) break;

    // Ensure lineStart is at start of buffer or preceded by newline, and not inside a literal.
    if (lineStart === 0 || raw[lineStart - 1] === "\n") {
      if (/^\*\s+\d+\s+FETCH\s+\(/i.test(raw.slice(lineStart, lineStart + 64))) {
        markers.push(lineStart);
      }
    }
    const nextLit = literalSkip.exec(raw);
    if (nextLit && nextLit.index >= lineStart && nextLit.index < (raw.indexOf("\n", lineStart) === -1 ? raw.length : raw.indexOf("\n", lineStart))) {
      cursor = nextLit.index + nextLit[0].length + Number(nextLit[1]);
    } else {
      cursor = lineStart + 2;
    }
  }

  for (let i = 0; i < markers.length; i++) {
    const start = markers[i];
    const end = i + 1 < markers.length ? markers[i + 1] : raw.length;
    const chunk = raw.slice(start, end);

    const uidMatch = /\bUID\s+(\d+)\b/i.exec(chunk);
    if (!uidMatch) continue;
    const uid = Number(uidMatch[1]);
    if (!Number.isSafeInteger(uid) || uid <= 0) continue;

    let from = "";
    let subject = "";
    let date = "";
    let snippet: string | undefined;

    for (const lit of extractLiterals(chunk)) {
      if (lit.label.includes("HEADER")) {
        const parsed = parseHeaderBlock(lit.value);
        if (parsed.from) from = parsed.from;
        if (parsed.subject) subject = parsed.subject;
        if (parsed.date) date = parsed.date;
      } else if (lit.label.includes("TEXT")) {
        const cleaned = lit.value.replace(/\s+/g, " ").trim().slice(0, 240);
        if (cleaned) snippet = cleaned;
      }
    }

    messages.push({
      uid,
      from,
      subject,
      date,
      ...(snippet ? { snippet } : {}),
    });
  }

  return messages.sort((a, b) => a.uid - b.uid);
}

/** Filter parsed IMAP messages by case-insensitive `from` and `subject` substrings. */
export function filterImapMessages(
  messages: ImapMessageHeader[],
  filters: { fromFilter?: string; subjectFilter?: string },
): ImapMessageHeader[] {
  const fromNeedle = filters.fromFilter?.trim().toLowerCase() ?? "";
  const subjNeedle = filters.subjectFilter?.trim().toLowerCase() ?? "";
  if (!fromNeedle && !subjNeedle) return messages;
  return messages.filter((m) => {
    if (fromNeedle && !m.from.toLowerCase().includes(fromNeedle)) return false;
    if (subjNeedle && !m.subject.toLowerCase().includes(subjNeedle)) return false;
    return true;
  });
}

class ImapConnection {
  readonly #socket: Socket;
  readonly #timeoutMs: number;
  #buffer = Buffer.alloc(0);
  #tagSeq = 0;
  #closed = false;
  #error: Error | undefined;
  #waiter: (() => void) | undefined;

  constructor(socket: Socket, timeoutMs: number) {
    this.#socket = socket;
    this.#timeoutMs = timeoutMs;
    socket.setTimeout(timeoutMs);

    socket.on("data", (chunk: Buffer | string) => {
      const buf = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk, "utf8");
      this.#buffer = Buffer.concat([this.#buffer, buf]);
      this.#notify();
    });
    socket.on("timeout", () => {
      this.#fail(new Error(`IMAP connection timed out after ${timeoutMs}ms`));
    });
    socket.on("error", (err) => {
      this.#fail(err instanceof Error ? err : new Error(String(err)));
    });
    socket.on("close", () => {
      this.#closed = true;
      this.#notify();
    });
  }

  #notify(): void {
    const fn = this.#waiter;
    if (fn) {
      this.#waiter = undefined;
      fn();
    }
  }

  #fail(err: Error): void {
    if (!this.#error) this.#error = err;
    this.#closed = true;
    this.#socket.destroy();
    this.#notify();
  }

  async #waitForData(deadline: number): Promise<void> {
    if (this.#error) throw this.#error;
    if (this.#closed) throw new Error("IMAP connection closed unexpectedly");
    const remaining = deadline - Date.now();
    if (remaining <= 0) {
      throw new Error(`IMAP operation timed out after ${this.#timeoutMs}ms`);
    }
    await new Promise<void>((resolve, reject) => {
      const timer = setTimeout(() => {
        if (this.#waiter === wake) this.#waiter = undefined;
        reject(new Error(`IMAP operation timed out after ${this.#timeoutMs}ms`));
      }, remaining);
      timer.unref?.();
      const wake = () => {
        clearTimeout(timer);
        resolve();
      };
      this.#waiter = wake;
    });
  }

  async readGreeting(): Promise<string> {
    const deadline = Date.now() + this.#timeoutMs;
    while (true) {
      const nl = this.#buffer.indexOf("\n");
      if (nl >= 0) {
        const line = this.#buffer.subarray(0, nl + 1).toString("utf8");
        this.#buffer = this.#buffer.subarray(nl + 1);
        if (/^\*\s+(NO|BAD|BYE)\b/i.test(line.trim())) {
          throw new Error(`IMAP server rejected connection: ${line.trim()}`);
        }
        return line;
      }
      await this.#waitForData(deadline);
    }
  }

  async command(cmd: string): Promise<{ status: string; raw: string }> {
    const tag = `G${String(++this.#tagSeq).padStart(4, "0")}`;
    const deadline = Date.now() + this.#timeoutMs;
    await new Promise<void>((resolve, reject) => {
      this.#socket.write(`${tag} ${cmd}\r\n`, (err) => {
        if (err) reject(err);
        else resolve();
      });
    });

    const parts: Buffer[] = [];
    while (true) {
      const nl = this.#buffer.indexOf("\n");
      if (nl < 0) {
        await this.#waitForData(deadline);
        continue;
      }

      const lineBuf = this.#buffer.subarray(0, nl + 1);
      const lineStr = lineBuf.toString("utf8");

      // Check for IMAP literal suffix `{N}\r\n` and wait until all N bytes are buffered.
      const litMatch = /\{(\d+)\}\r?\n$/.exec(lineStr);
      if (litMatch) {
        const litLen = Number(litMatch[1]);
        const needed = nl + 1 + litLen;
        if (this.#buffer.length < needed) {
          await this.#waitForData(deadline);
          continue;
        }
        parts.push(this.#buffer.subarray(0, needed));
        this.#buffer = this.#buffer.subarray(needed);
        continue;
      }

      parts.push(lineBuf);
      this.#buffer = this.#buffer.subarray(nl + 1);

      if (lineStr.startsWith(`${tag} `)) {
        const rest = lineStr.slice(tag.length + 1).trim();
        const status = rest.split(/\s+/)[0]?.toUpperCase() ?? "";
        const raw = Buffer.concat(parts).toString("utf8");
        if (status !== "OK") {
          // Never include raw command args (which may hold credentials) in errors.
          throw new Error(`IMAP command failed (${status}): ${rest.slice(0, 200)}`);
        }
        return { status, raw };
      }
    }
  }

  async logout(): Promise<void> {
    if (this.#closed) return;
    try {
      await this.command("LOGOUT");
    } catch {
      // Ignore logout errors during cleanup.
    } finally {
      this.#closed = true;
      this.#socket.end();
      this.#socket.destroy();
    }
  }
}

async function openImapSocket(host: string, port: number, useTls: boolean, timeoutMs: number): Promise<Socket> {
  return new Promise<Socket>((resolve, reject) => {
    let settled = false;
    const done = (err?: Error, sock?: Socket) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      if (err) reject(err);
      else resolve(sock!);
    };

    const timer = setTimeout(() => {
      socket.destroy();
      done(new Error(`IMAP connect timed out after ${timeoutMs}ms`));
    }, timeoutMs);
    timer.unref?.();

    const socket = useTls
      ? tlsConnect({ host, port, servername: host })
      : netConnect({ host, port });

    socket.once(useTls ? "secureConnect" : "connect", () => done(undefined, socket));
    socket.once("error", (err) => done(err instanceof Error ? err : new Error(String(err))));
  });
}

/**
 * Lightweight zero-dependency IMAP poller over TLS/TCP.
 * - On first run (`lastUid === undefined`), baselines to the mailbox's highest UID without returning old mail.
 * - On subsequent runs, searches `UID <lastUid+1>:*`, fetches headers/snippets for unseen UIDs, and applies filters.
 */
export async function pollImap(opts: ImapPollOptions): Promise<ImapPollResult> {
  const useTls = opts.tls ?? true;
  const port = opts.port ?? (useTls ? 993 : 143);
  const mailbox = opts.mailbox?.trim() || "INBOX";
  const timeoutMs = opts.timeoutMs ?? DEFAULT_TIMEOUT_MS;

  const socket = await openImapSocket(opts.host, port, useTls, timeoutMs);
  const conn = new ImapConnection(socket, timeoutMs);

  try {
    await conn.readGreeting();
    await conn.command(`LOGIN ${quoteImapString(opts.username)} ${quoteImapString(opts.password)}`);
    const selectRes = await conn.command(`SELECT ${quoteImapString(mailbox)}`);
    const uidNext = parseSelectUidNext(selectRes.raw);

    const isBaseline = opts.lastUid === undefined;
    if (isBaseline) {
      const searchRes = await conn.command("UID SEARCH ALL");
      const uids = parseUidSearchResponse(searchRes.raw);
      const maxUid = uids.length > 0 ? uids[uids.length - 1] : 0;
      const highestUid = Math.max(maxUid, uidNext ? uidNext - 1 : 0);
      return { highestUid, messages: [], isBaseline: true };
    }

    const lastUid = opts.lastUid!;
    const searchCmd = lastUid > 0 ? `UID SEARCH UID ${lastUid + 1}:*` : "UID SEARCH ALL";
    const searchRes = await conn.command(searchCmd);
    const uids = parseUidSearchResponse(searchRes.raw).filter((u) => u > lastUid);
    if (uids.length === 0) {
      return { highestUid: lastUid, messages: [], isBaseline: false };
    }

    const highestUid = Math.max(lastUid, uids[uids.length - 1]);
    const fetchUids = uids.slice(-MAX_FETCH_MESSAGES);
    const fetchRes = await conn.command(
      `UID FETCH ${fetchUids.join(",")} (UID BODY.PEEK[HEADER.FIELDS (FROM SUBJECT DATE)])`,
    );
    const parsed = parseFetchResponse(fetchRes.raw);
    const filtered = filterImapMessages(parsed, {
      fromFilter: opts.fromFilter,
      subjectFilter: opts.subjectFilter,
    });

    return { highestUid, messages: filtered, isBaseline: false };
  } finally {
    await conn.logout();
  }
}
