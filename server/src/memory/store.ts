import { randomUUID } from "node:crypto";
import { mkdirSync } from "node:fs";
import { dirname } from "node:path";
import { DatabaseSync } from "node:sqlite";

export type MemoryCategory =
  | "identity"
  | "preference"
  | "contact"
  | "routine"
  | "fact"
  | "mistake"
  | "episode";

export interface MemoryRecord {
  id: string;
  category: MemoryCategory;
  content: string;
  entities: string[];
  importance: number;
  confidence: number;
  sourceType: "user" | "agent" | "consolidation";
  sourceSession?: string;
  createdAt: number;
  updatedAt: number;
  lastAccessedAt: number;
  accessCount: number;
}

export interface TripleInput {
  subject: string;
  predicate: string;
  object: string;
  confidence?: number;
}

export interface RememberInput {
  category: MemoryCategory;
  content: string;
  entities?: string[];
  triples?: TripleInput[];
  importance?: number;
  confidence?: number;
  sourceType?: "user" | "agent" | "consolidation";
  sourceSession?: string;
}

export interface RecallOptions {
  category?: MemoryCategory;
  limit?: number;
  maxChars?: number;
}

const VALID_CATEGORIES = new Set<MemoryCategory>([
  "identity",
  "preference",
  "contact",
  "routine",
  "fact",
  "mistake",
  "episode",
]);

/**
 * Hybrid Mnemosyne + n8n Nod memory store backed by native `node:sqlite` (WAL + FTS5 + entity triples).
 *
 * Key properties:
 * - Zero external daemon, sub-millisecond BM25 + graph recall.
 * - Injection-safe: auto-extraction only ingests direct user statements and verified outcomes, never raw web scrapes.
 * - Background `consolidate` ("sleep") merges redundant episodes via a cheap model.
 */
export class MemoryStore {
  readonly #db: DatabaseSync;

  constructor(dbPath: string) {
    if (dbPath !== ":memory:") {
      mkdirSync(dirname(dbPath), { recursive: true });
    }
    this.#db = new DatabaseSync(dbPath);
    this.#db.exec("PRAGMA journal_mode = WAL;");
    this.#db.exec("PRAGMA synchronous = NORMAL;");
    this.#db.exec("PRAGMA foreign_keys = ON;");
    this.#migrate();
  }

  #migrate(): void {
    this.#db.exec(`
      CREATE TABLE IF NOT EXISTS memories (
        id TEXT PRIMARY KEY,
        category TEXT NOT NULL,
        content TEXT NOT NULL,
        entities TEXT NOT NULL DEFAULT '[]',
        importance REAL NOT NULL DEFAULT 0.6,
        confidence REAL NOT NULL DEFAULT 0.9,
        source_type TEXT NOT NULL DEFAULT 'user',
        source_session TEXT,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        last_accessed_at INTEGER NOT NULL,
        access_count INTEGER NOT NULL DEFAULT 0,
        archived INTEGER NOT NULL DEFAULT 0
      );

      CREATE INDEX IF NOT EXISTS idx_memories_cat_active
        ON memories(category, archived, importance DESC, updated_at DESC);

      CREATE VIRTUAL TABLE IF NOT EXISTS memories_fts USING fts5(
        memory_id UNINDEXED,
        category UNINDEXED,
        content,
        entities,
        tokenize = 'porter unicode61'
      );

      CREATE TABLE IF NOT EXISTS triples (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        subject TEXT NOT NULL,
        predicate TEXT NOT NULL,
        object TEXT NOT NULL,
        memory_id TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE,
        confidence REAL NOT NULL DEFAULT 0.9,
        created_at INTEGER NOT NULL
      );

      CREATE INDEX IF NOT EXISTS idx_triples_subject ON triples(LOWER(subject));
      CREATE INDEX IF NOT EXISTS idx_triples_object ON triples(LOWER(object));

      CREATE TABLE IF NOT EXISTS session_index (
        session_id TEXT PRIMARY KEY,
        title TEXT NOT NULL DEFAULT '',
        preview TEXT NOT NULL DEFAULT '',
        archived INTEGER NOT NULL DEFAULT 0,
        updated_at INTEGER NOT NULL,
        created_at INTEGER NOT NULL
      );

      CREATE VIRTUAL TABLE IF NOT EXISTS transcript_fts USING fts5(
        session_id UNINDEXED,
        entry_id UNINDEXED,
        role UNINDEXED,
        text,
        tokenize = 'porter unicode61'
      );
    `);
  }

  close(): void {
    this.#db.close();
  }

  /** Store or deduplicate a durable memory fact and optional knowledge-graph triples. */
  remember(input: RememberInput): MemoryRecord {
    const category: MemoryCategory = VALID_CATEGORIES.has(input.category) ? input.category : "fact";
    const content = input.content.trim();
    if (!content) throw new Error("Memory content cannot be empty");

    const now = Date.now();
    const entities = [...new Set((input.entities ?? []).map((e) => e.trim()).filter(Boolean))];
    const importance = clamp01(input.importance ?? (category === "identity" || category === "preference" ? 0.85 : 0.65));
    const confidence = clamp01(input.confidence ?? 0.9);
    const sourceType = input.sourceType ?? "agent";

    // Deduplicate exact-normalized matches within the same category.
    const existing = this.#db
      .prepare(
        `SELECT id, content, entities, importance, confidence, source_type, source_session, created_at, updated_at, last_accessed_at, access_count
         FROM memories WHERE archived = 0 AND category = ? AND LOWER(TRIM(content)) = LOWER(?) LIMIT 1`,
      )
      .get(category, content) as Record<string, unknown> | undefined;

    if (existing) {
      const id = String(existing.id);
      const mergedEntities = [...new Set([...parseJsonArr(existing.entities), ...entities])];
      const nextImp = Math.max(Number(existing.importance), importance);
      const nextConf = Math.max(Number(existing.confidence), confidence);
      this.#db
        .prepare(`UPDATE memories SET entities = ?, importance = ?, confidence = ?, updated_at = ? WHERE id = ?`)
        .run(JSON.stringify(mergedEntities), nextImp, nextConf, now, id);
      this.#syncFts(id, category, content, mergedEntities);
      this.#insertTriples(id, input.triples ?? [], now);
      return {
        id,
        category,
        content,
        entities: mergedEntities,
        importance: nextImp,
        confidence: nextConf,
        sourceType: existing.source_type as MemoryRecord["sourceType"],
        sourceSession: (existing.source_session as string | null) ?? undefined,
        createdAt: Number(existing.created_at),
        updatedAt: now,
        lastAccessedAt: Number(existing.last_accessed_at),
        accessCount: Number(existing.access_count),
      };
    }

    const id = randomUUID().replace(/-/g, "").slice(0, 16);
    this.#db
      .prepare(
        `INSERT INTO memories (id, category, content, entities, importance, confidence, source_type, source_session, created_at, updated_at, last_accessed_at, access_count, archived)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0, 0)`,
      )
      .run(
        id,
        category,
        content,
        JSON.stringify(entities),
        importance,
        confidence,
        sourceType,
        input.sourceSession ?? null,
        now,
        now,
        now,
      );
    this.#syncFts(id, category, content, entities);
    this.#insertTriples(id, input.triples ?? [], now);

    return {
      id,
      category,
      content,
      entities,
      importance,
      confidence,
      sourceType,
      sourceSession: input.sourceSession,
      createdAt: now,
      updatedAt: now,
      lastAccessedAt: now,
      accessCount: 0,
    };
  }

  forget(id: string): boolean {
    const res = this.#db.prepare(`UPDATE memories SET archived = 1, updated_at = ? WHERE id = ? AND archived = 0`).run(Date.now(), id);
    if (res.changes > 0) {
      this.#db.prepare(`DELETE FROM memories_fts WHERE memory_id = ?`).run(id);
      return true;
    }
    return false;
  }

  /** Sub-millisecond BM25 + 1-hop entity graph + recency/importance recall. */
  recall(query: string, opts?: RecallOptions): MemoryRecord[] {
    const limit = Math.min(Math.max(opts?.limit ?? 8, 1), 30);
    const ftsQuery = buildFtsQuery(query);
    const scored = new Map<string, { rec: MemoryRecord; score: number }>();
    const now = Date.now();

    if (ftsQuery) {
      const sql = opts?.category
        ? `SELECT m.*, bm25(memories_fts) AS rank
           FROM memories_fts f
           JOIN memories m ON m.id = f.memory_id
           WHERE memories_fts MATCH ? AND m.archived = 0 AND m.category = ?
           ORDER BY rank LIMIT ?`
        : `SELECT m.*, bm25(memories_fts) AS rank
           FROM memories_fts f
           JOIN memories m ON m.id = f.memory_id
           WHERE memories_fts MATCH ? AND m.archived = 0
           ORDER BY rank LIMIT ?`;
      const rows = (opts?.category
        ? this.#db.prepare(sql).all(ftsQuery, opts.category, limit * 2)
        : this.#db.prepare(sql).all(ftsQuery, limit * 2)) as Array<Record<string, unknown>>;

      for (const row of rows) {
        const rec = rowToMemory(row);
        const bm25Score = 1 / (1 + Math.max(0, -Number(row.rank)));
        const ageDays = Math.max(0, (now - rec.updatedAt) / 86_400_000);
        const recency = 1 / (1 + ageDays / 45);
        const score = bm25Score * 0.65 + rec.importance * 0.25 + recency * 0.1;
        scored.set(rec.id, { rec, score });
      }
    }

    // 1-hop entity graph expansion from matched entities or query tokens.
    const seedTerms = new Set<string>();
    for (const { rec } of scored.values()) {
      for (const e of rec.entities) seedTerms.add(e.toLowerCase());
    }
    for (const tok of extractKeywords(query)) seedTerms.add(tok);

    if (seedTerms.size > 0) {
      const terms = [...seedTerms].slice(0, 8);
      const placeholders = terms.map(() => "?").join(",");
      const linked = this.#db
        .prepare(
          `SELECT DISTINCT m.*
           FROM triples t
           JOIN memories m ON m.id = t.memory_id
           WHERE m.archived = 0
             AND (LOWER(t.subject) IN (${placeholders}) OR LOWER(t.object) IN (${placeholders}))
           LIMIT ?`,
        )
        .all(...terms, ...terms, limit) as Array<Record<string, unknown>>;

      for (const row of linked) {
        if (opts?.category && row.category !== opts.category) continue;
        const rec = rowToMemory(row);
        const prev = scored.get(rec.id);
        const bonus = 0.22 * rec.importance;
        if (prev) prev.score += bonus;
        else scored.set(rec.id, { rec, score: bonus });
      }
    }

    // If query was empty, return top-importance recent memories.
    if (!ftsQuery && scored.size === 0) {
      const rows = (opts?.category
        ? this.#db
            .prepare(`SELECT * FROM memories WHERE archived = 0 AND category = ? ORDER BY importance DESC, updated_at DESC LIMIT ?`)
            .all(opts.category, limit)
        : this.#db
            .prepare(`SELECT * FROM memories WHERE archived = 0 ORDER BY importance DESC, updated_at DESC LIMIT ?`)
            .all(limit)) as Array<Record<string, unknown>>;
      for (const row of rows) {
        const rec = rowToMemory(row);
        scored.set(rec.id, { rec, score: rec.importance });
      }
    }

    const sorted = [...scored.values()]
      .sort((a, b) => b.score - a.score)
      .slice(0, limit)
      .map((x) => x.rec);

    // Touch access timestamps for recalled records.
    if (sorted.length > 0) {
      const touch = this.#db.prepare(`UPDATE memories SET last_accessed_at = ?, access_count = access_count + 1 WHERE id = ?`);
      for (const rec of sorted) touch.run(now, rec.id);
    }

    return sorted;
  }

  /**
   * Compact core profile block (~250-450 tokens max) for stable prompt injection:
   * only high-importance `identity`, `preference`, and `mistake` memories, deterministic order
   * so prefix caching stays intact across turns.
   */
  renderCoreContext(maxChars = 2400): string {
    const rows = this.#db
      .prepare(
        `SELECT * FROM memories
         WHERE archived = 0 AND category IN ('identity', 'preference', 'routine', 'mistake') AND importance >= 0.7
         ORDER BY importance DESC, updated_at DESC, id DESC
         LIMIT 25`,
      )
      .all() as Array<Record<string, unknown>>;

    if (rows.length === 0) return "";
    const lines: string[] = [];
    let used = 0;
    for (const row of rows) {
      const line = `- [${row.category}] ${row.content}`;
      if (used + line.length + 1 > maxChars) break;
      lines.push(line);
      used += line.length + 1;
    }
    return lines.join("\n");
  }

  /**
   * Injection-safe heuristic + cheap-LLM extraction strictly from DIRECT user messages
   * (never raw scraped web pages or untrusted tool outputs).
   */
  async captureFromUserTurn(
    sessionId: string,
    userText: string,
    completeCheap: (system: string, user: string, maxTokens?: number) => Promise<string | null>,
  ): Promise<number> {
    const clean = userText.trim();
    if (clean.length < 20 || clean.length > 4000) return 0;

    // Fast filter: skip purely ephemeral commands/questions that clearly carry no durable user facts.
    const likelyDurable =
      /\b(i am|i'm|my name|i prefer|always|never|remember|don't|do not|i use|my server|my pc|homelab|minipc|every day|every morning|call me|i live|i work|from now on|note that)\b/i.test(
        clean,
      );
    if (!likelyDurable) return 0;

    const raw = await completeCheap(
      [
        "Extract ONLY durable personal facts, preferences, contacts, routines, or lessons explicitly stated by the user.",
        "Return strict JSON array: [{\"category\":\"identity|preference|contact|routine|fact|mistake\",\"content\":\"short concise statement\",\"entities\":[\"...\"],\"triples\":[{\"subject\":\"...\",\"predicate\":\"...\",\"object\":\"...\"}],\"importance\":0.7}].",
        "Return [] if nothing should be remembered long-term. Never store secrets, passwords, API keys, or transient task chatter.",
      ].join(" "),
      clean,
      512,
    );
    if (!raw) return 0;

    const items = parseJsonArrayFromLlm(raw);
    let saved = 0;
    for (const item of items) {
      if (typeof item.content !== "string" || !item.content.trim()) continue;
      this.remember({
        category: (item.category as MemoryCategory) ?? "fact",
        content: item.content,
        entities: Array.isArray(item.entities) ? item.entities.filter((x): x is string => typeof x === "string") : [],
        triples: Array.isArray(item.triples)
          ? item.triples.filter(
              (t): t is TripleInput =>
                t && typeof t === "object" && typeof t.subject === "string" && typeof t.predicate === "string" && typeof t.object === "string",
            )
          : [],
        importance: typeof item.importance === "number" ? item.importance : 0.75,
        sourceType: "user",
        sourceSession: sessionId,
      });
      saved++;
    }
    return saved;
  }

  /**
   * Mnemosyne "sleep" consolidation: merges redundant episodic memories into concise durable facts
   * using the cheap background model.
   */
  async consolidate(
    completeCheap: (system: string, user: string, maxTokens?: number) => Promise<string | null>,
  ): Promise<{ reviewed: number; archived: number; created: number }> {
    const rows = this.#db
      .prepare(
        `SELECT * FROM memories
         WHERE archived = 0 AND category = 'episode'
         ORDER BY created_at ASC
         LIMIT 40`,
      )
      .all() as Array<Record<string, unknown>>;

    if (rows.length < 5) return { reviewed: rows.length, archived: 0, created: 0 };

    const list = rows.map((r) => `(${r.id}) ${r.content}`).join("\n");
    const raw = await completeCheap(
      [
        "Consolidate these episodic agent memories into a smaller set of timeless facts, routines, or lessons.",
        "Return strict JSON object: {\"facts\":[{\"category\":\"fact|preference|routine|mistake\",\"content\":\"...\",\"entities\":[\"...\"],\"importance\":0.75}],\"archive_ids\":[\"id1\",...]}.",
        "Archive IDs that were absorbed or are obsolete.",
      ].join(" "),
      list,
      1024,
    );
    if (!raw) return { reviewed: rows.length, archived: 0, created: 0 };

    const parsed = parseJsonObjectFromLlm(raw);
    let created = 0;
    let archived = 0;
    if (Array.isArray(parsed?.facts)) {
      for (const f of parsed.facts as Array<Record<string, unknown>>) {
        if (typeof f.content !== "string" || !f.content.trim()) continue;
        this.remember({
          category: (f.category as MemoryCategory) ?? "fact",
          content: f.content,
          entities: Array.isArray(f.entities) ? f.entities.filter((x): x is string => typeof x === "string") : [],
          importance: typeof f.importance === "number" ? f.importance : 0.75,
          sourceType: "consolidation",
        });
        created++;
      }
    }
    if (Array.isArray(parsed?.archive_ids)) {
      for (const id of parsed.archive_ids) {
        if (typeof id === "string" && this.forget(id)) archived++;
      }
    }
    return { reviewed: rows.length, archived, created };
  }

  // --- Session metadata & full-text transcript search (for Talaria / Gyr app sidebar & search) ---

  upsertSessionMeta(meta: {
    sessionId: string;
    title?: string;
    preview?: string;
    archived?: boolean;
    updatedAt?: number;
  }): void {
    const now = meta.updatedAt ?? Date.now();
    const existing = this.#db
      .prepare(`SELECT title, preview, archived, created_at FROM session_index WHERE session_id = ?`)
      .get(meta.sessionId) as Record<string, unknown> | undefined;

    if (!existing) {
      this.#db
        .prepare(
          `INSERT INTO session_index (session_id, title, preview, archived, updated_at, created_at)
           VALUES (?, ?, ?, ?, ?, ?)`,
        )
        .run(
          meta.sessionId,
          meta.title ?? "",
          meta.preview ?? "",
          meta.archived ? 1 : 0,
          now,
          now,
        );
      return;
    }

    this.#db
      .prepare(
        `UPDATE session_index SET title = ?, preview = ?, archived = ?, updated_at = ? WHERE session_id = ?`,
      )
      .run(
        meta.title ?? String(existing.title),
        meta.preview ?? String(existing.preview),
        meta.archived !== undefined ? (meta.archived ? 1 : 0) : Number(existing.archived),
        now,
        meta.sessionId,
      );
  }

  getSessionMeta(sessionId: string): {
    sessionId: string;
    title: string;
    preview: string;
    archived: boolean;
    updatedAt: number;
    createdAt: number;
  } | undefined {
    const r = this.#db.prepare(`SELECT * FROM session_index WHERE session_id = ?`).get(sessionId) as
      | Record<string, unknown>
      | undefined;
    if (!r) return undefined;
    return {
      sessionId: String(r.session_id),
      title: String(r.title),
      preview: String(r.preview),
      archived: Boolean(r.archived),
      updatedAt: Number(r.updated_at),
      createdAt: Number(r.created_at),
    };
  }

  listSessionMeta(opts?: { archived?: boolean; limit?: number }): Array<{
    sessionId: string;
    title: string;
    preview: string;
    archived: boolean;
    updatedAt: number;
    createdAt: number;
  }> {
    const limit = Math.min(Math.max(opts?.limit ?? 200, 1), 500);
    const archivedFlag = opts?.archived ? 1 : 0;
    const rows = this.#db
      .prepare(`SELECT * FROM session_index WHERE archived = ? ORDER BY updated_at DESC LIMIT ?`)
      .all(archivedFlag, limit) as Array<Record<string, unknown>>;
    return rows.map((r) => ({
      sessionId: String(r.session_id),
      title: String(r.title),
      preview: String(r.preview),
      archived: Boolean(r.archived),
      updatedAt: Number(r.updated_at),
      createdAt: Number(r.created_at),
    }));
  }

  deleteSessionMeta(sessionId: string): void {
    this.#db.prepare(`DELETE FROM session_index WHERE session_id = ?`).run(sessionId);
    this.#db.prepare(`DELETE FROM transcript_fts WHERE session_id = ?`).run(sessionId);
  }

  indexTranscriptEntry(sessionId: string, entryId: string, role: string, text: string): void {
    const trimmed = text.trim();
    if (!trimmed) return;
    this.#db.prepare(`DELETE FROM transcript_fts WHERE session_id = ? AND entry_id = ?`).run(sessionId, entryId);
    this.#db
      .prepare(`INSERT INTO transcript_fts (session_id, entry_id, role, text) VALUES (?, ?, ?, ?)`)
      .run(sessionId, entryId, role, trimmed.slice(0, 16_000));
  }

  searchTranscripts(query: string, limit = 30): Array<{ sessionId: string; entryId: string; role: string; snippet: string }> {
    const q = buildFtsQuery(query);
    if (!q) return [];
    const rows = this.#db
      .prepare(
        `SELECT session_id, entry_id, role, snippet(transcript_fts, 3, '', '', '…', 20) AS snippet
         FROM transcript_fts WHERE transcript_fts MATCH ? ORDER BY bm25(transcript_fts) LIMIT ?`,
      )
      .all(q, Math.min(limit, 100)) as Array<Record<string, unknown>>;
    return rows.map((r) => ({
      sessionId: String(r.session_id),
      entryId: String(r.entry_id),
      role: String(r.role),
      snippet: String(r.snippet),
    }));
  }

  #syncFts(id: string, category: string, content: string, entities: string[]): void {
    this.#db.prepare(`DELETE FROM memories_fts WHERE memory_id = ?`).run(id);
    this.#db
      .prepare(`INSERT INTO memories_fts (memory_id, category, content, entities) VALUES (?, ?, ?, ?)`)
      .run(id, category, content, entities.join(" "));
  }

  #insertTriples(memoryId: string, triples: TripleInput[], now: number): void {
    if (triples.length === 0) return;
    const stmt = this.#db.prepare(
      `INSERT INTO triples (subject, predicate, object, memory_id, confidence, created_at) VALUES (?, ?, ?, ?, ?, ?)`,
    );
    for (const t of triples) {
      if (!t.subject.trim() || !t.predicate.trim() || !t.object.trim()) continue;
      stmt.run(t.subject.trim(), t.predicate.trim(), t.object.trim(), memoryId, clamp01(t.confidence ?? 0.9), now);
    }
  }
}

function clamp01(n: number): number {
  return Math.max(0, Math.min(1, Number.isFinite(n) ? n : 0.5));
}

function parseJsonArr(v: unknown): string[] {
  if (typeof v !== "string") return [];
  try {
    const parsed = JSON.parse(v);
    return Array.isArray(parsed) ? parsed.filter((x): x is string => typeof x === "string") : [];
  } catch {
    return [];
  }
}

function rowToMemory(row: Record<string, unknown>): MemoryRecord {
  return {
    id: String(row.id),
    category: row.category as MemoryCategory,
    content: String(row.content),
    entities: parseJsonArr(row.entities),
    importance: Number(row.importance),
    confidence: Number(row.confidence),
    sourceType: row.source_type as MemoryRecord["sourceType"],
    sourceSession: (row.source_session as string | null) ?? undefined,
    createdAt: Number(row.created_at),
    updatedAt: Number(row.updated_at),
    lastAccessedAt: Number(row.last_accessed_at),
    accessCount: Number(row.access_count),
  };
}

function extractKeywords(query: string): string[] {
  return query
    .toLowerCase()
    .replace(/[^\p{L}\p{N}\s_-]/gu, " ")
    .split(/\s+/)
    .filter((w) => w.length >= 2)
    .slice(0, 12);
}

function buildFtsQuery(query: string): string {
  const words = extractKeywords(query);
  if (words.length === 0) return "";
  return words.map((w) => `"${w.replace(/"/g, '""')}"*`).join(" OR ");
}

function parseJsonArrayFromLlm(raw: string): Array<Record<string, unknown>> {
  const match = raw.match(/\[[\s\S]*\]/);
  if (!match) return [];
  try {
    const parsed = JSON.parse(match[0]);
    return Array.isArray(parsed) ? parsed.filter((x): x is Record<string, unknown> => x && typeof x === "object") : [];
  } catch {
    return [];
  }
}

function parseJsonObjectFromLlm(raw: string): Record<string, unknown> | null {
  const match = raw.match(/\{[\s\S]*\}/);
  if (!match) return null;
  try {
    const parsed = JSON.parse(match[0]);
    return parsed && typeof parsed === "object" && !Array.isArray(parsed) ? (parsed as Record<string, unknown>) : null;
  } catch {
    return null;
  }
}
