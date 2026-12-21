import { existsSync, readFileSync } from "node:fs";
import { defineExtension, defineTool, type Extension } from "@earendil-works/pi-durable";
import { map, obj, opt, str, unknown } from "@earendil-works/pi-schema";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { StreamableHTTPClientTransport } from "@modelcontextprotocol/sdk/client/streamableHttp.js";
import type { GyrConfig } from "../config.js";
import type { SecretVault } from "../vault.js";

const MAX_MCP_OUTPUT_CHARS = 16_000;

export interface McpServerConfig {
  command?: string;
  args?: string[];
  env?: Record<string, string>;
  url?: string;
  headers?: Record<string, string>;
}

interface McpConfigFile {
  servers?: Record<string, McpServerConfig>;
}

interface ConnectedServer {
  client: Client;
  transport: StdioClientTransport | StreamableHTTPClientTransport;
}

export class McpManager {
  readonly #config: GyrConfig;
  readonly #vault: SecretVault;
  #connections = new Map<string, ConnectedServer>();
  #connecting = new Map<string, Promise<Client>>();

  constructor(config: GyrConfig, vault: SecretVault) {
    this.#config = config;
    this.#vault = vault;
  }

  #readServers(): Record<string, McpServerConfig> {
    if (!existsSync(this.#config.mcpConfigPath)) return {};
    try {
      const parsed = JSON.parse(readFileSync(this.#config.mcpConfigPath, "utf8")) as McpConfigFile;
      if (!parsed || typeof parsed !== "object" || !parsed.servers || typeof parsed.servers !== "object") {
        return {};
      }
      return parsed.servers;
    } catch (err) {
      throw new Error(
        `Failed to parse MCP config at ${this.#config.mcpConfigPath}: ${err instanceof Error ? err.message : String(err)}`,
      );
    }
  }

  #interpolateRecord(record?: Record<string, string>): Record<string, string> {
    const out: Record<string, string> = {};
    if (!record) return out;
    for (const [k, v] of Object.entries(record)) {
      if (typeof v === "string") {
        out[k] = this.#vault.interpolate(v);
      }
    }
    return out;
  }

  #sanitizedEnvStrings(): Record<string, string> {
    const out: Record<string, string> = {};
    for (const [k, v] of Object.entries(this.#vault.sanitizedShellEnv())) {
      if (v !== undefined) out[k] = v;
    }
    return out;
  }

  async getClient(serverName: string): Promise<Client> {
    const existing = this.#connections.get(serverName);
    if (existing) return existing.client;

    const inflight = this.#connecting.get(serverName);
    if (inflight) return inflight;

    const servers = this.#readServers();
    const serverCfg = servers[serverName];
    if (!serverCfg) {
      const available = Object.keys(servers);
      throw new Error(
        `MCP server "${serverName}" is not configured in ${this.#config.mcpConfigPath}.` +
          (available.length ? ` Available: ${available.join(", ")}` : ""),
      );
    }

    const promise = (async (): Promise<Client> => {
      let transport: StdioClientTransport | StreamableHTTPClientTransport;
      if (serverCfg.url) {
        const headers = this.#interpolateRecord(serverCfg.headers);
        transport = new StreamableHTTPClientTransport(new URL(serverCfg.url), {
          requestInit: Object.keys(headers).length ? { headers } : undefined,
        });
      } else if (serverCfg.command) {
        const env = {
          ...this.#sanitizedEnvStrings(),
          ...this.#interpolateRecord(serverCfg.env),
        };
        transport = new StdioClientTransport({
          command: serverCfg.command,
          args: serverCfg.args ?? [],
          env,
          stderr: "pipe",
        });
      } else {
        throw new Error(`MCP server "${serverName}" must specify either "command" (stdio) or "url" (HTTP).`);
      }

      const client = new Client({ name: "gyr", version: "0.0.1" });
      try {
        await client.connect(transport);
        this.#connections.set(serverName, { client, transport });
        transport.onclose = () => {
          if (this.#connections.get(serverName)?.transport === transport) {
            this.#connections.delete(serverName);
          }
        };
        return client;
      } catch (err) {
        await transport.close().catch(() => {});
        throw err;
      } finally {
        this.#connecting.delete(serverName);
      }
    })();

    this.#connecting.set(serverName, promise);
    return promise;
  }

  listServers(): Array<{ name: string; transport: "stdio" | "http" | "invalid"; connected: boolean }> {
    const servers = this.#readServers();
    return Object.entries(servers).map(([name, cfg]) => ({
      name,
      transport: cfg.url ? "http" : cfg.command ? "stdio" : "invalid",
      connected: this.#connections.has(name),
    }));
  }

  async listTools(serverName: string): Promise<Array<{ name: string; description: string; params: string }>> {
    const client = await this.getClient(serverName);
    const res = await client.listTools();
    return res.tools.map((t) => {
      const props = Object.keys((t.inputSchema as { properties?: Record<string, unknown> })?.properties ?? {});
      const required = new Set((t.inputSchema as { required?: string[] })?.required ?? []);
      const params = props.map((p) => (required.has(p) ? p : `${p}?`)).join(", ");
      return {
        name: t.name,
        description: (t.description ?? "").trim().split(/\r?\n/)[0] ?? "",
        params,
      };
    });
  }

  async callTool(
    serverName: string,
    toolName: string,
    args?: Record<string, unknown>,
  ): Promise<{ text: string; isError: boolean }> {
    const client = await this.getClient(serverName);
    try {
      const res = await client.callTool({ name: toolName, arguments: args ?? {} });
      const parts: string[] = [];

      if ("content" in res && Array.isArray(res.content)) {
        for (const item of res.content) {
          if (item.type === "text") {
            parts.push(item.text);
          } else if (item.type === "resource") {
            const r = item.resource;
            parts.push("text" in r ? `[resource ${r.uri}]\n${r.text}` : `[binary resource ${r.uri}]`);
          } else if (item.type === "resource_link") {
            parts.push(`[resource link: ${item.name} (${item.uri})]`);
          } else if (item.type === "image") {
            parts.push(`[image: ${item.mimeType}, ${item.data.length} base64 chars]`);
          } else if (item.type === "audio") {
            parts.push(`[audio: ${item.mimeType}, ${item.data.length} base64 chars]`);
          }
        }
      } else if ("toolResult" in res) {
        parts.push(JSON.stringify(res.toolResult, null, 2));
      }

      if ("structuredContent" in res && res.structuredContent && parts.length === 0) {
        parts.push(JSON.stringify(res.structuredContent, null, 2));
      }

      let text = parts.join("\n\n").trim() || "(empty tool result)";
      if (text.length > MAX_MCP_OUTPUT_CHARS) {
        text = `${text.slice(0, MAX_MCP_OUTPUT_CHARS).trimEnd()}\n\n... [truncated at ${MAX_MCP_OUTPUT_CHARS} of ${text.length} chars]`;
      }

      const isError = "isError" in res ? Boolean(res.isError) : false;
      return { text, isError };
    } catch (err) {
      // Drop potentially broken connection so subsequent calls reconnect cleanly.
      const conn = this.#connections.get(serverName);
      if (conn) {
        this.#connections.delete(serverName);
        await conn.client.close().catch(() => {});
      }
      throw err;
    }
  }

  async closeAll(): Promise<void> {
    const entries = [...this.#connections.values()];
    this.#connections.clear();
    this.#connecting.clear();
    await Promise.allSettled(entries.map((e) => e.client.close()));
  }
}

export function createMcpExtension(manager: McpManager): Extension {
  const mcpListTool = defineTool({
    name: "mcp_list",
    description:
      "List configured MCP servers, or pass 'server' to lazily connect and discover that server's available tools.",
    parameters: obj({
      server: opt(str({ description: "Optional MCP server name to connect to and list its tools." })),
    }),
    deferred: true,
    async execute(args) {
      try {
        if (!args.server) {
          const servers = manager.listServers();
          if (servers.length === 0) {
            return { output: [{ type: "text", text: "No MCP servers configured in mcp.json." }] };
          }
          const lines = servers.map(
            (s) => `- ${s.name} (${s.transport}, ${s.connected ? "connected" : "lazy/disconnected"})`,
          );
          return { output: [{ type: "text", text: `Configured MCP servers:\n${lines.join("\n")}` }] };
        }

        const tools = await manager.listTools(args.server);
        if (tools.length === 0) {
          return { output: [{ type: "text", text: `MCP server "${args.server}" exposes no tools.` }] };
        }
        const lines = tools.map(
          (t) => `- ${t.name}(${t.params})${t.description ? `: ${t.description}` : ""}`,
        );
        return {
          output: [{ type: "text", text: `Tools on MCP server "${args.server}":\n${lines.join("\n")}` }],
        };
      } catch (err) {
        return {
          output: [{ type: "text", text: `mcp_list failed: ${err instanceof Error ? err.message : String(err)}` }],
          isError: true,
        };
      }
    },
  });

  const mcpCallTool = defineTool({
    name: "mcp_call",
    description: "Call a tool on a configured MCP server (lazily connects on first use).",
    parameters: obj({
      server: str({ description: "Configured MCP server name." }),
      tool: str({ description: "Tool name on that MCP server." }),
      arguments: opt(
        map(unknown({ description: "Argument value." }), {
          description: "JSON arguments object for the MCP tool.",
        }),
      ),
    }),
    deferred: true,
    async execute(args) {
      try {
        const result = await manager.callTool(args.server, args.tool, args.arguments);
        return {
          output: [{ type: "text", text: result.text }],
          isError: result.isError || undefined,
        };
      } catch (err) {
        return {
          output: [
            {
              type: "text",
              text: `mcp_call failed (${args.server}/${args.tool}): ${err instanceof Error ? err.message : String(err)}`,
            },
          ],
          isError: true,
        };
      }
    },
  });

  return defineExtension({
    name: "mcp",
    namespace: {
      name: "mcp",
      description: "Discover and call tools on configured Model Context Protocol (MCP) servers.",
    },
    tools: [mcpListTool, mcpCallTool],
  });
}
