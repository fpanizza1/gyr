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
