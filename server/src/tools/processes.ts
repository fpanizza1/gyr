import { spawn, type ChildProcess } from "node:child_process";
import { randomBytes } from "node:crypto";
import { isAbsolute, resolve } from "node:path";
import { defineExtension, defineTool, type Extension } from "@earendil-works/pi-durable";
import { bool, num, obj, opt, str } from "@earendil-works/pi-schema";
import type { SecretVault } from "../vault.js";
import { compressShellOutput } from "./rtk.js";

const MAX_BUFFER_CHARS = 200_000;
const MAX_EXITED_HISTORY = 25;
const DEFAULT_READ_CHARS = 8_000;

export interface ProcessSnapshot {
  id: string;
  name: string;
  command: string;
  cwd: string;
  pid?: number;
  status: "running" | "exited" | "killed";
  exitCode: number | null;
  signal: NodeJS.Signals | null;
  startedAt: string;
  endedAt?: string;
  bufferedChars: number;
}

interface ManagedProcess {
  id: string;
  name: string;
  command: string;
  cwd: string;
  child: ChildProcess;
  status: "running" | "exited" | "killed";
  exitCode: number | null;
  signal: NodeJS.Signals | null;
  startedAt: string;
  endedAt?: string;
  buffer: string;
  droppedChars: number;
  totalChars: number;
  readOffset: number;
  stopRequested: boolean;
}

function appendToRingBuffer(proc: ManagedProcess, chunk: string): void {
  if (!chunk) return;
  proc.buffer += chunk;
  proc.totalChars += chunk.length;
  if (proc.buffer.length > MAX_BUFFER_CHARS) {
    const excess = proc.buffer.length - MAX_BUFFER_CHARS;
    proc.buffer = proc.buffer.slice(excess);
    proc.droppedChars += excess;
  }
}

function toSnapshot(proc: ManagedProcess): ProcessSnapshot {
  return {
    id: proc.id,
    name: proc.name,
    command: proc.command,
    cwd: proc.cwd,
    pid: proc.child.pid,
    status: proc.status,
    exitCode: proc.exitCode,
    signal: proc.signal,
    startedAt: proc.startedAt,
    endedAt: proc.endedAt,
    bufferedChars: proc.buffer.length,
  };
}

export class ProcessManager {
  #processes = new Map<string, ManagedProcess>();

  start(
    command: string,
    options: { name?: string; cwd: string; env: NodeJS.ProcessEnv },
  ): ProcessSnapshot {
    const id = `proc_${randomBytes(4).toString("hex")}`;
    const name = options.name?.trim() || command.slice(0, 40);
    const child = spawn(command, {
      shell: true,
      cwd: options.cwd,
      env: options.env,
      stdio: ["pipe", "pipe", "pipe"],
      windowsHide: true,
    });

    const proc: ManagedProcess = {
      id,
      name,
      command,
      cwd: options.cwd,
      child,
      status: "running",
      exitCode: null,
      signal: null,
      startedAt: new Date().toISOString(),
      buffer: "",
      droppedChars: 0,
      totalChars: 0,
      readOffset: 0,
      stopRequested: false,
    };

    child.stdout?.setEncoding("utf8");
    child.stderr?.setEncoding("utf8");
    child.stdout?.on("data", (chunk: string) => appendToRingBuffer(proc, chunk));
    child.stderr?.on("data", (chunk: string) => appendToRingBuffer(proc, chunk));
    child.on("error", (err) => {
      appendToRingBuffer(proc, `\n[spawn error: ${err.message}]\n`);
      if (proc.status === "running") {
        proc.status = "exited";
        proc.endedAt = new Date().toISOString();
      }
    });
    child.on("exit", (code, signal) => {
      proc.exitCode = code;
      proc.signal = signal;
      proc.endedAt = new Date().toISOString();
      proc.status = proc.stopRequested ? "killed" : "exited";
      this.#pruneHistory();
    });

    this.#processes.set(id, proc);
    return toSnapshot(proc);
  }

  read(
    id: string,
    options?: { tailChars?: number; fromStart?: boolean; resetCursor?: boolean },
  ): { snapshot: ProcessSnapshot; output: string; truncatedPrefix: boolean } {
    const proc = this.#processes.get(id);
    if (!proc) throw new Error(`Unknown process id: ${id}`);

    const maxChars = Math.min(32_000, Math.max(500, Math.round(options?.tailChars ?? DEFAULT_READ_CHARS)));
    let raw = "";
    let truncatedPrefix = false;

    if (options?.resetCursor) {
      proc.readOffset = proc.droppedChars;
    }

    if (options?.fromStart) {
      raw = proc.buffer;
      truncatedPrefix = proc.droppedChars > 0;
      proc.readOffset = proc.totalChars;
    } else if (options?.tailChars !== undefined && options.resetCursor !== true) {
      // Explicit tail view.
      raw = proc.buffer.slice(-maxChars);
      truncatedPrefix = proc.buffer.length > maxChars || proc.droppedChars > 0;
      proc.readOffset = proc.totalChars;
    } else {
      // Delta since last read (if buffer dropped past cursor, emit a note).
      if (proc.readOffset < proc.droppedChars) {
        truncatedPrefix = true;
        raw = proc.buffer;
      } else {
        const localStart = proc.readOffset - proc.droppedChars;
        raw = proc.buffer.slice(localStart);
      }
      proc.readOffset = proc.totalChars;
    }

    const compressed = raw ? compressShellOutput(raw, maxChars) : "";
    return { snapshot: toSnapshot(proc), output: compressed, truncatedPrefix };
  }

  write(id: string, input: string): ProcessSnapshot {
    const proc = this.#processes.get(id);
    if (!proc) throw new Error(`Unknown process id: ${id}`);
    if (proc.status !== "running") {
      throw new Error(`Process ${id} is not running (status: ${proc.status}).`);
    }
    if (!proc.child.stdin || proc.child.stdin.destroyed) {
      throw new Error(`Process ${id} stdin is closed.`);
    }
    proc.child.stdin.write(input);
    return toSnapshot(proc);
  }

  async stop(id: string, graceMs = 3_000): Promise<ProcessSnapshot> {
    const proc = this.#processes.get(id);
    if (!proc) throw new Error(`Unknown process id: ${id}`);
    if (proc.status !== "running") return toSnapshot(proc);

    proc.stopRequested = true;
    await new Promise<void>((resolvePromise) => {
      let settled = false;
      const done = () => {
        if (settled) return;
        settled = true;
        clearTimeout(killTimer);
        clearTimeout(giveUpTimer);
        resolvePromise();
      };

      proc.child.once("exit", done);

      const killTimer = setTimeout(() => {
        if (proc.status === "running") {
          try {
            proc.child.kill("SIGKILL");
          } catch {
            // Already exited.
          }
        }
      }, graceMs);
      killTimer.unref?.();

      const giveUpTimer = setTimeout(done, graceMs + 1_500);
      giveUpTimer.unref?.();

      try {
        proc.child.kill("SIGTERM");
      } catch {
        done();
      }
    });

    return toSnapshot(proc);
  }

  list(): ProcessSnapshot[] {
    return [...this.#processes.values()].map(toSnapshot);
  }

  cleanupAll(): void {
    for (const proc of this.#processes.values()) {
      if (proc.status !== "running") continue;
      proc.stopRequested = true;
      try {
        proc.child.kill("SIGTERM");
      } catch {
        continue;
      }
      const timer = setTimeout(() => {
        if (proc.status === "running") {
          try {
            proc.child.kill("SIGKILL");
          } catch {
            // Ignore.
          }
        }
      }, 500);
      timer.unref?.();
    }
  }

  #pruneHistory(): void {
    const exited = [...this.#processes.values()].filter((p) => p.status !== "running");
    if (exited.length <= MAX_EXITED_HISTORY) return;
    const toRemove = exited.length - MAX_EXITED_HISTORY;
    for (let i = 0; i < toRemove; i++) {
      this.#processes.delete(exited[i].id);
    }
  }
}

export function createProcessExtension(
  manager: ProcessManager,
  workspaceDir: string,
  vault: SecretVault,
): Extension {
  const processStartTool = defineTool({
    name: "process_start",
    description:
      "Start a background child process with sanitized env (secrets stripped). Returns process id and pid for reading/writing/stopping later.",
    parameters: obj({
      command: str({ description: "Shell command to run in the background." }),
      name: opt(str({ description: "Optional human-readable label for the process." })),
      cwd: opt(str({ description: "Optional working directory (relative to workspace or absolute)." })),
    }),
    deferred: true,
    async execute(args) {
      const command = args.command.trim();
      if (!command) {
        return { output: [{ type: "text", text: "command must not be empty." }], isError: true };
      }
      const cwd = args.cwd
        ? isAbsolute(args.cwd)
          ? resolve(args.cwd)
          : resolve(workspaceDir, args.cwd)
        : resolve(workspaceDir);

      try {
        const snap = manager.start(command, {
          name: args.name,
          cwd,
          env: vault.sanitizedShellEnv(),
        });
        return {
          output: [
            {
              type: "text",
              text: `Started process ${snap.id} (${snap.name})\npid: ${snap.pid ?? "unknown"}\ncwd: ${snap.cwd}\nstatus: ${snap.status}`,
            },
          ],
        };
      } catch (err) {
        return {
          output: [{ type: "text", text: `Failed to start process: ${err instanceof Error ? err.message : String(err)}` }],
          isError: true,
        };
      }
    },
  });

  const processReadTool = defineTool({
    name: "process_read",
    description:
      "Read compressed stdout/stderr from a background process (unread delta by default, or tail when tail_chars is passed).",
    parameters: obj({
      id: str({ description: "Process id returned by process_start." }),
      tail_chars: opt(
        num({
          description: `Return up to the last N characters (default ${DEFAULT_READ_CHARS}, max 32000).`,
          minimum: 500,
          maximum: 32_000,
        }),
      ),
      from_start: opt(bool({ description: "Read from the start of the retained ring buffer." })),
      reset_cursor: opt(bool({ description: "Reset read cursor to the start of the retained buffer before reading." })),
    }),
    deferred: true,
    async execute(args) {
      try {
        const { snapshot, output, truncatedPrefix } = manager.read(args.id, {
          tailChars: args.tail_chars,
          fromStart: args.from_start,
          resetCursor: args.reset_cursor,
        });
        const statusLine = `[${snapshot.id} | ${snapshot.status}${snapshot.exitCode !== null ? ` code=${snapshot.exitCode}` : ""}${snapshot.signal ? ` signal=${snapshot.signal}` : ""}]`;
        const prefixNote = truncatedPrefix ? "\n[earlier output truncated from ring buffer]" : "";
        const body = output ? `\n${output}` : "\n(no new output)";
        return { output: [{ type: "text", text: `${statusLine}${prefixNote}${body}` }] };
      } catch (err) {
        return {
          output: [{ type: "text", text: err instanceof Error ? err.message : String(err) }],
          isError: true,
        };
      }
    },
  });

  const processWriteTool = defineTool({
    name: "process_write",
    description: "Write text to a running background process's stdin (include '\\n' to submit a line).",
    parameters: obj({
      id: str({ description: "Process id returned by process_start." }),
      input: str({ description: "Raw text to send to stdin." }),
    }),
    deferred: true,
    async execute(args) {
      try {
        const snap = manager.write(args.id, args.input);
        return {
          output: [{ type: "text", text: `Wrote ${args.input.length} char(s) to ${snap.id} (${snap.status}).` }],
        };
      } catch (err) {
        return {
          output: [{ type: "text", text: err instanceof Error ? err.message : String(err) }],
          isError: true,
        };
      }
    },
  });

  const processStopTool = defineTool({
    name: "process_stop",
    description: "Stop a background process cleanly (SIGTERM, escalating to SIGKILL if it does not exit).",
    parameters: obj({
      id: str({ description: "Process id returned by process_start." }),
    }),
    deferred: true,
    async execute(args) {
      try {
        const snap = await manager.stop(args.id);
        return {
          output: [
            {
              type: "text",
              text: `Process ${snap.id} (${snap.name}) status: ${snap.status}${snap.exitCode !== null ? ` (code=${snap.exitCode})` : ""}${snap.signal ? ` (signal=${snap.signal})` : ""}`,
            },
          ],
        };
      } catch (err) {
        return {
          output: [{ type: "text", text: err instanceof Error ? err.message : String(err) }],
          isError: true,
        };
      }
    },
  });

  const processListTool = defineTool({
    name: "process_list",
    description: "List active and recently exited background processes.",
    parameters: obj({}),
    deferred: true,
    async execute() {
      const list = manager.list();
      if (list.length === 0) {
        return { output: [{ type: "text", text: "No managed processes." }] };
      }
      const lines = list.map((p) => {
        const exitInfo =
          p.status === "running"
            ? `pid=${p.pid ?? "?"}`
            : `code=${p.exitCode ?? "?"}${p.signal ? ` signal=${p.signal}` : ""}`;
        return `- ${p.id} [${p.status}] (${exitInfo}) ${p.name} — ${p.bufferedChars} chars buffered`;
      });
      return { output: [{ type: "text", text: lines.join("\n") }] };
    },
  });

  return defineExtension({
    name: "processes",
    namespace: {
      name: "processes",
      description: "Start, inspect, interact with, stop, and list long-running background processes.",
    },
    tools: [processStartTool, processReadTool, processWriteTool, processStopTool, processListTool],
  });
}
