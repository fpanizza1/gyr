// Talaria's push relay (a Cloudflare Worker).
//
// A Hermes server's talaria plugin POSTs { token, data } to /v1/push: `token` is one phone's FCM
// registration token (the app gave it to its own server), `data` the push, already encrypted by the
// server with a key only that phone and that server hold ({ v, n, c }: version, nonce, ciphertext).
// The relay can't read it; it only forwards it to FCM with the project's service-account key, so no
// Hermes server ever needs Firebase credentials.
//
// Answers: 200 { ok, id }; 400 a malformed request; 410 the token is gone (app uninstalled or the
// token rotated: the server should forget it); 429 rate limited; 502 FCM refused or failed.

const SCOPE = "https://www.googleapis.com/auth/firebase.messaging";
// FCM caps a data payload at 4096 bytes; keep room for its own keys.
const MAX_DATA = 3800;
const MAX_TOKEN = 1024;
const ENVELOPE_KEYS = ["v", "n", "c"];

let cached = null; // { token, project, expires }

export default {
  async fetch(request, env) {
    const url = new URL(request.url);
    if (url.pathname === "/" && request.method === "GET") {
      return text(200, "Talaria push relay. POST /v1/push { token, data }.\n");
    }
    if (url.pathname !== "/v1/push") return text(404, "not found\n");
    if (request.method !== "POST") return text(405, "POST only\n");

    const ip = request.headers.get("cf-connecting-ip") || "unknown";
    if (env.PER_IP && !(await env.PER_IP.limit({ key: ip })).success) return json(429, { error: "rate limited" });

    let body;
    try {
      const raw = await request.text();
      if (raw.length > MAX_DATA + MAX_TOKEN + 256) return json(400, { error: "too large" });
      body = JSON.parse(raw);
    } catch {
      return json(400, { error: "invalid JSON" });
    }
    const problem = check(body);
    if (problem) return json(400, { error: problem });

    if (env.PER_TOKEN && !(await env.PER_TOKEN.limit({ key: body.token })).success) {
      return json(429, { error: "rate limited" });
    }
    if (!env.FCM_SERVICE_ACCOUNT) return json(500, { error: "relay not configured" });

    try {
      return await send(env, body.token, body.data, true);
    } catch (e) {
      return json(502, { error: `relay: ${e.message || e}` });
    }
  },
};

/** Why `body` isn't a valid push, or null. Only the encrypted envelope passes, nothing readable. */
function check(body) {
  if (!body || typeof body !== "object") return "body must be an object";
  const { token, data } = body;
  if (typeof token !== "string" || !token || token.length > MAX_TOKEN || /\s/.test(token)) return "bad token";
  if (!data || typeof data !== "object" || Array.isArray(data)) return "data must be an object";
  const keys = Object.keys(data);
  if (keys.length !== ENVELOPE_KEYS.length || !ENVELOPE_KEYS.every((k) => typeof data[k] === "string")) {
    return "data must be exactly { v, n, c } strings";
  }
  if (keys.reduce((n, k) => n + k.length + data[k].length, 0) > MAX_DATA) return "data too large";
  return null;
}

async function send(env, token, data, retry) {
  const { token: bearer, project } = await accessToken(env);
  const resp = await fetch(`https://fcm.googleapis.com/v1/projects/${project}/messages:send`, {
    method: "POST",
    headers: { authorization: `Bearer ${bearer}`, "content-type": "application/json" },
    body: JSON.stringify({
      message: {
        token,
        data,
        // High priority: delivered at once, even in Doze, so the app may post a notification.
        android: { priority: "high", ttl: "86400s" },
      },
    }),
  });
  if (resp.ok) {
    const out = await resp.json();
    return json(200, { ok: true, id: out.name || "" });
  }
  const detail = await resp.text();
  if (resp.status === 401 && retry) {
    cached = null;
    return send(env, token, data, false);
  }
  // A token that no longer exists (UNREGISTERED), or isn't a token at all.
  if (resp.status === 404 || (resp.status === 400 && /registration token|UNREGISTERED|INVALID_ARGUMENT/.test(detail))) {
    return json(410, { error: "token not registered" });
  }
  return json(502, { error: `FCM HTTP ${resp.status}`, detail: detail.slice(0, 300) });
}

/** An OAuth token for FCM from the service account (JWT bearer grant), cached while it lasts. */
async function accessToken(env) {
  const now = Math.floor(Date.now() / 1000);
  if (cached && cached.expires > now + 120) return cached;
  const account = JSON.parse(env.FCM_SERVICE_ACCOUNT);
  const tokenUri = account.token_uri || "https://oauth2.googleapis.com/token";
  const header = b64url(JSON.stringify({ alg: "RS256", typ: "JWT" }));
  const claims = b64url(
    JSON.stringify({ iss: account.client_email, scope: SCOPE, aud: tokenUri, iat: now, exp: now + 3600 }),
  );
  const key = await crypto.subtle.importKey(
    "pkcs8",
    pemToDer(account.private_key),
    { name: "RSASSA-PKCS1-v1_5", hash: "SHA-256" },
    false,
    ["sign"],
  );
  const signature = await crypto.subtle.sign("RSASSA-PKCS1-v1_5", key, new TextEncoder().encode(`${header}.${claims}`));
  const assertion = `${header}.${claims}.${b64url(signature)}`;
  const resp = await fetch(tokenUri, {
    method: "POST",
    headers: { "content-type": "application/x-www-form-urlencoded" },
    body: new URLSearchParams({ grant_type: "urn:ietf:params:oauth:grant-type:jwt-bearer", assertion }),
  });
  if (!resp.ok) throw new Error(`token exchange HTTP ${resp.status}`);
  const out = await resp.json();
  cached = { token: out.access_token, project: account.project_id, expires: now + (out.expires_in || 3600) };
  return cached;
}

function pemToDer(pem) {
  const b64 = pem.replace(/-----[^-]+-----/g, "").replace(/\s+/g, "");
  const bin = atob(b64);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out.buffer;
}

function b64url(input) {
  const bytes = typeof input === "string" ? new TextEncoder().encode(input) : new Uint8Array(input);
  let bin = "";
  for (const b of bytes) bin += String.fromCharCode(b);
  return btoa(bin).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

function json(status, value) {
  return new Response(JSON.stringify(value), { status, headers: { "content-type": "application/json" } });
}

function text(status, value) {
  return new Response(value, { status, headers: { "content-type": "text/plain; charset=utf-8" } });
}
