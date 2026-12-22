import { execFileSync } from "node:child_process";
import { existsSync, readFileSync, unlinkSync } from "node:fs";
import { join } from "node:path";
import { loadConfig } from "./config.js";
import { GyrRuntime } from "./harness/runtime.js";
import { GyrServer } from "./server/http-ws.js";

function detectRtk(): string {
  try {
    const out = execFileSync("rtk", ["--version"], { encoding: "utf8", timeout: 2000 }).trim();
    return out || "available";
  } catch {
    return "not installed";
  }
}

async function main(): Promise<void> {
  const config = loadConfig();
  const runtime = await GyrRuntime.open({ config });
  runtime.cron.start();

  const server = new GyrServer(runtime);
  const { host, port } = await server.start();
  const { providers, default: defaultModel, cheap: cheapModel } = await runtime.listModels();

  const authMode = config.auth.token
    ? "key"
    : config.auth.user && config.auth.pass
      ? "password"
      : "localhost-only";

  console.log(`[gyr] listening on http://${host}:${port} (ws: /api/ws, auth: ${authMode})`);
  console.log(`[gyr] data: ${config.dataDir} | workspace: ${config.workspaceDir}`);
  console.log(
    `[gyr] providers (${providers.length}): ${providers.map((p) => `${p.slug}(${p.models.length})`).join(", ") || "none configured"}`,
  );
  if (defaultModel) {
    console.log(
      `[gyr] default model: ${defaultModel.provider}/${defaultModel.modelId}` +
        (cheapModel ? ` | cheap: ${cheapModel.provider}/${cheapModel.modelId}` : ""),
    );
  }
  console.log(`[gyr] rtk: ${detectRtk()}`);

  const restartMarker = join(config.dataDir, "restart-notify.json");
  let startupTitle = "Gyr started";
  let startupBody = "Gyr server is online.";
  if (existsSync(restartMarker)) {
    startupTitle = "Gyr updated";
    startupBody = "Gyr server restarted and is online.";
    try {
      const parsed = JSON.parse(readFileSync(restartMarker, "utf8")) as { message?: string };
      if (parsed.message) startupBody = parsed.message;
    } catch {
      // keep default body
    }
    try {
      unlinkSync(restartMarker);
    } catch {
      // ignore
    }
  }
  void runtime.push
    .pushAll({ kind: "message", title: startupTitle, body: startupBody })
    .catch((err) => console.error("[gyr] startup push failed:", err));

  let shuttingDown = false;
  const shutdown = async (signal: string) => {
    if (shuttingDown) return;
    shuttingDown = true;
    console.log(`[gyr] received ${signal}, shutting down...`);
    await server.stop().catch(() => {});
    await runtime.close().catch(() => {});
    process.exit(0);
  };

  process.once("SIGINT", () => void shutdown("SIGINT"));
  process.once("SIGTERM", () => void shutdown("SIGTERM"));
}

main().catch((err) => {
  console.error("[gyr] fatal startup error:", err);
  process.exit(1);
});
