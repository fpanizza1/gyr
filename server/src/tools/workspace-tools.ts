import {
  AgentDoc,
  defineDoc,
  defineExtension,
  defineTool,
  hook,
  ToolTask,
  wrapTool,
  type ConversationId,
  type EntryRecord,
  type Extension,
  type ModelRef,
  type ToolExecutionResult,
  type ToolRegistration,
} from "@earendil-works/pi-durable";
import { createBashTool } from "@earendil-works/pi-durable/tools";
import { arr, bool, int, map, num, obj, oneOf, opt, str, unknown } from "@earendil-works/pi-schema";
import { parseModelRef } from "../config.js";
import type { MemoryCategory, MemoryStore } from "../memory/store.js";
import type { CronScheduler } from "../scheduler/cron.js";
import type { SkillStore } from "../skills/loader.js";
import type { SubagentState, TodoItem, TriggerType } from "../types.js";
import { compressShellOutput, maybeWrapWithRtk } from "./rtk.js";
import {
  ApprovalSignal,
  approvalKey,
  ClarifySignal,
  classifyDangerousCommand,
  type PromptBroker,
} from "./trust.js";

const PROMPT_TIMEOUT_MS = 24 * 60 * 60 * 1000;
const SUBAGENT_EXTENSION_NAME = "gyr.subagent";

const MEMORY_CATEGORIES = [
  "identity",
  "preference",
  "contact",
  "routine",
  "fact",
  "mistake",
  "episode",
] as const;

type TodoDocValue = {
  items: Array<{
    id: string;
    content: string;
    status: TodoItem["status"];
    parent?: string;
  }>;
};

type SubagentsDocValue = {
  items: Array<{
    id: string;
    conversation_id: string;
    goal: string;
    status: SubagentState["status"];
    last: string;
    started_at: number;
    finished_at?: number;
  }>;
};

/** Durable per-conversation todo list document. */
export const TodoDoc = defineDoc<TodoDocValue>({
  kind: "gyr.todos",
  version: 1,
  scope: "conversation",
  history: "latest",
  fork: "current",
  initial: () => ({ items: [] }),
  checkpointWhen: () => false,
});

/** Durable per-conversation subagent tracking document. */
export const SubagentsDoc = defineDoc<SubagentsDocValue>({
  kind: "gyr.subagents",
  version: 1,
  scope: "conversation",
  history: "latest",
  fork: "initial",
  initial: () => ({ items: [] }),
  checkpointWhen: () => false,
});

export interface CoreExtensionDeps {
  memory: MemoryStore;
  skills: SkillStore;
  prompts: PromptBroker;
  cron: CronScheduler;
  cheapModel?: () => ModelRef | undefined;
  subagentModel?: () => ModelRef | undefined;
  onTodoUpdated?: (sessionId: string, todos: TodoItem[]) => void;
  onSubagentUpdated?: (sessionId: string, subagent: SubagentState) => void;
}

function textResult(text: string, isError = false): ToolExecutionResult {
  return {
    output: [{ type: "text", text }],
    ...(isError ? { isError: true } : {}),
  };
}

function isPark(value: unknown): boolean {
  return typeof value === "object" && value !== null && "kind" in value && (value as { kind?: unknown }).kind !== undefined;
}

function extractCommandArg(args: unknown): string {
  if (!args || typeof args !== "object") return "";
  const rec = args as Record<string, unknown>;
  if (typeof rec.command === "string") return rec.command;
  if (typeof rec.cmd === "string") return rec.cmd;
  return "";
}

function extractAssistantText(entry: EntryRecord | undefined): string {
  if (!entry?.model || entry.model.length === 0) return "";
  const parts: string[] = [];
  for (const msg of entry.model) {
    if (msg.role !== "assistant") continue;
    for (const block of msg.content) {
      if (block.type === "text" && block.text) {
        parts.push(block.text);
      }
    }
  }
  return parts.join("\n").trim();
}

function createRtkAndTrustExtension(deps: CoreExtensionDeps): Extension {
  const baseBash = createBashTool();

  const rtkBashWrap = wrapTool(baseBash as unknown as ToolRegistration, (base) => ({
    ...base,
    async execute(args, api, context) {
      const input = (args && typeof args === "object" ? args : {}) as Record<string, unknown>;
      const originalCommand = typeof input.command === "string" ? input.command : "";
      const rewrittenCommand = originalCommand ? maybeWrapWithRtk(originalCommand) : originalCommand;
      const wrappedArgs =
        rewrittenCommand !== originalCommand ? { ...input, command: rewrittenCommand } : input;

      const decoder = new TextDecoder();
      let rawBuffer = "";

      const wrappedApi = {
        ...api,
        outputWindow: undefined,
        output(chunk: string | Uint8Array) {
          rawBuffer += typeof chunk === "string" ? chunk : decoder.decode(chunk, { stream: true });
        },
        retainedOutput() {
          const compressed = compressShellOutput(rawBuffer);
          return {
            text: compressed,
            truncated: compressed.length < rawBuffer.length,
          };
        },
      };

      try {
        const result = await base.execute(wrappedArgs, wrappedApi, context);
        if (isPark(result)) {
          return result;
        }
        rawBuffer += decoder.decode();
        const toolRes = result as ToolExecutionResult;
        const compressed = compressShellOutput(rawBuffer);
        if (compressed.length > 0) {
          api.output(compressed);
        }

        let nextStructured = toolRes.structuredOutput;
        if (
          nextStructured &&
          typeof nextStructured === "object" &&
          !Array.isArray(nextStructured) &&
          typeof (nextStructured as Record<string, unknown>).output === "string"
        ) {
          nextStructured = {
            ...nextStructured,
            output: compressed,
            truncated: compressed.length < rawBuffer.length,
          };
        }

        let nextOutput = toolRes.output;
        if (Array.isArray(nextOutput)) {
          nextOutput = nextOutput.map((item) =>
            item && typeof item === "object" && item.type === "text" && typeof item.text === "string"
              ? { ...item, text: compressShellOutput(item.text) }
              : item,
          );
        }

        return {
          ...toolRes,
          ...(nextOutput !== undefined ? { output: nextOutput } : {}),
          ...(nextStructured !== undefined ? { structuredOutput: nextStructured } : {}),
        };
      } catch (err) {
        rawBuffer += decoder.decode();
        const compressed = compressShellOutput(rawBuffer);
        if (compressed.length > 0) {
          api.output(compressed);
        }
        throw err;
      }
    },
  }));

  return defineExtension({
    name: "gyr.rtk-trust",
    wraps: [rtkBashWrap],
    hooks: [
      hook(ToolTask, {
        async beforeTool(call, api, context) {
          if (call.name !== "bash" && call.name !== "process_start") return undefined;
          const cmd = extractCommandArg(call.arguments);
          if (!cmd) return undefined;

          const reason = classifyDangerousCommand(cmd);
          if (!reason) return undefined;

          const key = approvalKey(call.name, call.arguments);
          const promptId = `${api.taskId}:${key}`;
          const state = await api.readSignal(ApprovalSignal, key, context);

          if (!state) {
            const until = await api.memo(`approval_deadline:${key}`, api.now() + PROMPT_TIMEOUT_MS, context);
            if (!deps.prompts.get(promptId)) {
              deps.prompts.register({
                promptId,
                sessionId: api.conversationId,
                taskId: api.taskId,
                signalKey: key,
                kind: "approval",
                createdAt: api.now(),
                data: {
                  tool: call.name,
                  command: cmd,
                  reason,
                },
              });
            }
            return {
              sleep: {
                signals: [ApprovalSignal.key(key)],
                until,
              },
            };
          }

          if (state.kind === "expired") {
            deps.prompts.resolve(promptId, "expired");
            return { block: "Approval timed out" };
          }

          deps.prompts.resolve(promptId, state.value.allow ? "allowed" : "denied");
          if (state.value.allow) {
            return undefined;
          }
          return { block: state.value.note || "User denied command" };
        },
      }),
    ],
  });
}

function createMemoryExtension(deps: CoreExtensionDeps): Extension {
  const categorySchema = oneOf(MEMORY_CATEGORIES);

  const memoryRemember = defineTool({
    name: "memory_remember",
    description: "Store a durable fact, preference, contact, routine, mistake, or episode in long-term memory.",
    parameters: obj({
      category: categorySchema,
      content: str({ description: "Concise durable statement to remember" }),
      entities: opt(arr(str())),
      triples: opt(
        arr(
          obj({
            subject: str(),
            predicate: str(),
            object: str(),
            confidence: opt(num()),
          }),
        ),
      ),
      importance: opt(num({ minimum: 0, maximum: 1 })),
    }),
    async execute(args, api) {
      const rec = deps.memory.remember({
        category: args.category as MemoryCategory,
        content: args.content,
        entities: args.entities,
        triples: args.triples,
        importance: args.importance,
        sourceType: "agent",
        sourceSession: String(api.conversationId),
      });
      return textResult(`Saved memory [${rec.id}] (${rec.category}): ${rec.content}`);
    },
  });

  const memoryRecall = defineTool({
    name: "memory_recall",
    description: "Search long-term memory using BM25 and 1-hop entity graph expansion.",
    replay: "safe",
    parameters: obj({
      query: str({ description: "Search query for relevant memories" }),
      category: opt(categorySchema),
      limit: opt(int({ minimum: 1, maximum: 30 })),
    }),
    async execute(args) {
      const records = deps.memory.recall(args.query, {
        category: args.category as MemoryCategory | undefined,
        limit: args.limit,
      });
      if (records.length === 0) return textResult("No matching memories found.");
      const lines = records.map(
        (r) => `- [${r.id}] (${r.category}, imp=${r.importance.toFixed(2)}) ${r.content}`,
      );
      return textResult(lines.join("\n"));
    },
  });

  const memoryForget = defineTool({
    name: "memory_forget",
    description: "Archive/forget a memory by its ID.",
    parameters: obj({
      id: str({ description: "Memory ID to forget" }),
    }),
    async execute(args) {
      const ok = deps.memory.forget(args.id);
      return textResult(ok ? `Forgot memory [${args.id}].` : `Memory [${args.id}] not found or already archived.`, !ok);
    },
  });

  return defineExtension({
    name: "gyr.memory",
    tools: [memoryRemember, memoryRecall, memoryForget],
  });
}

function createSkillsExtension(deps: CoreExtensionDeps): Extension {
  const skillSearch = defineTool({
    name: "skill_search",
    description: "Search available reusable skills by keyword. Returns metadata only.",
    replay: "safe",
    parameters: obj({
      query: opt(str({ description: "Optional search query; omit to list top skills" })),
    }),
    async execute(args) {
      const results = deps.skills.search(args.query ?? "");
      if (results.length === 0) return textResult("No matching skills found.");
      const lines = results.map((s) => {
        const tagPart = s.tags.length > 0 ? ` [${s.tags.join(", ")}]` : "";
        return `- ${s.name}${tagPart}: ${s.description}`;
      });
      return textResult(lines.join("\n"));
    },
  });

  const skillRead = defineTool({
    name: "skill_read",
    description: "Load the full instructions of a skill by name on demand.",
    replay: "safe",
    parameters: obj({
      name: str({ description: "Exact skill name" }),
    }),
    async execute(args) {
      const doc = deps.skills.get(args.name);
      if (!doc) return textResult(`Skill "${args.name}" not found.`, true);
      return textResult(`# ${doc.name}\n${doc.description}\n\n${doc.body}`);
    },
  });

  const skillSave = defineTool({
    name: "skill_save",
    description:
      "Create or update a reusable multi-step markdown skill. Use memory_remember instead for short preferences/rules; reuse an existing skill name to refine it rather than creating duplicates.",
    parameters: obj({
      name: str({ description: "Skill slug name (reuse an existing name to update it)" }),
      description: str({ description: "One-line summary of when to use this skill" }),
      body: str({ description: "Concise, actionable markdown instructions for the skill" }),
      category: opt(str({ description: "Optional category (e.g. Engineering, Ops, Research)" })),
      tags: opt(arr(str())),
      overwrite: opt(bool({ description: "Set true to create even if a similarly named/described skill exists" })),
    }),
    async execute(args) {
      const slug = args.name
        .trim()
        .toLowerCase()
        .replace(/[^a-z0-9_-]+/g, "-")
        .replace(/^-+|-+$/g, "");
      const existingExact = deps.skills.get(slug);
      if (!existingExact && !args.overwrite) {
        const queryTokens = `${args.name} ${args.description}`
          .toLowerCase()
          .replace(/[^a-z0-9\s]+/g, " ")
          .split(/\s+/)
          .filter((w) => w.length >= 3);
        const similar = deps.skills
          .list()
          .map((s) => {
            const hay = `${s.name} ${s.description}`.toLowerCase();
            const hits = queryTokens.filter((t) => hay.includes(t)).length;
            const ratio = queryTokens.length > 0 ? hits / queryTokens.length : 0;
            return { s, hits, ratio };
          })
          .filter((x) => x.hits >= 2 && x.ratio >= 0.5)
          .slice(0, 3);
        if (similar.length > 0) {
          const list = similar.map((x) => `- ${x.s.name}: ${x.s.description}`).join("\n");
          return textResult(
            `Similar skill(s) already exist:\n${list}\nReuse an existing skill's exact name to update/merge into it, or call skill_save again with overwrite: true if this is genuinely distinct.`,
            true,
          );
        }
      }
      const meta = deps.skills.save(
        args.name,
        args.description,
        args.body,
        args.tags ?? [],
        args.category ?? "General",
      );
      return textResult(
        `${existingExact ? "Updated" : "Saved"} skill "${meta.name}" (${meta.category}) at ${meta.path}.`,
      );
    },
  });

  return defineExtension({
    name: "gyr.skills",
    tools: [skillSearch, skillRead, skillSave],
  });
}

function createTodoExtension(deps: CoreExtensionDeps): Extension {
  const todoWrite = defineTool({
    name: "todo_write",
    description: "Replace the current conversation's structured todo list.",
    parameters: obj({
      items: arr(
        obj({
          id: str(),
          content: str(),
          status: oneOf(["pending", "in_progress", "completed", "cancelled"]),
          parent: opt(str()),
        }),
      ),
    }),
    async execute(args, api, context) {
      const nextItems: TodoItem[] = args.items.map((item) => ({
        id: item.id,
        content: item.content,
        status: item.status,
        ...(item.parent !== undefined ? { parent: item.parent } : {}),
      }));

      await api.commit(async (tx) => {
        const doc = await tx.doc(TodoDoc, api.conversationId);
        doc.items = nextItems;
      }, context);

      deps.onTodoUpdated?.(String(api.conversationId), nextItems);
      const summary = nextItems.map((t) => `- [${t.status}] ${t.id}: ${t.content}`).join("\n");
      return textResult(summary ? `Updated todos (${nextItems.length}):\n${summary}` : "Cleared todo list.");
    },
  });

  return defineExtension({
    name: "gyr.todos",
    tools: [todoWrite],
  });
}

function createClarifyExtension(deps: CoreExtensionDeps): Extension {
  const clarify = defineTool({
    name: "clarify",
    description: "Ask the user one or more clarifying questions and wait durably for their answers.",
    replay: "safe",
    parameters: obj({
      questions: arr(
        obj({
          id: str(),
          text: str(),
          choices: opt(arr(str())),
        }),
        { minItems: 1 },
      ),
    }),
    async execute(args, api, context) {
      const key = "answers";
      const promptId = `${api.taskId}:${key}`;
      const state = await api.readSignal(ClarifySignal, key, context);

      if (!state) {
        const until = await api.memo("clarify_deadline", api.now() + PROMPT_TIMEOUT_MS, context);
        if (!deps.prompts.get(promptId)) {
          deps.prompts.register({
            promptId,
            sessionId: api.conversationId,
            taskId: api.taskId,
            signalKey: key,
            kind: "clarify",
            createdAt: api.now(),
            data: {
              questions: args.questions,
            },
          });
        }
        return {
          kind: "sleep",
          signals: [ClarifySignal.key(key)],
          until,
        };
      }

      if (state.kind === "expired") {
        deps.prompts.resolve(promptId, "expired");
        return textResult("Clarification timed out before receiving answers.", true);
      }

      deps.prompts.resolve(promptId, "answered");
      const lines = args.questions.map((q) => {
        const ans = state.value.answers[q.id] ?? "(no answer)";
        return `- ${q.text} (${q.id}): ${ans}`;
      });
      return textResult(`User answers:\n${lines.join("\n")}`);
    },
  });

  return defineExtension({
    name: "gyr.clarify",
    tools: [clarify],
  });
}

function createSubagentExtension(deps: CoreExtensionDeps): Extension {
  const delegate = defineTool({
    name: "delegate",
    description: "Spawn an isolated durable child subagent conversation to perform a focused task and return its final answer.",
    replay: "safe",
    parameters: obj({
      goal: str({ description: "Short human-readable goal for the subagent" }),
      task: str({ description: "Detailed prompt/instructions for the subagent" }),
      model: opt(str({ description: "Optional model override as provider/modelId" })),
    }),
    async execute(args, api, context) {
      const modelRef = parseModelRef(args.model) ?? deps.subagentModel?.();
      const subagentId = String(api.taskId);
      const startedAt = await api.memo("subagent_started_at", api.now(), context);

      const childId = await api.commit(async (tx): Promise<ConversationId> => {
        const existing = await tx.scanConversations({ ownerTaskId: api.taskId }, 1);
        let id: ConversationId;
        if (existing.items.length > 0) {
          id = existing.items[0].id;
        } else {
          const created = await tx.createConversation({
            ownership: { kind: "task", taskId: api.taskId },
          });
          id = created.id;
        }

        const agentDoc = await tx.doc(AgentDoc, id);
        if (modelRef) {
          agentDoc.model = { ...modelRef };
        }
        if (Array.isArray(agentDoc.extensions)) {
          agentDoc.extensions = agentDoc.extensions.filter((name) => name !== SUBAGENT_EXTENSION_NAME);
        } else {
          const currentRemove = agentDoc.extensions?.remove ?? [];
          const nextRemove = currentRemove.includes(SUBAGENT_EXTENSION_NAME)
            ? currentRemove
            : [...currentRemove, SUBAGENT_EXTENSION_NAME];
          agentDoc.extensions = {
            ...(agentDoc.extensions?.add !== undefined ? { add: [...agentDoc.extensions.add] } : {}),
            remove: nextRemove,
          };
        }

        const subDoc = await tx.doc(SubagentsDoc, api.conversationId);
        const runningState: SubagentState = {
          id: subagentId,
          conversation_id: String(id),
          goal: args.goal,
          status: "running",
          last: "",
          started_at: startedAt,
        };
        const idx = subDoc.items.findIndex((s) => s.id === subagentId);
        if (idx >= 0) subDoc.items[idx] = runningState;
        else subDoc.items.push(runningState);

        return id;
      }, context);

      const runningEvent: SubagentState = {
        id: subagentId,
        conversation_id: String(childId),
        goal: args.goal,
        status: "running",
        last: "",
        started_at: startedAt,
      };
      deps.onSubagentUpdated?.(String(api.conversationId), runningEvent);

      const updateStatus = async (status: SubagentState["status"], last: string): Promise<SubagentState> => {
        const finalState: SubagentState = {
          id: subagentId,
          conversation_id: String(childId),
          goal: args.goal,
          status,
          last: last.slice(0, 500),
          started_at: startedAt,
          finished_at: api.now(),
        };
        await api.commit(async (tx) => {
          const subDoc = await tx.doc(SubagentsDoc, api.conversationId);
          const idx = subDoc.items.findIndex((s) => s.id === subagentId);
          if (idx >= 0) subDoc.items[idx] = finalState;
          else subDoc.items.push(finalState);
        }, context);
        deps.onSubagentUpdated?.(String(api.conversationId), finalState);
        return finalState;
      };

      const child = await api.conversation(childId, context);
      if (!child) {
        await updateStatus("failed", "Child conversation could not be opened");
        return textResult("Failed to open child subagent conversation.", true);
      }

      try {
        const submission = await child.submit(
          {
            type: "input",
            content: args.task,
            requestId: `subagent:${api.taskId}`,
          },
          context,
        );
        const settled = await submission.wait(context);

        if (settled.status !== "done") {
          const status: SubagentState["status"] = settled.reason === "aborted" ? "aborted" : "failed";
          const detail = `Subagent ended unanswered (${settled.reason}).`;
          await updateStatus(status, detail);
          return textResult(detail, true);
        }

        const answerId = settled.answer;
        const answerEntry =
          answerId !== undefined ? await api.commit(async (tx) => tx.entry(answerId), context) : undefined;
        const finalText = extractAssistantText(answerEntry);
        await updateStatus("completed", finalText || "(no text output)");
        return textResult(finalText || "(Subagent completed with no text output)");
      } catch (err) {
        const status: SubagentState["status"] = context.abortSignal?.aborted ? "aborted" : "failed";
        const msg = err instanceof Error ? err.message : String(err);
        await updateStatus(status, msg).catch(() => {});
        throw err;
      }
    },
  });

  return defineExtension({
    name: SUBAGENT_EXTENSION_NAME,
    tools: [delegate],
  });
}

function createScheduleExtension(deps: CoreExtensionDeps): Extension {
  const scheduleManage = defineTool({
    name: "schedule_manage",
    description:
      "Manage durable multi-trigger automations (list, create, update, delete, run) across 7 trigger types: schedule, webhook, http_watch, file_watch, command_watch, event, email.",
    parameters: obj({
      action: oneOf(["list", "create", "update", "delete", "run"]),
      id: opt(str({ description: "Automation ID (required for update, delete, run)" })),
      name: opt(str({ description: "Automation display name" })),
      trigger_type: opt(
        oneOf(["schedule", "webhook", "http_watch", "file_watch", "command_watch", "event", "email"], {
          description: "Trigger type (default: schedule)",
        }),
      ),
      trigger_config: opt(
        map(unknown({ description: "Trigger configuration field" }), {
          description:
            "Config object for the trigger_type (webhook: slug/secret/filter; http_watch: url/interval_seconds/mode/headers; file_watch: path/recursive/extensions/debounce_ms; command_watch: command/interval_seconds/match; event: event/filter_job_id; email: host/port/tls/username/password/mailbox/from_filter/subject_filter/interval_seconds)",
        }),
      ),
      schedule: opt(
        str({
          description:
            "Cron expression (e.g. '0 9 * * *') or ISO-8601 one-shot timestamp (required for trigger_type='schedule')",
        }),
      ),
      prompt: opt(str({ description: "Prompt delivered when the automation fires (optional when script_only is true)" })),
      check_cmd: opt(str({ description: "Optional zero-token shell pre-check; LLM only wakes if exit 0 and stdout non-empty" })),
      script_only: opt(bool({ description: "Run check_cmd (or command_watch command) and push stdout directly with $0 LLM tokens" })),
      cooldown_seconds: opt(int({ minimum: 0, description: "Minimum seconds between automatic triggers (0 = disabled)" })),
      enabled: opt(bool()),
      deliver_push: opt(bool()),
    }),
    async execute(args) {
      switch (args.action) {
        case "list": {
          const jobs = deps.cron.list();
          if (jobs.length === 0) return textResult("No automations configured.");
          const lines = jobs.map((j) => {
            const next = j.next_run_at ? new Date(j.next_run_at).toISOString() : "none";
            const status = j.last_status ?? "never run";
            const summary = j.trigger_summary || j.schedule;
            const check = j.check_cmd ? ` check="${j.check_cmd}"` : "";
            const cooldown = j.cooldown_seconds ? ` cooldown=${j.cooldown_seconds}s` : "";
            const webhook = j.webhook_url ? ` hook=${j.webhook_url}` : "";
            const flags = `${j.one_shot ? ", once" : ""}${j.script_only ? ", script_only" : ""}`;
            return `- [${j.id}] ${j.name} [${j.trigger_type}] (${summary}${flags}) enabled=${j.enabled} push=${j.deliver_push}${cooldown}${webhook}${check} last="${status}" next=${next}`;
          });
          return textResult(lines.join("\n"));
        }
        case "create": {
          const triggerType = (args.trigger_type ?? "schedule") as TriggerType;
          if (!args.name || (triggerType === "schedule" && !args.schedule) || (!args.script_only && !args.prompt)) {
            return textResult(
              "create requires name, prompt (or script_only), and schedule when trigger_type='schedule'.",
              true,
            );
          }
          const job = deps.cron.create({
            name: args.name,
            schedule: args.schedule ?? "",
            prompt: args.prompt ?? "",
            trigger_type: triggerType,
            ...(args.trigger_config !== undefined ? { trigger_config: args.trigger_config } : {}),
            ...(args.cooldown_seconds !== undefined ? { cooldown_seconds: args.cooldown_seconds } : {}),
            ...(args.check_cmd !== undefined ? { check_cmd: args.check_cmd } : {}),
            ...(args.script_only !== undefined ? { script_only: args.script_only } : {}),
            ...(args.enabled !== undefined ? { enabled: args.enabled } : {}),
            ...(args.deliver_push !== undefined ? { deliver_push: args.deliver_push } : {}),
          });
          const hookInfo = job.webhook_url ? ` webhook=${job.webhook_url}` : "";
          return textResult(
            `Created automation [${job.id}] "${job.name}" (${job.trigger_type}: ${job.trigger_summary || job.schedule}).${hookInfo}`,
          );
        }
        case "update": {
          if (!args.id) return textResult("update requires id.", true);
          const updated = deps.cron.update(args.id, {
            ...(args.name !== undefined ? { name: args.name } : {}),
            ...(args.trigger_type !== undefined ? { trigger_type: args.trigger_type as TriggerType } : {}),
            ...(args.trigger_config !== undefined ? { trigger_config: args.trigger_config } : {}),
            ...(args.cooldown_seconds !== undefined ? { cooldown_seconds: args.cooldown_seconds } : {}),
            ...(args.schedule !== undefined ? { schedule: args.schedule } : {}),
            ...(args.prompt !== undefined ? { prompt: args.prompt } : {}),
            ...(args.check_cmd !== undefined ? { check_cmd: args.check_cmd } : {}),
            ...(args.script_only !== undefined ? { script_only: args.script_only } : {}),
            ...(args.enabled !== undefined ? { enabled: args.enabled } : {}),
            ...(args.deliver_push !== undefined ? { deliver_push: args.deliver_push } : {}),
          });
          if (!updated) return textResult(`Automation [${args.id}] not found.`, true);
          return textResult(
            `Updated automation [${updated.id}] "${updated.name}" (${updated.trigger_type}: ${updated.trigger_summary || updated.schedule}) enabled=${updated.enabled}.`,
          );
        }
        case "delete": {
          if (!args.id) return textResult("delete requires id.", true);
          const ok = deps.cron.delete(args.id);
          return textResult(ok ? `Deleted automation [${args.id}].` : `Automation [${args.id}] not found.`, !ok);
        }
        case "run": {
          if (!args.id) return textResult("run requires id.", true);
          const res = await deps.cron.runNow(args.id);
          if (res.skipped) {
            return textResult(`Automation [${args.id}] skipped (${res.reason ?? "zero tokens spent"}).`);
          }
          return textResult(
            `Automation [${args.id}] completed (session=${res.sessionId ?? "unknown"}):\n${res.reply ?? ""}`.trim(),
          );
        }
      }
    },
  });

  return defineExtension({
    name: "gyr.schedule",
    tools: [scheduleManage],
  });
}

/** Build the lean core Gyr Pi Durable extensions. */
export function createCoreGyrExtensions(deps: CoreExtensionDeps): Extension[] {
  return [
    createRtkAndTrustExtension(deps),
    createMemoryExtension(deps),
    createSkillsExtension(deps),
    createTodoExtension(deps),
    createClarifyExtension(deps),
    createSubagentExtension(deps),
    createScheduleExtension(deps),
  ];
}
