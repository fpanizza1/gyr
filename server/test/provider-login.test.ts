import assert from "node:assert/strict";
import { once } from "node:events";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { it } from "node:test";
import WebSocket from "ws";
import { loadConfig } from "../src/config.js";
import { GyrRuntime } from "../src/harness/runtime.js";
import { buildModelsWithStore, GyrCredentialStore, type ProviderCatalogEntry } from "../src/providers.js";
import { GyrServer } from "../src/server/http-ws.js";

it("does not restore a disconnected subscription after an in-flight refresh", async (t) => {
  const dir = mkdtempSync(join(tmpdir(), "gyr-refresh-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const store = new GyrCredentialStore(dir);
  const provider = "openai-codex";
  await store.modify(provider, async () => ({ type: "oauth", access: "old", refresh: "previous", expires: 0 }));
  const started = Promise.withResolvers<void>();
  const finish = Promise.withResolvers<void>();
  const refresh = store.modify(provider, async (cred) => {
    assert.ok(cred?.type === "oauth");
    started.resolve();
    await finish.promise;
    return { ...cred, access: "updated" };
  });
  await started.promise;
  const removal = store.removeProvider(provider);
  finish.resolve();
  await Promise.all([refresh, removal]);
  assert.equal(await store.read(provider), undefined);
});

it("connects both ChatGPT providers through Pi without exposing credentials to clients", { timeout: 20000 }, async (t) => {
  const dataDir = mkdtempSync(join(tmpdir(), "gyr-login-"));
  const config = loadConfig({ dataDir, workspaceDir: join(dataDir, "ws"), host: "127.0.0.1", port: 0 });
  config.auth = { token: "test" };
  const { models, credentialStore } = buildModelsWithStore(config);
  for (const provider of models.getProviders()) {
    if (!provider.id.startsWith("openai")) models.deleteProvider(provider.id);
  }
  const runtime = await GyrRuntime.open({ config, models, inMemory: true });
  const server = new GyrServer(runtime);
  const { host, port } = await server.start();
  const address = `ws://${host}:${port}/api/ws?token=test`;
  const owner = new WebSocket(address);
  const other = new WebSocket(address);
  t.after(async () => {
    owner.terminate();
    other.terminate();
    await server.stop();
    await runtime.close();
    rmSync(dataDir, { recursive: true, force: true });
  });
  await Promise.all([once(owner, "open"), once(other, "open")]);
  const request = async (ws: WebSocket, method: string, params = {}) => {
    const notification = ws === owner && (method === "provider.login.cancel" || method === "provider.login.submit");
    ws.send(JSON.stringify({ jsonrpc: "2.0", id: notification ? undefined : 1, method, params }));
    const [frame] = await once(ws, "message");
    assert.doesNotMatch(frame.toString(), /test-refresh|test-access/);
    return JSON.parse(frame.toString());
  };
  const start = async (provider: string) => {
    const msg = await request(owner, "provider.login", { provider });
    assert.equal(msg.method, "provider.login.url", JSON.stringify(msg.error));
    assert.equal(msg.params.provider, provider);
    const auth = new URL(msg.params.url);
    assert.equal(auth.origin, "https://auth.openai.com");
    const redirect = new URL(auth.searchParams.get("redirect_uri")!);
    redirect.searchParams.set("code", "test-code");
    redirect.searchParams.set("state", auth.searchParams.get("state")!);
    redirect.searchParams.set("client_id", "test-client");
    return redirect;
  };

  // Use Pi's browser flows and mock only OpenAI's token endpoint.
  const originalFetch = globalThis.fetch;
  const account = Buffer.from(JSON.stringify({ "https://api.openai.com/auth": { chatgpt_account_id: "test" } })).toString("base64");
  let exchanges = 0;
  t.mock.method(globalThis, "fetch", async (url: string, options: RequestInit) => {
    assert.equal(new URL(url).hostname, "auth.openai.com");
    const params = new URLSearchParams(String(options.body));
    const refresh = params.get("grant_type") === "refresh_token";
    if (refresh) assert.equal(params.get("refresh_token"), "test-refresh");
    else assert.equal(params.get("code"), "test-code");
    exchanges++;
    return Response.json({
      access_token: `test-access.${account}.test`, refresh_token: refresh ? "rotated" : "test-refresh",
      expires_in: 3600, id_token: "test-id", scope: "chatgpt.tokens.use.direct",
    });
  });
  const catalog: ProviderCatalogEntry[] = (await request(owner, "provider.list")).result.providers;
  assert.equal(catalog.find(p => p.id === "openai")?.chatgpt_login, true);
  assert.equal(catalog.find(p => p.id === "openai-codex")?.kind, "oauth");
  assert.ok((await request(owner, "provider.set", { provider: "openai-codex", api_key: "invalid" })).error);
  assert.ok((await request(owner, "provider.login", { provider: "google" })).error);
  await credentialStore.setApiKey("openai", "sk-example");
  await start("openai");
  const device = credentialStore.getDeviceId();
  assert.ok((await request(other, "provider.login.cancel")).error);
  assert.ok((await request(other, "provider.remove", { provider: "openai" })).error);
  assert.match((await request(owner, "provider.login.cancel")).error.message, /cancelled/);
  assert.equal((await credentialStore.read("openai"))?.type, "api_key");
  const invalid = await start("openai");
  invalid.searchParams.set("state", "wrong");
  assert.ok((await request(owner, "provider.login.submit", { url: invalid.href })).error);
  assert.equal(exchanges, 0);

  for (const provider of ["openai", "openai-codex"]) {
    const redirect = await start(provider);
    const done = once(owner, "message");
    if (provider === "openai") {
      assert.equal(redirect.origin, "http://127.0.0.1:1455");
      const response = await originalFetch(redirect);
      assert.equal(response.status, 200);
      await response.text();
    } else {
      owner.send(JSON.stringify({ jsonrpc: "2.0", method: "provider.login.submit", params: { url: redirect.href } }));
    }
    const [frame] = await done;
    assert.doesNotMatch(frame.toString(), /test-refresh|test-access/);
    const { result, error } = JSON.parse(frame.toString());
    assert.equal(error, undefined);
    assert.equal(result.catalog.find((p: ProviderCatalogEntry) => p.id === provider).source, "ChatGPT subscription");
    assert.ok(result.providers.some((p: { slug: string }) => p.slug === provider));
  }
  const reopened = buildModelsWithStore(config);
  assert.equal(reopened.credentialStore.getDeviceId(), device);
  await reopened.credentialStore.modify("openai", async (cred) => {
    assert.ok(cred?.type === "oauth");
    return { ...cred, expires: 0 };
  });
  assert.equal((await reopened.models.getAuth("openai"))?.source, "OAuth");
  assert.equal(exchanges, 3);
  assert.equal((await credentialStore.read("openai") as { refresh: string }).refresh, "rotated");
  assert.ok((await request(owner, "provider.remove", { provider: "openai-codex" })).result.ok);
  assert.equal(await credentialStore.read("openai-codex"), undefined);
});
