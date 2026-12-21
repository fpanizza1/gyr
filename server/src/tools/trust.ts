import { createHash } from "node:crypto";
import { defineSignal, type ConversationId, type TaskId } from "@earendil-works/pi-durable";
import { bool, map, obj, opt, str } from "@earendil-works/pi-schema";

/** Durable signal carrying the user's Trust-Gate approval decision. */
export const ApprovalSignal = defineSignal({
  name: "gyr.approval",
  version: 1,
  schema: obj({
    allow: bool(),
    note: opt(str()),
  }),
});

/** Durable signal carrying answers to a `clarify` prompt from the app. */
export const ClarifySignal = defineSignal({
  name: "gyr.clarify",
  version: 1,
  schema: obj({
    answers: map(str()),
  }),
});

export interface PendingPrompt {
  promptId: string;
  sessionId: ConversationId;
  taskId: TaskId;
  signalKey: string;
  kind: "approval" | "clarify";
  createdAt: number;
  data: Record<string, unknown>;
}

const DANGEROUS_PATTERNS: Array<{ re: RegExp; reason: string }> = [
  { re: /(?:^|[;&|]\s*)rm\s+-[a-zA-Z]*[rf][a-zA-Z]*\s+(?:\/|~|\*|\.\.)/i, reason: "Recursive or forced deletion outside target path" },
  { re: /(?:^|[;&|]\s*)(?:sudo|doas|su)\b/i, reason: "Privilege escalation command" },
  { re: /(?:^|[;&|]\s*)(?:mkfs|fdisk|parted|dd\s+if=)/i, reason: "Low-level disk operation" },
  { re: /(?:^|[;&|]\s*)(?:shutdown|reboot|poweroff|halt|systemctl\s+(?:stop|disable|restart))/i, reason: "System service/power control" },
  { re: /curl\b[^|]*\|\s*(?:ba|z)?sh\b|wget\b[^|]*\|\s*(?:ba|z)?sh\b/i, reason: "Piping remote script directly into shell" },
  { re: /\bgit\s+push\b[^\n]*(?:--force|-f\b)|git\s+reset\s+--hard\b/i, reason: "Destructive git history/remote operation" },
  { re: /\b(?:DROP\s+TABLE|DROP\s+DATABASE|TRUNCATE\s+TABLE)\b/i, reason: "Destructive SQL statement" },
  { re: /\bchmod\s+-R\s+777\b/i, reason: "Overly permissive recursive chmod" },
];

export function classifyDangerousCommand(command: string): string | undefined {
  for (const { re, reason } of DANGEROUS_PATTERNS) {
    if (re.test(command)) return reason;
  }
  return undefined;
}

export function approvalKey(toolName: string, args: unknown): string {
  return createHash("sha256").update(`${toolName}:${JSON.stringify(args)}`).digest("hex").slice(0, 16);
}

export class PromptBroker {
  readonly #pending = new Map<string, PendingPrompt>();
  readonly #listeners = new Set<(event: { type: "requested"; prompt: PendingPrompt } | { type: "resolved"; promptId: string; sessionId: ConversationId; outcome: string }) => void>();

  onChange(fn: (event: { type: "requested"; prompt: PendingPrompt } | { type: "resolved"; promptId: string; sessionId: ConversationId; outcome: string }) => void): () => void {
    this.#listeners.add(fn);
    return () => this.#listeners.delete(fn);
  }

  register(prompt: PendingPrompt): void {
    this.#pending.set(prompt.promptId, prompt);
    for (const fn of this.#listeners) fn({ type: "requested", prompt });
  }

  get(promptId: string): PendingPrompt | undefined {
    return this.#pending.get(promptId);
  }

  listForSession(sessionId: ConversationId): PendingPrompt[] {
    return [...this.#pending.values()].filter((p) => p.sessionId === sessionId);
  }

  resolve(promptId: string, outcome: string): PendingPrompt | undefined {
    const prompt = this.#pending.get(promptId);
    if (!prompt) return undefined;
    this.#pending.delete(promptId);
    for (const fn of this.#listeners) {
      fn({ type: "resolved", promptId, sessionId: prompt.sessionId, outcome });
    }
    return prompt;
  }
}
