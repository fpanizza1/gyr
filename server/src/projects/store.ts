import { randomUUID } from "node:crypto";
import type { Board } from "./goals.js";
import { mkdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import type { ProjectRecord, ProjectStatus } from "../types.js";

const VALID_STATUSES: ReadonlySet<ProjectStatus> = new Set([
  "active",
  "paused",
  "completed",
  "archived",
]);

function normalizeStatus(raw: unknown): ProjectStatus {
  const s = typeof raw === "string" ? raw.trim().toLowerCase() : "";
  return VALID_STATUSES.has(s as ProjectStatus) ? (s as ProjectStatus) : "active";
}

function slugify(name: string): string {
  const base = name
    .toLowerCase()
    .normalize("NFKD")
    .replace(/[\u0300-\u036f]/g, "")
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 60);
  return base || "project";
}

interface ProjectRow {
  id: string;
  slug: string;
  name: string;
  description: string;
  status: string;
  folder: string;
  archived: number;
  created_at: number;
  updated_at: number;
}

export interface CreateProjectInput {
  name: string;
  description?: string;
  status?: ProjectStatus;
  sessionId?: string;
}

export interface UpdateProjectInput {
  name?: string;
  description?: string;
  status?: ProjectStatus;
  archived?: boolean;
}

export class ProjectStore {
  readonly #db: DatabaseSync;
  readonly #projectsDir: string;

  constructor(dbPath: string, projectsDir: string) {
    mkdirSync(dirname(dbPath), { recursive: true });
    mkdirSync(projectsDir, { recursive: true });
    this.#projectsDir = projectsDir;
    this.#db = new DatabaseSync(dbPath);
    this.#db.exec("PRAGMA journal_mode = WAL;");
    this.#db.exec("PRAGMA foreign_keys = ON;");
    this.#init();
  }

  #init(): void {
    this.#db.exec(`
      CREATE TABLE IF NOT EXISTS projects (
        id TEXT PRIMARY KEY,
        slug TEXT NOT NULL UNIQUE,
        name TEXT NOT NULL,
        description TEXT NOT NULL DEFAULT '',
        status TEXT NOT NULL DEFAULT 'active',
        folder TEXT NOT NULL,
        archived INTEGER NOT NULL DEFAULT 0,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
      );

      CREATE TABLE IF NOT EXISTS goal_boards (
        project_id TEXT PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
        data TEXT NOT NULL
      );

      CREATE TABLE IF NOT EXISTS project_sessions (
        project_id TEXT NOT NULL,
        session_id TEXT NOT NULL,
        added_at INTEGER NOT NULL,
        PRIMARY KEY (project_id, session_id),
        FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE CASCADE
      );

      CREATE INDEX IF NOT EXISTS idx_project_sessions_session
        ON project_sessions(session_id);
    `);
  }

  #uniqueSlug(name: string): string {
    const base = slugify(name);
    let candidate = base;
    let i = 2;
    const stmt = this.#db.prepare("SELECT 1 FROM projects WHERE slug = ?");
    while (stmt.get(candidate)) {
      candidate = `${base}-${i}`;
      i += 1;
    }
    return candidate;
  }

  #sessionIdsFor(projectId: string): string[] {
    const rows = this.#db
      .prepare("SELECT session_id FROM project_sessions WHERE project_id = ? ORDER BY added_at DESC")
      .all(projectId) as Array<{ session_id: string }>;
    return rows.map((r) => r.session_id);
  }

  #toRecord(row: ProjectRow): ProjectRecord {
    return {
      id: row.id,
      slug: row.slug,
      name: row.name,
      description: row.description,
      status: normalizeStatus(row.status),
      folder: row.folder,
      archived: row.archived !== 0,
      session_ids: this.#sessionIdsFor(row.id),
      created_at: row.created_at,
      updated_at: row.updated_at,
    };
  }

  get projectsDir(): string {
    return this.#projectsDir;
  }

  list(options?: { includeArchived?: boolean }): ProjectRecord[] {
    const includeArchived = Boolean(options?.includeArchived);
    const rows = (
      includeArchived
        ? this.#db.prepare("SELECT * FROM projects ORDER BY updated_at DESC").all()
        : this.#db.prepare("SELECT * FROM projects WHERE archived = 0 ORDER BY updated_at DESC").all()
    ) as unknown as ProjectRow[];
    return rows.map((r) => this.#toRecord(r));
  }

  get(projectId: string): ProjectRecord | undefined {
    const row = this.#db
      .prepare("SELECT * FROM projects WHERE id = ?")
      .get(projectId) as unknown as ProjectRow | undefined;
    return row ? this.#toRecord(row) : undefined;
  }

  findBySession(sessionId: string): ProjectRecord[] {
    const rows = this.#db
      .prepare(
        `SELECT p.* FROM projects p
         INNER JOIN project_sessions ps ON ps.project_id = p.id
         WHERE ps.session_id = ?
         ORDER BY p.updated_at DESC`,
      )
      .all(sessionId) as unknown as ProjectRow[];
    return rows.map((r) => this.#toRecord(r));
  }

  create(input: CreateProjectInput): ProjectRecord {
    const name = input.name.trim() || "Untitled project";
    const id = `proj_${randomUUID().slice(0, 12)}`;
    const slug = this.#uniqueSlug(name);
    const folder = join(this.#projectsDir, slug);
    mkdirSync(folder, { recursive: true });

    const now = Date.now();
    const status = normalizeStatus(input.status);
    const archived = status === "archived" ? 1 : 0;
    const description = (input.description ?? "").trim();

    this.#db
      .prepare(
        `INSERT INTO projects (id, slug, name, description, status, folder, archived, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)`,
      )
      .run(id, slug, name, description, status, folder, archived, now, now);

    if (input.sessionId) {
      this.#db
        .prepare(
          `INSERT OR IGNORE INTO project_sessions (project_id, session_id, added_at)
           VALUES (?, ?, ?)`,
        )
        .run(id, input.sessionId, now);
    }

    return this.get(id)!;
  }

  update(projectId: string, patch: UpdateProjectInput): ProjectRecord | undefined {
    const existing = this.get(projectId);
    if (!existing) return undefined;

    const name = patch.name !== undefined ? patch.name.trim() || existing.name : existing.name;
    const description =
      patch.description !== undefined ? patch.description.trim() : existing.description;
    let status = patch.status !== undefined ? normalizeStatus(patch.status) : existing.status;
    let archived = patch.archived !== undefined ? patch.archived : existing.archived;

    if (patch.archived === true && patch.status === undefined) {
      archived = true;
    } else if (patch.archived === false && status === "archived" && patch.status === undefined) {
      status = "active";
    } else if (patch.status === "archived" && patch.archived === undefined) {
      archived = true;
    }

    const now = Date.now();
    this.#db
      .prepare(
        `UPDATE projects
         SET name = ?, description = ?, status = ?, archived = ?, updated_at = ?
         WHERE id = ?`,
      )
      .run(name, description, status, archived ? 1 : 0, now, projectId);

    return this.get(projectId);
  }

  delete(projectId: string): boolean {
    const res = this.#db.prepare("DELETE FROM projects WHERE id = ?").run(projectId);
    return Number(res.changes ?? 0) > 0;
  }

  addSession(projectId: string, sessionId: string): ProjectRecord | undefined {
    const existing = this.get(projectId);
    if (!existing) return undefined;
    const now = Date.now();
    this.#db
      .prepare(
        `INSERT OR IGNORE INTO project_sessions (project_id, session_id, added_at)
         VALUES (?, ?, ?)`,
      )
      .run(projectId, sessionId, now);
    this.#db.prepare("UPDATE projects SET updated_at = ? WHERE id = ?").run(now, projectId);
    return this.get(projectId);
  }

  removeSession(projectId: string, sessionId: string): ProjectRecord | undefined {
    const existing = this.get(projectId);
    if (!existing) return undefined;
    this.#db
      .prepare("DELETE FROM project_sessions WHERE project_id = ? AND session_id = ?")
      .run(projectId, sessionId);
    this.#db.prepare("UPDATE projects SET updated_at = ? WHERE id = ?").run(Date.now(), projectId);
    return this.get(projectId);
  }

  readBoard(id:string):Board|undefined {
    const row=this.#db.prepare("SELECT data FROM goal_boards WHERE project_id=?").get(id);
    return row ? JSON.parse(String(row.data)) : undefined;
  }

  writeBoard(id:string,b:Board) {
    this.#db.prepare("INSERT OR REPLACE INTO goal_boards VALUES (?,?)").run(id,JSON.stringify(b));
  }

  close(): void {
    this.#db.close();
  }
}
