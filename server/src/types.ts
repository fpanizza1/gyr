import type { ModelThinkingLevel } from "@earendil-works/pi-ai";
import type { ModelRef } from "@earendil-works/pi-durable";

export interface AttachmentRecord {
  id: string;
  name: string;
  mime: string;
  size: number;
  kind: "image" | "file";
  path: string;
}

export interface SessionSummary {
  id: string;
  title: string;
  preview: string;
  archived: boolean;
  running: boolean;
  provider?: string;
  model?: string;
  effort?: ModelThinkingLevel;
  updated_at: number;
  created_at: number;
}

export interface TranscriptItem {
  entry_id: string;
  kind: "user" | "assistant" | "tool" | "notice" | "compaction";
  text?: string;
  thinking?: string;
  files?: string[];
  steered?: boolean;
  tool_call_id?: string;
  tool_name?: string;
  tool_context?: string;
  tool_summary?: string;
  tool_error?: boolean;
  done?: boolean;
  timestamp: number;
}

export interface TodoItem {
  id: string;
  content: string;
  status: "pending" | "in_progress" | "completed" | "cancelled";
  parent?: string;
}

export interface SubagentState {
  id: string;
  conversation_id: string;
  goal: string;
  status: "running" | "completed" | "failed" | "aborted";
  last: string;
  started_at: number;
  finished_at?: number;
}

export type BtwThread = {
  id: string;
  question: string;
  answer: string;
  status: "running" | "completed" | "aborted" | "failed";
  error?: string;
  started_at: number;
  finished_at?: number;
};

export interface ContextUsage {
  used: number;
  window: number;
  percent: number;
}

export type TriggerType =
  | "schedule"
  | "webhook"
  | "http_watch"
  | "file_watch"
  | "command_watch"
  | "event"
  | "email";

export interface CronJob {
  id: string;
  name: string;
  schedule: string;
  prompt: string;
  check_cmd?: string;
  script_only?: boolean;
  one_shot?: boolean;
  enabled: boolean;
  deliver_push: boolean;
  model?: ModelRef;
  last_run_at?: number;
  last_status?: string;
  last_session_id?: string;
  next_run_at?: number;
  created_at: number;
  trigger_type: TriggerType;
  trigger_config?: Record<string, unknown>;
  trigger_summary?: string;
  cooldown_seconds?: number;
  webhook_url?: string;
  webhook_secret?: string;
  /** Rows in this automation's run history (`cron.runs`). */
  run_count?: number;
}

export type ProjectStatus = "active" | "paused" | "completed" | "archived";

export interface ProjectRecord {
  id: string;
  slug: string;
  name: string;
  description: string;
  status: ProjectStatus;
  folder: string;
  archived: boolean;
  session_ids: string[];
  created_at: number;
  updated_at: number;
}

export interface ServerEvent {
  type: string;
  session_id?: string;
  payload: Record<string, unknown>;
}
