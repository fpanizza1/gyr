import { existsSync, mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { basename, extname, join, resolve } from "node:path";

export interface SkillMeta {
  name: string;
  description: string;
  category: string;
  tags: string[];
  enabled: boolean;
  path: string;
}

export interface SkillDocument extends SkillMeta {
  body: string;
}

export interface CatalogSkill {
  name: string;
  identifier: string;
  description: string;
  category: string;
  tags: string[];
  featured: boolean;
  installed: boolean;
  path: string;
}

interface RepoIndexFile {
  version?: number;
  skills?: Array<{
    name?: string;
    description?: string;
    category?: string;
    tags?: string[];
    path?: string;
    featured?: boolean;
  }>;
}

const CATALOG_TTL_MS = 5 * 60 * 1000;

/**
 * Ultra-lean lazy-loaded skills store (`~/.gyr/skills/*.md`) paired with a single
 * user-controlled skill repository (`GYR_SKILLS_REPO`, default `fpanizza1/gyr-skills`).
 *
 * Out of the box `~/.gyr/skills/` is empty (0 idle prompt tokens). Installed skills
 * appear only as a compact 1-line index until read on demand, and disabled skills are
 * omitted from the prompt entirely.
 */
export class SkillStore {
  readonly #dir: string;
  readonly #disabledPath: string;
  readonly repo: string;
  #catalogCache: { fetchedAt: number; items: Omit<CatalogSkill, "installed">[] } | null = null;

  constructor(skillsDir: string, skillsRepo = "fpanizza1/gyr-skills") {
    this.#dir = skillsDir;
    this.#disabledPath = join(skillsDir, ".disabled.json");
    this.repo = skillsRepo.trim() || "fpanizza1/gyr-skills";
    mkdirSync(skillsDir, { recursive: true });
  }

  #readDisabled(): Set<string> {
    if (!existsSync(this.#disabledPath)) return new Set();
    try {
      const parsed = JSON.parse(readFileSync(this.#disabledPath, "utf8")) as unknown;
      if (Array.isArray(parsed)) {
        return new Set(parsed.filter((x): x is string => typeof x === "string").map((s) => s.toLowerCase()));
      }
    } catch {
      // Ignore corrupt disabled list.
    }
    return new Set();
  }

  #writeDisabled(set: Set<string>): void {
    mkdirSync(this.#dir, { recursive: true });
    writeFileSync(this.#disabledPath, JSON.stringify([...set].sort(), null, 2), "utf8");
  }

  list(): SkillMeta[] {
    if (!existsSync(this.#dir)) return [];
    const disabled = this.#readDisabled();
    const results: SkillMeta[] = [];
    const walk = (dir: string) => {
      for (const entry of readdirSync(dir, { withFileTypes: true })) {
        if (entry.name.startsWith(".")) continue;
        const full = join(dir, entry.name);
        if (entry.isDirectory()) {
          const nested = join(full, "SKILL.md");
          if (existsSync(nested)) {
            results.push(this.#parseMeta(nested, entry.name, disabled));
          } else {
            walk(full);
          }
        } else if (entry.isFile() && extname(entry.name).toLowerCase() === ".md") {
          const fallbackName = basename(entry.name, ".md");
          results.push(this.#parseMeta(full, fallbackName, disabled));
        }
      }
    };
    walk(this.#dir);
    return results.sort((a, b) => a.name.localeCompare(b.name));
  }

  get(name: string): SkillDocument | undefined {
    const target = name.trim().toLowerCase();
    const meta = this.list().find((s) => s.name.toLowerCase() === target);
    if (!meta) return undefined;
    const raw = readFileSync(meta.path, "utf8");
    const { body } = splitFrontmatter(raw);
    return { ...meta, body: body.trim() };
  }

  search(query: string, limit = 8): SkillMeta[] {
    const enabled = this.list().filter((s) => s.enabled);
    const terms = query
      .toLowerCase()
      .split(/\s+/)
      .filter((w) => w.length >= 2);
    if (terms.length === 0) return enabled.slice(0, limit);
    return enabled
      .map((s) => {
        const hay = `${s.name} ${s.category} ${s.description} ${s.tags.join(" ")}`.toLowerCase();
        let score = 0;
        for (const t of terms) {
          if (s.name.toLowerCase().includes(t)) score += 3;
          else if (hay.includes(t)) score += 1;
        }
        return { s, score };
      })
      .filter((x) => x.score > 0)
      .sort((a, b) => b.score - a.score)
      .slice(0, limit)
      .map((x) => x.s);
  }

  setEnabled(name: string, enabled: boolean): SkillMeta[] {
    const key = name.trim().toLowerCase();
    const disabled = this.#readDisabled();
    if (enabled) disabled.delete(key);
    else disabled.add(key);
    this.#writeDisabled(disabled);
    return this.list();
  }

  save(name: string, description: string, body: string, tags: string[] = [], category = "General"): SkillMeta {
    const slug = sanitizeSlug(name);
    if (!slug) throw new Error("Invalid skill name");
    const filePath = join(this.#dir, `${slug}.md`);
    const tagLine = tags.length > 0 ? `tags: ${tags.join(", ")}\n` : "";
    const catLine = category.trim() ? `category: ${category.trim()}\n` : "";
    const content = `---\nname: ${slug}\ndescription: ${description.trim()}\n${catLine}${tagLine}---\n\n${body.trim()}\n`;
    writeFileSync(filePath, content, "utf8");
    return {
      name: slug,
      description: description.trim(),
      category: category.trim() || "General",
      tags,
      enabled: !this.#readDisabled().has(slug),
      path: filePath,
    };
  }

  uninstall(name: string): boolean {
    const target = name.trim().toLowerCase();
    const found = this.list().find((s) => s.name.toLowerCase() === target);
    if (!found) return false;

    const root = resolve(this.#dir);
    const resolved = resolve(found.path);
    if (!resolved.startsWith(root)) throw new Error("Refusing to remove skill outside skills directory");

    if (basename(resolved).toLowerCase() === "skill.md") {
      const parent = resolve(resolved, "..");
      if (parent !== root && parent.startsWith(root)) {
        rmSync(parent, { recursive: true, force: true });
      } else {
        rmSync(resolved, { force: true });
      }
    } else {
      rmSync(resolved, { force: true });
    }

    const disabled = this.#readDisabled();
    if (disabled.delete(target)) this.#writeDisabled(disabled);
    return true;
  }

  /** Fetch & optionally filter skills from the user-controlled repo (`owner/repo[@branch]` or local dir). */
  async fetchCatalog(opts?: { query?: string; force?: boolean }): Promise<CatalogSkill[]> {
    const now = Date.now();
    if (opts?.force || !this.#catalogCache || now - this.#catalogCache.fetchedAt > CATALOG_TTL_MS) {
      const items = await this.#loadRepoCatalog();
      this.#catalogCache = { fetchedAt: now, items };
    }

    const installedSet = new Set(this.list().map((s) => s.name.toLowerCase()));
    let list: CatalogSkill[] = this.#catalogCache.items.map((item) => ({
      ...item,
      installed: installedSet.has(item.name.toLowerCase()),
    }));

    const q = opts?.query?.trim().toLowerCase();
    if (q) {
      const terms = q.split(/\s+/).filter(Boolean);
      list = list.filter((s) => {
        const hay = `${s.name} ${s.category} ${s.description} ${s.tags.join(" ")}`.toLowerCase();
        return terms.every((t) => hay.includes(t));
      });
    }
    return list;
  }

  /** Install one skill from the controlled repo into `~/.gyr/skills/<slug>.md`. */
  async installFromRepo(identifier: string): Promise<SkillMeta> {
    const target = identifier.trim().toLowerCase();
    const catalog = await this.fetchCatalog();
    const entry = catalog.find(
      (s) => s.name.toLowerCase() === target || s.identifier.toLowerCase() === target || s.path.toLowerCase() === target,
    );
    if (!entry) {
      throw new Error(`Skill "${identifier}" not found in ${this.repo}`);
    }

    const markdown = await this.#readRepoFile(entry.path);
    const slug = sanitizeSlug(entry.name);
    if (!slug) throw new Error(`Invalid skill name "${entry.name}"`);

    const dest = join(this.#dir, `${slug}.md`);
    writeFileSync(dest, markdown, "utf8");
    const disabled = this.#readDisabled();
    if (disabled.delete(slug)) this.#writeDisabled(disabled);
    return this.#parseMeta(dest, slug, disabled);
  }

  /** Compact deterministic index (~15 tokens per enabled skill) for the system prompt. */
  renderCompactIndex(maxSkills = 25): string {
    const skills = this.list().filter((s) => s.enabled);
    if (skills.length === 0) return "";
    const shown = skills.slice(0, maxSkills);
    const lines = shown.map((s) => `- ${s.name}: ${s.description.slice(0, 120)}`);
    if (skills.length > maxSkills) {
      lines.push(`- ...and ${skills.length - maxSkills} more (use skill_search)`);
    }
    return lines.join("\n");
  }

  async #loadRepoCatalog(): Promise<Omit<CatalogSkill, "installed">[]> {
    // 1. Local directory repo (for homelab or tests)
    if (isLocalRepoSpec(this.repo)) {
      const repoDir = resolve(this.repo);
      const indexPath = join(repoDir, "index.json");
      if (existsSync(indexPath)) {
        const parsed = JSON.parse(readFileSync(indexPath, "utf8")) as RepoIndexFile;
        return normalizeIndexEntries(parsed);
      }
      const skillsSub = join(repoDir, "skills");
      const scanDir = existsSync(skillsSub) ? skillsSub : repoDir;
      const out: Omit<CatalogSkill, "installed">[] = [];
      for (const entry of readdirSync(scanDir, { withFileTypes: true })) {
        if (entry.isFile() && extname(entry.name).toLowerCase() === ".md") {
          const full = join(scanDir, entry.name);
          const meta = this.#parseMeta(full, basename(entry.name, ".md"), new Set());
          const relPath = existsSync(skillsSub) ? `skills/${entry.name}` : entry.name;
          out.push({
            name: meta.name,
            identifier: meta.name,
            description: meta.description,
            category: meta.category,
            tags: meta.tags,
            featured: false,
            path: relPath,
          });
        }
      }
      return out.sort((a, b) => a.name.localeCompare(b.name));
    }

    // 2. GitHub repo (`owner/repo` or `owner/repo@branch`)
    const { owner, repo, branch } = parseGithubRepo(this.repo);
    const rawBase = `https://raw.githubusercontent.com/${owner}/${repo}/${branch}`;

    // Try fast index.json first (no GitHub API rate limit).
    const idxResp = await fetch(`${rawBase}/index.json`, {
      headers: { "User-Agent": "gyr-skills" },
      signal: AbortSignal.timeout(10_000),
    });
    if (idxResp.ok) {
      const parsed = (await idxResp.json()) as RepoIndexFile;
      return normalizeIndexEntries(parsed);
    }

    // Fallback: list `skills/` via GitHub Contents API.
    const apiResp = await fetch(
      `https://api.github.com/repos/${owner}/${repo}/contents/skills?ref=${encodeURIComponent(branch)}`,
      {
        headers: { Accept: "application/vnd.github+json", "User-Agent": "gyr-skills" },
        signal: AbortSignal.timeout(10_000),
      },
    );
    if (apiResp.status === 404) {
      return [];
    }
    if (!apiResp.ok) {
      throw new Error(`Failed to fetch skill catalog from ${this.repo} (HTTP ${apiResp.status})`);
    }
    const entries = (await apiResp.json()) as Array<{ name?: string; path?: string; type?: string }>;
    const out: Omit<CatalogSkill, "installed">[] = [];
    for (const item of entries) {
      if (item.type === "file" && item.name?.endsWith(".md") && item.path) {
        const slug = basename(item.name, ".md");
        out.push({
          name: slug,
          identifier: slug,
          description: `Skill from ${owner}/${repo}`,
          category: "General",
          tags: [],
          featured: false,
          path: item.path,
        });
      }
    }
    return out.sort((a, b) => a.name.localeCompare(b.name));
  }

  async #readRepoFile(relPath: string): Promise<string> {
    const cleanRel = relPath.replace(/\\/g, "/").replace(/^\/+/, "");
    if (!cleanRel || cleanRel.includes("..")) {
      throw new Error(`Invalid skill path "${relPath}"`);
    }
    if (isLocalRepoSpec(this.repo)) {
      const root = resolve(this.repo);
      const target = resolve(root, cleanRel);
      if (!target.startsWith(root)) throw new Error("Skill path escapes repo root");
      return readFileSync(target, "utf8");
    }
    const { owner, repo, branch } = parseGithubRepo(this.repo);
    const url = `https://raw.githubusercontent.com/${owner}/${repo}/${branch}/${cleanRel}`;
    const resp = await fetch(url, {
      headers: { "User-Agent": "gyr-skills" },
      signal: AbortSignal.timeout(15_000),
    });
    if (!resp.ok) {
      throw new Error(`Failed to download ${cleanRel} from ${this.repo} (HTTP ${resp.status})`);
    }
    return resp.text();
  }

  #parseMeta(filePath: string, fallbackName: string, disabled: Set<string>): SkillMeta {
    const raw = readFileSync(filePath, "utf8");
    const { frontmatter, body } = splitFrontmatter(raw);
    const name = frontmatter.name || fallbackName;
    const description =
      frontmatter.description ||
      body
        .split(/\r?\n/)
        .map((l) => l.replace(/^#+\s*/, "").trim())
        .find(Boolean) ||
      "Reusable skill";
    const category = frontmatter.category || "General";
    const tags = (frontmatter.tags ?? "")
      .split(",")
      .map((t) => t.trim())
      .filter(Boolean);
    return {
      name,
      description,
      category,
      tags,
      enabled: !disabled.has(name.toLowerCase()),
      path: filePath,
    };
  }
}

function sanitizeSlug(name: string): string {
  return name
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9_-]+/g, "-")
    .replace(/^-+|-+$/g, "");
}

function isLocalRepoSpec(spec: string): boolean {
  return (
    spec.startsWith("/") ||
    spec.startsWith("./") ||
    spec.startsWith("../") ||
    spec.startsWith("~") ||
    /^[A-Za-z]:[\\/]/.test(spec) ||
    existsSync(spec)
  );
}

function parseGithubRepo(spec: string): { owner: string; repo: string; branch: string } {
  const [repoPart, branchPart] = spec.split("@");
  const cleaned = repoPart.replace(/^https?:\/\/github\.com\//i, "").replace(/\.git$/i, "").replace(/^\/+|\/+$/g, "");
  const [owner, repo] = cleaned.split("/");
  if (!owner || !repo) {
    throw new Error(`Invalid GYR_SKILLS_REPO "${spec}" (expected owner/repo or owner/repo@branch)`);
  }
  return { owner, repo, branch: branchPart?.trim() || "main" };
}

function normalizeIndexEntries(parsed: RepoIndexFile): Omit<CatalogSkill, "installed">[] {
  if (!Array.isArray(parsed.skills)) return [];
  const out: Omit<CatalogSkill, "installed">[] = [];
  for (const s of parsed.skills) {
    if (!s.name || !s.path) continue;
    out.push({
      name: s.name.trim(),
      identifier: s.name.trim(),
      description: (s.description ?? "").trim() || "Reusable skill",
      category: (s.category ?? "").trim() || "General",
      tags: Array.isArray(s.tags) ? s.tags.filter((t): t is string => typeof t === "string") : [],
      featured: Boolean(s.featured),
      path: s.path.trim(),
    });
  }
  return out;
}

function splitFrontmatter(raw: string): { frontmatter: Record<string, string>; body: string } {
  const m = raw.match(/^---\r?\n([\s\S]*?)\r?\n---\r?\n?([\s\S]*)$/);
  if (!m) return { frontmatter: {}, body: raw };
  const fm: Record<string, string> = {};
  for (const line of m[1].split(/\r?\n/)) {
    const idx = line.indexOf(":");
    if (idx <= 0) continue;
    const k = line.slice(0, idx).trim().toLowerCase();
    const v = line.slice(idx + 1).trim().replace(/^["']|["']$/g, "");
    fm[k] = v;
  }
  return { frontmatter: fm, body: m[2] };
}
