# Gyr

Fast, lightweight, crash-durable personal AI agent built on **Pi Durable** (`@earendil-works/pi-durable` + `@earendil-works/pi-ai`) and **Node.js 24** (`node:sqlite` WAL), paired with its own native GPU app (**Rune**, desktop + Android).

## Layout

- `server/` — Node 24 TypeScript durable agent backend:
  - `@earendil-works/pi-durable` + `@earendil-works/pi-ai` over embedded `node:sqlite` WAL (zero external DB daemon)
  - All 9 provider ecosystems (Anthropic, OpenAI/Codex, Google/Vertex, OpenRouter, DeepSeek, OpenCode, Kimi/Moonshot, GLM/Z.AI, plus local Ollama/vLLM/llama.cpp discovery) + cheap-model background routing
  - Hybrid Mnemosyne + Nod SQLite memory (FTS5 BM25 + 1-hop entity/relation graph + injection-safe direct-user capture + cheap-model `sleep` consolidation)
  - Lean core tools (`read`/`write`/`edit`, `bash` wrapped with `rtk` output compression + Trust Gate approvals, `rg` search, `web_search` + local `defuddle` `web_fetch`, `todo_write`, parked `clarify`, durable `delegate` subagents, `schedule_manage`) plus a sandboxed `codemode` tool for cheap multi-step tool scripts (direct tools remain available)
  - Deferred BM25 `tool_search` for lazy-loaded `agent-browser` (`--engine lightpanda` with Chrome fallback), persistent background processes, and `@modelcontextprotocol/sdk` MCP servers
  - Durable self-wakeup cron scheduler with zero-token `check_cmd` pre-filtering
  - Zero-knowledge encrypted push notifications (AES-256-GCM + `zlib`)
- `app/` — Native GPU desktop & Android client built on Rune, speaking Gyr's clean v1 JSON-RPC WebSocket + HTTP protocol (`app.gyr`, installs cleanly alongside Talaria with its own `%APPDATA%\gyr` / `~/.config/gyr` settings)
- `docs/protocol.md` — Clean v1 WebSocket + HTTP protocol shared between `server/` and `app/`

## Creating automations

Open **Automations → Plan automation**, describe what you want and choose **Continue in chat**. Gyr starts a new conversation to clarify the trigger, task and delivery. It asks you to review the setup before saving it. Return to **Automations** to see the job, pause it or inspect its runs.

You can also ask directly in any chat, for example, “Every Monday at 9 AM server time, send me a push notification to review my weekly plan.”

## Project planning with Wayfinder

Update the server and client together. In **Projects**, open a project, choose **Wayfinder**, describe a rough idea and select **Start Wayfinder**. For example, “Help us decide how to export monthly reports.”

1. Open **Review** under **Needs attention** and answer the question about the outcome you want. Wayfinder can ask follow-up questions before charting a map.
2. Review the destination, open decisions, prerequisites, unresolved areas and scope exclusions. Choose **Continue Wayfinder** to take the first ready question. Each session can resolve one decision. Research and local investigations can finish independently. Preference and prototype discussions require your input.
3. When all decisions and uncertainties are settled, open **Plan ready** with **Review** to read the handoff. Implementation is a separate step.

This adapts [Matt Pocock’s Wayfinder](https://github.com/mattpocock/skills/blob/main/skills/engineering/wayfinder/SKILL.md) to Gyr’s local project board. Sessions can read files and search the web. They create no GitHub issues or branches. Prototypes are discussed as text sketches. No separate skill installation is needed.

**Memory & limits** controls shared notes, the daily project budget (500,000 tokens by default, resets at midnight UTC) and concurrency across maps. Each map starts with 150,000 tokens. Paused and blocked maps consume no tokens. Previously saved execution goals retain their schedules, permissions and review controls.

## Quick Start

### 1. Server

```bash
cd server
npm install
cp .env.example .env
# Set GYR_KEY in .env. Provider API keys are optional with ChatGPT sign-in.
npm run dev
```

### 2. Native App

```bash
cd app
cargo run --release
```

Connect to `http://127.0.0.1:9130` (or `http://homelab.lan:9130`) with your `GYR_AUTH_TOKEN` (or `GYR_AUTH_USER`/`GYR_AUTH_PASS`), or override via `GYR_URL` and `GYR_TOKEN`.

### Use a ChatGPT subscription

In **Settings → Models and providers**, select **Providers** (or **Add a provider** if none are configured) and search for **ChatGPT**. Choose **Add** or **Edit** on **OpenAI** for ChatGPT plan usage or **OpenAI Codex** for Codex models. Select **Sign in with ChatGPT → Open browser**, then approve access. Choose an available model in the chat picker. Eligibility and usage limits depend on your plan.

Pi listens for the browser redirect on loopback port 1455 for up to five minutes. If your browser runs on another device and the last page cannot connect, paste the full redirect URL into Gyr's sign-in form and select **Finish sign-in**. Keep that URL private.

Only connect a server you trust. Gyr stores and refreshes credentials in the server's `credentials.json`. All clients and background jobs using that provider share its allowance. Signing in under **OpenAI** replaces any saved OpenAI API key. **OpenAI Codex** has a separate credential. Use **Remove** to disconnect a provider.

### Updating a server checkout

```bash
scripts/update-server.sh   # git pull, npm ci, build, restart gyr.service
```

### 3. Live Protocol Probe

```bash
cd app
cargo run --example probe -- http://127.0.0.1:9130 <token> [--write]
```
