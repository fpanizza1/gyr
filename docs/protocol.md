# Gyr Wire Protocol (v1)

Clean JSON-RPC 2.0 over WebSocket (`/api/ws`) + minimal HTTP endpoints for binary uploads/downloads and encrypted push registration. Designed specifically for **Gyr**'s durable tree-structured sessions and native Rune app (desktop + Android).

## Authentication

Every HTTP request and WebSocket upgrade authenticates via one of:
- **Bearer / Token:** `Authorization: Bearer <token>`, `X-Gyr-Token: <token>`, or `?token=<token>` (WebSocket).
- **Basic Auth (optional):** `Authorization: Basic ...` when `GYR_AUTH_USER` / `GYR_AUTH_PASS` are configured.

Cloudflare Access headers (`CF-Access-Client-Id`, `CF-Access-Client-Secret`) pass through transparently when deployed behind Zero Trust.

---

## WebSocket: `GET /api/ws`

Client → Server requests use standard JSON-RPC 2.0:
```json
{ "jsonrpc": "2.0", "id": 1, "method": "session.list", "params": {} }
```

Server → Client replies:
```json
{ "jsonrpc": "2.0", "id": 1, "result": { ... } }
{ "jsonrpc": "2.0", "id": 1, "error": { "code": -32000, "message": "..." } }
```

Server → Client live events (notifications, no `id`):
```json
{ "jsonrpc": "2.0", "method": "event", "params": { "type": "turn.delta", "session_id": "...", "payload": { ... } } }
```

### Key Design Improvements over Hermes Protocol
1. **Single permanent `session_id`:** No runtime-ID vs stored-ID mapping table.
2. **Atomic tree operations:** `turn.submit` with `edit_entry_id`, `session.rewind`, and `session.fork` map directly to Pi Durable conversation branches—no fragile multi-call undo loops.
3. **Resync on reconnect:** `session.get` returns the full committed transcript, active todos, subagents, pending approval/clarify prompts, and live running state in one call.
4. **Fenced turns:** Every turn carries a monotonic `fence_token`; stopped or superseded turns can never emit stale deltas or commit late writes.

---

### RPC Methods

#### Sessions
- `session.list` `{ archived?: boolean, limit?: number }` → `{ sessions: SessionSummary[] }`
- `session.create` `{ title?: string, provider?: string, model?: string, effort?: string | null }` → `{ session: SessionSummary }`
- `session.get` `{ session_id: string }` → `{ session, items: TranscriptItem[], todos, subagents, btw, pending_prompts, context, running }`
- `session.update` `{ session_id: string, title?: string, archived?: boolean, provider?: string, model?: string, effort?: string | null }` → `{ session }`
- `session.delete` `{ session_id: string }` → `{ ok: true }`
- `session.search` `{ query: string, limit?: number }` → `{ matches: SearchMatch[] }`
- `session.rewind` `{ session_id: string, entry_id: string }` → `{ ok: true, restored_text?: string }`
- `session.fork` `{ session_id: string, entry_id: string, title?: string }` → `{ session: SessionSummary }`

#### Turns & Live Control
- `turn.submit` `{ session_id: string, text: string, attachments?: string[], edit_entry_id?: string }` → `{ turn_id: string, fence_token: number }`
- `turn.steer` `{ session_id: string, text: string, subagent_id?: string }` → `{ ok: true }` — injects guidance into the running turn at the next safe boundary (or starts a normal turn if the chat went idle). Marked with `steered: true` in the transcript.
- `turn.stop` `{ session_id: string, subagent_id?: string }` → `{ ok: true }`
- `btw.ask` `{ session_id: string, text: string }` → `{ side_id: string }` — starts an isolated, read-only side conversation while the main turn continues.
- `btw.stop` `{ session_id: string, side_id: string }` → `{ ok: true }` — stops only that side question.
- `prompt.respond` `{ prompt_id: string, decision: string | Record<string, string> }` → `{ ok: true }`

#### Server self-update
- `server.update.check` `{}` → `{ current: string, release: ServerUpdateRelease | null }`
- `server.update.apply` `{}` → `{ ok: true, message: string }` — starts an incremental git update/rebuild/restart in a separate user systemd unit; the server will briefly restart and clients reconnect.

#### Models
- `model.list` `{}` → `{ providers: ProviderInfo[], catalog: ProviderCatalogEntry[], default: ModelRef, cheap: ModelRef }`
  - Each provider's `effort_levels` maps reasoning model IDs to supported effort strings. Hide the picker when fewer than two levels are available.
  - Session summaries include `effort`. Changing models resets it unless explicitly set. Send `null` to reset. Pi reports the reset state as `off`, which means provider default when the model requires reasoning.
- `provider.list` returns the catalog under `providers`. Entries with `chatgpt_login: true` support browser sign-in. Only offer a key field for `kind: "api_key"` or `"local"`.
- `provider.login` `{ provider: "openai" | "openai-codex" }` stays pending while the requesting connection receives a private `provider.login.url` notification with `{ provider, url }`. Open the URL in the user's browser. Success returns the refreshed model list and `ok: true`.
- If loopback cannot complete, send `provider.login.submit` with `{ url }` containing the full redirect. Send `provider.login.cancel` with `{}` to stop. Both can be notifications on the initiating socket. Disconnect or a five-minute timeout also ends sign-in. Keep sign-in URLs out of logs.
- `provider.set` `{ provider, api_key?, base_url?, models?, adopt_external? }` and `provider.remove` `{ provider }` return the refreshed model list and `ok: true`.

#### Scheduled Jobs (Self-Wakeup)
- `cron.list` `{}` → `{ jobs: CronJob[] }`
- `cron.create` `{ name: string, schedule: string, prompt: string, check_cmd?: string, deliver_push?: boolean, model?: ModelRef }` → `{ job: CronJob }`
- `cron.update` `{ id: string, enabled?: boolean, name?: string, schedule?: string, prompt?: string, check_cmd?: string, deliver_push?: boolean }` → `{ job: CronJob }`
- `cron.run` `{ id: string }` → `{ session_id: string, skipped: boolean, reply: string }`
- `cron.runs` `{ id: string, limit?: number }` → `{ runs: CronRun[] }`, newest first, at most 200 rows kept per automation. A `CronRun` is `{ id, job_id, started_at, status, detail?, session_id?, source? }`: `status` is `ok`, `ok (script_only)`, `skipped (…)`, `baseline`, or `error: …`; `detail` holds the run output (or the reply of an agent run, clipped); `session_id` links the run chat when one exists; `source` names the trigger (`schedule`, `manual`, `webhook`, `event`, `http_watch`, `command_watch`, `file_watch`, `email`). Every `CronJob` carries `run_count`. Older servers answer with an unknown-method error, so fall back to run chats.
- `cron.delete` `{ id: string }` → `{ ok: true }`

#### Skills & Memory
- `skill.list` `{}` → `{ repo: string, skills: SkillMeta[] }`
- `skill.toggle` `{ name: string, enabled: boolean }` → `{ repo: string, skills: SkillMeta[] }`
- `skill.catalog` `{ query?: string, force?: boolean }` → `{ repo: string, skills: CatalogSkill[] }`
- `skill.install` `{ identifier: string }` → `{ ok: true, skill: SkillMeta, skills: SkillMeta[] }`
- `skill.uninstall` `{ name: string }` → `{ ok: boolean, skills: SkillMeta[] }`
- `memory.search` `{ query: string, category?: string, limit?: number }` → `{ memories: MemoryItem[] }`
- `memory.consolidate` `{}` → `{ ok: true, consolidated: number }`

#### Heartbeat
- `ping` `{}` → `{ pong: number }`

---

### Server Events (`method: "event"`)

| Event `type` | Payload |
| :--- | :--- |
| `sessions.changed` | `{ session_id?: string, reason: string }` |
| `turn.start` | `{ turn_id, fence_token, entry_id }` |
| `turn.steered` | `{ turn_id, text }` |
| `btw.start` | `{ side_id, question }` |
| `btw.delta` | `{ side_id, delta }` |
| `btw.done` | `{ side_id, text, status }` |
| `btw.error` | `{ side_id, message }` |
| `turn.delta` | `{ turn_id, delta }` |
| `turn.thinking` | `{ turn_id, delta }` |
| `turn.done` | `{ turn_id, entry_id, text, usage, context }` |
| `turn.error` | `{ turn_id, message }` |
| `tool.start` | `{ turn_id, tool_call_id, name, context }` |
| `tool.update` | `{ turn_id, tool_call_id, summary }` |
| `tool.done` | `{ turn_id, tool_call_id, summary, error?: boolean }` |
| `todo.updated` | `{ todos: TodoItem[] }` |
| `subagent.updated` | `{ subagent: SubagentState }` |
| `prompt.requested` | `{ prompt_id, kind: "approval" \| "clarify", data }` |
| `prompt.resolved` | `{ prompt_id, outcome }` |
| `cron.changed` | `{ job_id?: string }` |

---

## HTTP Endpoints

- `GET /api/health` → `{ ok: true, name: "gyr", version, uptime_s }`
- `POST /api/uploads` — Raw binary (`X-Filename`, `Content-Type`) or JSON base64 (`{ filename, mime?, content_base64 }`), max 25 MB → `{ id, name, mime, size, kind: "image" | "file", path }`
- `GET /api/files?path=<encoded>` — Streams a file for inline `MEDIA:<path>` download (restricted to workspace/data/home allowed roots; sets RFC 5987 `Content-Disposition`)
- `GET /api/files/:id` — Streams a previously uploaded or generated artifact by ID
- `POST /api/push/register` (also aliased at `POST /api/plugins/talaria/register`) — `{ device, token, key, name }` (32-byte base64 AES-256-GCM key for zero-knowledge push via relay)
- `DELETE /api/push/register/:device` — Removes a registered phone

## Project planning

A project returned by `project.list` includes a `board` with `goals`, shared `memory`, `parallel`, `daily`, UTC `day`, `used` tokens and up to 150 newest-first `history` records (millisecond timestamp, goal ID, text and token delta). Older servers omit this field. Refresh after a `projects.changed` event.

`goal.command` takes `project_id` and one of these actions. The response contains the updated `board`.

| action | Additional parameters |
| --- | --- |
| wayfinder | Required idea (1–2,000 characters). Starts a read-only planning session. |
| settings | Optional memory (8,000 characters), parallel (1–4), daily (tokens). |
| pause / cancel | goal_id |
| resume | goal_id, optional answer and replacement lifetime budget |
| approve | goal_id of a proposed follow-up |

Manual `create` is retired. Wayfinder entries have a `map` with destination, notes, tickets, fog, excluded, question and dialogue. Ticket titles are unique within the map. Each ticket has a kind, prerequisite titles in `requires` and an optional resolution. A pending question requires an answer on resume. Resume a paused map to take the first ready ticket or clarify remaining fog. A completed map is a planning handoff. It never enters work or verification. Existing execution goals have no map.

Goal status is proposed, waiting, queued, running, paused, blocked, completed or cancelled. Phase is plan, work or verify. The checkpoint, evidence, note, current session ID, completed run count and token usage persist in the project database. Higher priority runs first. Simple work can use the configured cheap model. Planning and verification use the default model.
