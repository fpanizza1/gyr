import { execFile } from "node:child_process";
import { readdir, readFile, stat } from "node:fs/promises";
import { isAbsolute, join, relative, resolve } from "node:path";
import { defineExtension, defineTool, type Extension } from "@earendil-works/pi-durable";
import { bool, num, obj, opt, str } from "@earendil-works/pi-schema";

const DEFAULT_MAX_RESULTS = 50;
const MAX_OUTPUT_BYTES = 12_000;
const MAX_MATCHES_PER_FILE = 20;
const MAX_WALK_FILE_BYTES = 1_048_576; // 1 MB
const SKIP_DIRS = new Set([".git", "node_modules", "dist", "target", ".next", "build", "__pycache__", ".venv"]);

function toPosix(p: string): string {
  return p.replace(/\\/g, "/");
}

function globToRegExp(glob: string): RegExp {
  let re = "";
  for (let i = 0; i < glob.length; i++) {
    const ch = glob[i];
    if (ch === "*") {
      if (glob[i + 1] === "*") {
        re += ".*";
        i++;
      } else {
        re += "[^/]*";
      }
    } else if (ch === "?") {
      re += "[^/]";
    } else if (/[.+^${}()|[\]\\]/.test(ch)) {
      re += `\\${ch}`;
    } else {
      re += ch;
    }
  }
  // Match full relative path or basename when no slash is in the glob.
  return glob.includes("/") ? new RegExp(`^${re}$`, "i") : new RegExp(`(?:^|/)${re}$`, "i");
}

function capLinesAndBytes(lines: string[], maxResults: number): { text: string; truncated: boolean } {
  const out: string[] = [];
  let bytes = 0;
  let truncated = false;

  for (const raw of lines) {
    if (!raw) continue;
    if (out.length >= maxResults) {
      truncated = true;
      break;
    }
    const line = raw.length > 400 ? `${raw.slice(0, 397)}...` : raw;
    const lineBytes = line.length + 1;
    if (bytes + lineBytes > MAX_OUTPUT_BYTES) {
      truncated = true;
      break;
    }
    out.push(line);
    bytes += lineBytes;
  }

  if (out.length === 0) return { text: "", truncated: false };
  const body = out.join("\n");
  return {
    text: truncated ? `${body}\n\n... [results capped at ${out.length} lines / ${MAX_OUTPUT_BYTES} bytes]` : body,
    truncated,
  };
}

function runRipgrep(
  cwd: string,
  query: string,
  opts: { glob?: string; caseSensitive: boolean; regex: boolean },
): Promise<{ status: "ok"; lines: string[] } | { status: "missing" } | { status: "error"; message: string }> {
  const args = ["--no-heading", "--line-number", "--color", "never", "--max-count", String(MAX_MATCHES_PER_FILE)];
  if (!opts.caseSensitive) args.push("-i");
  if (!opts.regex) args.push("-F");
  if (opts.glob) args.push("--glob", opts.glob);
  args.push("--", query);

  return new Promise((resolvePromise) => {
    execFile(
      "rg",
      args,
      { cwd, timeout: 10_000, maxBuffer: 2 * 1024 * 1024, windowsHide: true },
      (error, stdout, stderr) => {
        if (!error) {
          resolvePromise({ status: "ok", lines: stdout.split(/\r?\n/).filter(Boolean) });
          return;
        }
        const errCode = (error as NodeJS.ErrnoException).code;
        if (errCode === "ENOENT") {
          resolvePromise({ status: "missing" });
          return;
        }
        // Ripgrep exits with code 1 when there are zero matches.
        if (error.code === 1) {
          resolvePromise({ status: "ok", lines: [] });
          return;
        }
        // Still return partial lines if maxBuffer was hit.
        if (stdout && stdout.length > 0) {
          resolvePromise({ status: "ok", lines: stdout.split(/\r?\n/).filter(Boolean) });
          return;
        }
        resolvePromise({ status: "error", message: stderr.trim() || error.message });
      },
    );
  });
}

async function runNodeSearch(
  rootDir: string,
  query: string,
  opts: { glob?: string; caseSensitive: boolean; regex: boolean; maxResults: number },
): Promise<string[]> {
  const globRe = opts.glob ? globToRegExp(opts.glob) : undefined;
  let matcher: (line: string) => boolean;

  if (opts.regex) {
    const re = new RegExp(query, opts.caseSensitive ? "" : "i");
    matcher = (line) => re.test(line);
  } else {
    const needle = opts.caseSensitive ? query : query.toLowerCase();
    matcher = (line) => (opts.caseSensitive ? line.includes(needle) : line.toLowerCase().includes(needle));
  }

  const results: string[] = [];
  let totalBytes = 0;

  const walk = async (dir: string): Promise<void> => {
    if (results.length >= opts.maxResults || totalBytes >= MAX_OUTPUT_BYTES) return;
    let entries;
    try {
      entries = await readdir(dir, { withFileTypes: true });
    } catch {
      return;
    }

    for (const entry of entries) {
      if (results.length >= opts.maxResults || totalBytes >= MAX_OUTPUT_BYTES) return;
      const fullPath = join(dir, entry.name);
      if (entry.isDirectory()) {
        if (SKIP_DIRS.has(entry.name)) continue;
        await walk(fullPath);
        continue;
      }
      if (!entry.isFile()) continue;

      const relPath = toPosix(relative(rootDir, fullPath));
      if (globRe && !globRe.test(relPath)) continue;

      let fileStat;
      try {
        fileStat = await stat(fullPath);
      } catch {
        continue;
      }
      if (fileStat.size > MAX_WALK_FILE_BYTES) continue;

      let buf: Buffer;
      try {
        buf = await readFile(fullPath);
      } catch {
        continue;
      }
      // Skip binary files.
      if (buf.subarray(0, 8192).includes(0)) continue;

      const text = buf.toString("utf8");
      const lines = text.split(/\r?\n/);
      let fileMatches = 0;
      for (let i = 0; i < lines.length; i++) {
        if (!matcher(lines[i])) continue;
        const formatted = `${relPath}:${i + 1}:${lines[i]}`;
        results.push(formatted);
        totalBytes += formatted.length + 1;
        fileMatches++;
        if (fileMatches >= MAX_MATCHES_PER_FILE || results.length >= opts.maxResults || totalBytes >= MAX_OUTPUT_BYTES) {
          break;
        }
      }
    }
  };

  await walk(rootDir);
  return results;
}

export function createFileSearchExtension(workspaceDir: string): Extension {
  const searchFilesTool = defineTool({
    name: "search_files",
    description:
      "Fast code and file content search across the workspace (uses ripgrep when available, with a Node fallback). Caps matches to keep context compact.",
    parameters: obj({
      query: str({ description: "Search string or regular expression." }),
      path: opt(str({ description: "Optional subdirectory to search (relative to workspace or absolute)." })),
      glob: opt(str({ description: "Optional file glob filter, e.g. '*.ts' or 'src/**/*.md'." })),
      case_sensitive: opt(bool({ description: "Case-sensitive search (default false)." })),
      regex: opt(bool({ description: "Interpret query as a regular expression (default false)." })),
      max_results: opt(
        num({
          description: `Maximum matching lines to return (default ${DEFAULT_MAX_RESULTS}, max 200).`,
          minimum: 1,
          maximum: 200,
        }),
      ),
    }),
    replay: "safe",
    async execute(args) {
      const query = args.query;
      if (!query) {
        return { output: [{ type: "text", text: "query must not be empty." }], isError: true };
      }

      const targetDir = args.path
        ? isAbsolute(args.path)
          ? resolve(args.path)
          : resolve(workspaceDir, args.path)
        : resolve(workspaceDir);

      try {
        const info = await stat(targetDir);
        if (!info.isDirectory()) {
          return { output: [{ type: "text", text: `Search path is not a directory: ${targetDir}` }], isError: true };
        }
      } catch {
        return { output: [{ type: "text", text: `Search path does not exist: ${targetDir}` }], isError: true };
      }

      const maxResults = Math.min(200, Math.max(1, Math.round(args.max_results ?? DEFAULT_MAX_RESULTS)));
      const caseSensitive = args.case_sensitive ?? false;
      const regex = args.regex ?? false;

      if (regex) {
        try {
          new RegExp(query);
        } catch (err) {
          return {
            output: [{ type: "text", text: `Invalid regex "${query}": ${err instanceof Error ? err.message : String(err)}` }],
            isError: true,
          };
        }
      }

      const rgResult = await runRipgrep(targetDir, query, { glob: args.glob, caseSensitive, regex });
      if (rgResult.status === "error") {
        return { output: [{ type: "text", text: `search_files error: ${rgResult.message}` }], isError: true };
      }

      const lines =
        rgResult.status === "ok"
          ? rgResult.lines
          : await runNodeSearch(targetDir, query, {
              glob: args.glob,
              caseSensitive,
              regex,
              maxResults: maxResults + 1,
            });

      const capped = capLinesAndBytes(lines, maxResults);
      if (!capped.text) {
        return { output: [{ type: "text", text: `No matches found for "${query}".` }] };
      }
      return { output: [{ type: "text", text: capped.text }] };
    },
  });

  return defineExtension({
    name: "file-search",
    tools: [searchFilesTool],
  });
}
