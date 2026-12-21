# Talaria push relay

A Cloudflare Worker between Hermes servers and Firebase Cloud Messaging. Each Hermes' talaria plugin
POSTs `{ token, data }` to `/v1/push`: `token` is a phone's FCM registration token (the app gave it to
its own Hermes), `data` the push sealed with a key only that phone and that Hermes hold
(`{ v, n, c }`). The relay accepts nothing else, forwards it to FCM with the project's service-account
key, and answers `410` when a token is gone so the plugin forgets it. It is rate-limited per token and
per caller IP.

So no Hermes server needs Firebase credentials, the relay can't read a push, and a server can only
reach the phones that registered with it.

## Deploy

```sh
cd relay
npm install
npx wrangler login                                   # or CLOUDFLARE_API_TOKEN
npx wrangler secret put FCM_SERVICE_ACCOUNT < key.json   # the Firebase service-account JSON key
npx wrangler deploy
```

The key: Firebase console → Project settings → Service accounts → Generate new private key (the
project whose `google-services.json` the APK is built with). Its role only needs
`Firebase Cloud Messaging API Admin`. To serve it from your own domain, add a route or custom domain
for the Worker in the Cloudflare dashboard (or `routes` in `wrangler.toml`).

Gyr uses its own Firebase project (`gyr-agent`), so it runs its own relay (`gyr-push`) and its
servers set `GYR_PUSH_RELAY_URL` to it.
