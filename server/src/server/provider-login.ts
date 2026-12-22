import type { AuthInteraction, MutableModels } from "@earendil-works/pi-ai";
import { type GyrCredentialStore, supportsChatGPTLogin } from "../providers.js";

/** A single browser flow. Pi owns PKCE, the loopback listener, token exchange and storage. */
export class ProviderLogin {
  readonly #cancel = new AbortController();
  readonly #timeout = AbortSignal.timeout(5 * 60_000);
  readonly #signal = AbortSignal.any([this.#cancel.signal, this.#timeout]);
  #authorization?: URL;
  #submit?: (url: string) => void;

  constructor(readonly provider: string) {
    if (!supportsChatGPTLogin(provider)) throw new Error("Unsupported ChatGPT provider");
  }

  cancel(): void {
    this.#cancel.abort();
  }

  // Remote browsers cannot reach the server's loopback listener. Accept only
  // the full redirect for this flow, even when Pi would accept a bare code.
  submit(input: string): void {
    if (!this.#submit) throw new Error("Sign-in is not waiting for a redirect.");
    this.#submit(input);
  }

  #validateRedirect(input: string): string {
    const redirect = URL.parse(input);
    const params = this.#authorization?.searchParams;
    if (
      !redirect || !params ||
      redirect.origin + redirect.pathname !== params.get("redirect_uri") ||
      !params.get("state") || redirect.searchParams.get("state") !== params.get("state") ||
      !redirect.searchParams.get("code")
    ) {
      throw new InvalidRedirect();
    }
    return redirect.href;
  }

  async run(models: MutableModels, store: GyrCredentialStore, sendUrl: (url: string) => void): Promise<void> {
    const interaction: AuthInteraction = {
      signal: this.#signal,
      notify: (event) => {
        if (event.type !== "auth_url" || this.#signal.aborted) return;
        this.#authorization = new URL(event.url);
        sendUrl(event.url);
      },
      prompt: async (prompt) => {
        if (prompt.type === "select" && this.provider === "openai-codex") return "browser";
        if (prompt.type !== "manual_code") throw new Error("Unexpected login prompt");
        const signal = prompt.signal ? AbortSignal.any([prompt.signal, this.#signal]) : this.#signal;
        signal.throwIfAborted();
        const input = await new Promise<string>((resolve, reject) => {
          const aborted = () => reject(signal.reason);
          signal.addEventListener("abort", aborted, { once: true });
          this.#submit = (url) => {
            signal.removeEventListener("abort", aborted);
            this.#submit = undefined;
            resolve(url);
          };
        });
        return this.#validateRedirect(input);
      },
    };
    try {
      await models.login(this.provider, "oauth", interaction, {
        agentName: "Gyr",
        getDeviceId: () => store.getDeviceId(),
      });
    } catch (error) {
      // Provider errors can contain token endpoint response bodies.
      if (this.#timeout.aborted) throw new Error("ChatGPT sign-in timed out. Please try again.");
      if (this.#cancel.signal.aborted) throw new Error("ChatGPT sign-in cancelled.");
      if (error instanceof InvalidRedirect) throw new Error("Start sign-in again and paste the full redirect URL from that attempt.");
      if (error instanceof Error && error.message.includes("Port 1455 is in use")) {
        throw new Error("Port 1455 is busy. Finish any other ChatGPT sign-in and try again.");
      }
      throw new Error("ChatGPT sign-in failed. Try again and approve plan access in your browser.");
    } finally {
      this.cancel();
      this.#submit = undefined;
      this.#authorization = undefined;
    }
  }
}

class InvalidRedirect extends Error {}
