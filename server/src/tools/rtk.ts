import { spawnSync } from "node:child_process";

const ANSI_RE = /\x1B\[[0-9;?]*[ -/]*[@-~]/g;

/** Commands RTK compresses safely and cleanly when invoked without pipes/redirects. */
const RTK_SUPPORTED_HEADS = new Set([
  "git",
  "gh",
  "cargo",
  "npm",
  "pnpm",
  "yarn",
  "pytest",
  "vitest",
  "jest",
  "tsc",
  "eslint",
  "ruff",
  "docker",
  "kubectl",
  "ls",
  "find",
  "grep",
  "rg",
]);

let cachedRtkAvailable: boolean | undefined;

export function hasRtkBinary(): boolean {
  if (cachedRtkAvailable !== undefined) return cachedRtkAvailable;
  try {
    const res = spawnSync("rtk", ["--version"], { stdio: "ignore", timeout: 1500 });
    cachedRtkAvailable = res.status === 0;
  } catch {
    cachedRtkAvailable = false;
  }
  return cachedRtkAvailable;
}

/**
 * Optionally rewrite simple single-command shell calls to `rtk <cmd>` (inspired by n8n-io/nod)
 * for 60-90% output token reduction with <10ms overhead. Leaves complex pipelines/redirects untouched.
 */
export function maybeWrapWithRtk(command: string): string {
  if (!hasRtkBinary()) return command;
  const trimmed = command.trim();
  if (!trimmed || /[|&;<>`$()\r\n]/.test(trimmed)) return command;
  const firstToken = trimmed.split(/\s+/, 1)[0];
  if (!RTK_SUPPORTED_HEADS.has(firstToken)) return command;
  return `rtk ${trimmed}`;
}

/**
 * Built-in fast output compressor (runs even without `rtk`):
 * - Strips ANSI escape sequences
 * - Collapses consecutive identical lines with repeat counts
 * - Bounds huge stdout dumps with clean head + tail retention so tool outputs never nuke context
 */
export function compressShellOutput(raw: string, maxChars = 16_000): string {
  const cleaned = raw.replace(ANSI_RE, "").replace(/\r\n/g, "\n");
  const lines = cleaned.split("\n");
  const deduped: string[] = [];

  let prev: string | undefined;
  let repeat = 0;
  const flushRepeat = () => {
    if (repeat > 1) deduped.push(`  [repeated ${repeat}x]`);
    repeat = 0;
  };

  for (const line of lines) {
    if (line === prev && line.trim().length > 0) {
      repeat++;
    } else {
      flushRepeat();
      deduped.push(line);
      prev = line;
    }
  }
  flushRepeat();

  const joined = deduped.join("\n").trimEnd();
  if (joined.length <= maxChars) return joined;

  const headLen = Math.floor(maxChars * 0.35);
  const tailLen = Math.floor(maxChars * 0.6);
  const omitted = joined.length - headLen - tailLen;
  return `${joined.slice(0, headLen)}\n\n... [${omitted} chars omitted for token efficiency] ...\n\n${joined.slice(-tailLen)}`;
}
