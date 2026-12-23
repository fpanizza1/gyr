import { execFile } from "node:child_process";
import { existsSync } from "node:fs";
import { join } from "node:path";
import { promisify } from "node:util";

const execFileAsync = promisify(execFile);

export interface ServerUpdateRelease {
  key: string;
  current: string;
  target?: string;
  behind?: number;
  channel?: string;
  branch?: string;
  can_apply: boolean;
  message?: string;
}

export interface ServerUpdateCheckResult {
  current: string;
  release: ServerUpdateRelease | null;
}

export interface ServerUpdateApplyResult {
  ok: true;
  message: string;
}

export interface ServerUpdateOptions {
  repoDir?: string;
  platform?: NodeJS.Platform;
  inService?: boolean;
  spawnUpdate?: (root: string, script: string) => Promise<void>;
}

async function git(args: string[], cwd: string, timeoutMs = 10_000): Promise<string> {
  const { stdout } = await execFileAsync("git", args, {
    cwd,
    timeout: timeoutMs,
    windowsHide: true,
    maxBuffer: 1024 * 1024,
    encoding: "utf8",
  });
  return String(stdout).trim();
}

async function findRepoRoot(explicit?: string): Promise<string | undefined> {
  const start = explicit ?? process.cwd();
  try {
    return await git(["rev-parse", "--show-toplevel"], start, 5_000);
  } catch {
    return undefined;
  }
}

async function resolveUpstream(root: string): Promise<{ upstream: string; remote: string; branch: string }> {
  let upstream = "";
  try {
    upstream = await git(["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{upstream}"], root, 5_000);
  } catch {
    upstream = "";
  }
  if (upstream && upstream.includes("/")) {
    const slash = upstream.indexOf("/");
    return { upstream, remote: upstream.slice(0, slash), branch: upstream.slice(slash + 1) };
  }
  const current = await git(["symbolic-ref", "--short", "-q", "HEAD"], root, 5_000).catch(() => "");
  const branch = current || "main";
  return { upstream: `origin/${branch}`, remote: "origin", branch };
}

async function spawnSystemdUpdate(root: string, script: string): Promise<void> {
  const unit = `gyr-update-${Date.now()}`;
  await execFileAsync(
    "systemd-run",
    ["--user", "--collect", "--quiet", `--unit=${unit}`, "/bin/bash", script],
    {
      cwd: root,
      timeout: 10_000,
      windowsHide: true,
      maxBuffer: 1024 * 1024,
      encoding: "utf8",
    },
  );
}

function canAutoApply(opts: ServerUpdateOptions | undefined, root: string): { ok: boolean; reason?: string } {
  const platform = opts?.platform ?? process.platform;
  const inService = opts?.inService ?? Boolean(process.env.INVOCATION_ID);
  if (platform !== "linux" || !inService) {
    return { ok: false, reason: "Automatic updates need the Linux systemd service." };
  }
  if (!existsSync(join(root, "scripts", "update-server.sh"))) {
    return { ok: false, reason: "Update script not found in this checkout." };
  }
  return { ok: true };
}

/** Check whether the git checkout behind this server is behind its upstream branch. */
export async function checkServerUpdate(opts?: ServerUpdateOptions): Promise<ServerUpdateCheckResult> {
  const root = await findRepoRoot(opts?.repoDir);
  if (!root) {
    return { current: "", release: null };
  }

  const current = await git(["rev-parse", "--short", "HEAD"], root);
  const { upstream, remote, branch } = await resolveUpstream(root);
  const currentHead = await git(["rev-parse", "HEAD"], root);
  const remoteLine = await git(["ls-remote", "--heads", remote, branch], root, 12_000);
  const remoteSha = remoteLine.split(/\s+/)[0] ?? "";
  if (!remoteSha || remoteSha === currentHead) {
    return { current, release: null };
  }

  await git(["fetch", "--quiet", "--no-tags", remote, branch], root, 15_000);
  const targetFull = await git(["rev-parse", "FETCH_HEAD"], root);
  const behindText = await git(["rev-list", "--count", `HEAD..${targetFull}`], root);
  const behind = Number.parseInt(behindText, 10);
  if (!Number.isFinite(behind) || behind <= 0) {
    return { current, release: null };
  }
  const serverChanges = await git(["diff", "--name-only", `HEAD..${targetFull}`, "--", "server"], root);
  if (!serverChanges.trim()) {
    return { current, release: null };
  }

  const target = await git(["rev-parse", "--short", targetFull], root);
  const subject = await git(["log", "-1", "--format=%s", targetFull], root).catch(() => "");
  const dirty = (await git(["status", "--porcelain", "--untracked-files=no", "--", "server", "scripts"], root)).length > 0;
  const currentBranch = await git(["symbolic-ref", "--short", "-q", "HEAD"], root).catch(() => "");
  const support = canAutoApply(opts, root);

  let canApply = support.ok;
  let reason = support.reason;
  if (dirty) {
    canApply = false;
    reason = "Server checkout has local changes; commit or stash them before updating.";
  } else if (!currentBranch || currentBranch !== branch) {
    canApply = false;
    reason = `Server must be on branch ${branch} to update.`;
  }

  const what = `${behind} commit${behind === 1 ? "" : "s"} behind ${upstream}: ${subject}`;
  const release: ServerUpdateRelease = {
    key: `${branch}@${target}`,
    current,
    target,
    behind,
    channel: "git",
    branch,
    can_apply: canApply,
    message: reason ? `${what} · ${reason}` : what,
  };
  return { current, release };
}

let applying = false;

/** Start the incremental server update in a separate user systemd unit so the restart can proceed. */
export async function applyServerUpdate(opts?: ServerUpdateOptions): Promise<ServerUpdateApplyResult> {
  if (applying) {
    throw new Error("A server update is already in progress");
  }
  const root = await findRepoRoot(opts?.repoDir);
  if (!root) {
    throw new Error("This server is not running from a git checkout");
  }
  const support = canAutoApply(opts, root);
  if (!support.ok) {
    throw new Error(support.reason || "Automatic server updates are unavailable");
  }
  if ((await git(["status", "--porcelain", "--untracked-files=no", "--", "server", "scripts"], root)).length > 0) {
    throw new Error("Server checkout has local changes; commit or stash them before updating.");
  }

  const currentBranch = await git(["symbolic-ref", "--short", "-q", "HEAD"], root).catch(() => "");
  const { branch } = await resolveUpstream(root);
  if (!currentBranch || currentBranch !== branch) {
    throw new Error(`Server must be on branch ${branch} to update.`);
  }

  const script = join(root, "scripts", "update-server.sh");
  applying = true;
  try {
    await (opts?.spawnUpdate ?? spawnSystemdUpdate)(root, script);
  } catch (err) {
    applying = false;
    throw err;
  }
  const reset = setTimeout(() => {
    applying = false;
  }, 60_000);
  reset.unref();
  return { ok: true, message: "Server update started" };
}
