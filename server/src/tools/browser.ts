import { execFile } from "node:child_process";
import { randomBytes } from "node:crypto";
import { mkdirSync } from "node:fs";
import { join } from "node:path";
import { defineExtension, defineTool, type Extension } from "@earendil-works/pi-durable";
import { obj, oneOf, opt, str } from "@earendil-works/pi-schema";
import type { GyrConfig } from "../config.js";
import { compressShellOutput } from "./rtk.js";

const BROWSER_TIMEOUT_MS = 30_000;
const MAX_BROWSER_OUTPUT_CHARS = 12_000;

interface CliRunResult {
  ok: boolean;
  missing: boolean;
  stdout: string;
  stderr: string;
  errorMessage?: string;
}

function execAgentBrowser(bin: string, engine: "lightpanda" | "chrome", args: string[]): Promise<CliRunResult> {
  return new Promise((resolvePromise) => {
    execFile(
      bin,
      ["--engine", engine, ...args],
      { timeout: BROWSER_TIMEOUT_MS, maxBuffer: 4 * 1024 * 1024, windowsHide: true },
      (error, stdout, stderr) => {
        if (!error) {
          resolvePromise({ ok: true, missing: false, stdout, stderr });
          return;
        }
        const errCode = (error as NodeJS.ErrnoException).code;
        if (errCode === "ENOENT") {
          resolvePromise({ ok: false, missing: true, stdout, stderr, errorMessage: error.message });
          return;
        }
        resolvePromise({
          ok: false,
          missing: false,
          stdout,
          stderr,
          errorMessage: stderr.trim() || error.message,
        });
      },
    );
  });
}

async function runWithEngineFallback(
  config: GyrConfig,
  args: string[],
): Promise<{ ok: boolean; text: string }> {
  const bin = config.browser.bin || "agent-browser";
  const preferredEngine = config.browser.engine;

  const enginesToTry: Array<"lightpanda" | "chrome"> =
    preferredEngine === "chrome" ? ["chrome"] : ["lightpanda", "chrome"];

  let lastResult: CliRunResult | undefined;
  let fellBackFromLightpanda = false;

  for (let i = 0; i < enginesToTry.length; i++) {
    const engine = enginesToTry[i];
    const result = await execAgentBrowser(bin, engine, args);
    if (result.missing) {
      return {
        ok: false,
        text: `agent-browser CLI ("${bin}") is not installed or not on PATH. Install it with: npm i -g agent-browser`,
      };
    }
    if (result.ok) {
      const combined = [result.stdout.trim(), result.stderr.trim()].filter(Boolean).join("\n");
      const output = combined ? compressShellOutput(combined, MAX_BROWSER_OUTPUT_CHARS) : "Done.";
      const note = fellBackFromLightpanda ? "[engine fallback: lightpanda -> chrome]\n" : "";
      return { ok: true, text: `${note}${output}` };
    }
    lastResult = result;
    if (engine === "lightpanda" && i + 1 < enginesToTry.length) {
      fellBackFromLightpanda = true;
    }
  }

  const errText = lastResult?.errorMessage || "Unknown agent-browser error.";
  return {
    ok: false,
    text: `browser error (${preferredEngine === "chrome" ? "chrome" : "lightpanda + chrome fallback failed"}): ${compressShellOutput(errText, 4_000)}`,
  };
}

export function createBrowserExtension(config: GyrConfig, uploadsDir: string): Extension {
  const browserTool = defineTool({
    name: "browser",
    description:
      "Headless browser dispatcher backed by agent-browser (Lightpanda engine with automatic Chrome fallback). Actions: open, snapshot (-i interactive tree), click, fill, press, screenshot (saves PNG and returns MEDIA:<path>), eval, close.",
    parameters: obj({
      action: oneOf(["open", "snapshot", "click", "fill", "press", "screenshot", "eval", "close"], {
        description: "Browser action to perform.",
      }),
      url: opt(str({ description: "URL to navigate to (for action: 'open')." })),
      ref: opt(str({ description: "Element ref from snapshot, e.g. '@e1' (for 'click', 'fill')." })),
      text: opt(str({ description: "Text to fill into the element (for action: 'fill')." })),
      key: opt(str({ description: "Key name to press, e.g. 'Enter' (for action: 'press')." })),
      js: opt(str({ description: "JavaScript expression to evaluate in page context (for action: 'eval')." })),
    }),
    deferred: true,
    async execute(args) {
      let cliArgs: string[];
      let screenshotPath: string | undefined;

      switch (args.action) {
        case "open": {
          const url = args.url?.trim();
          if (!url) {
            return { output: [{ type: "text", text: "action 'open' requires 'url'." }], isError: true };
          }
          cliArgs = ["open", url];
          break;
        }
        case "snapshot":
          cliArgs = ["snapshot", "-i"];
          break;
        case "click": {
          const ref = args.ref?.trim();
          if (!ref) {
            return { output: [{ type: "text", text: "action 'click' requires 'ref' (e.g. '@e1')." }], isError: true };
          }
          cliArgs = ["click", ref];
          break;
        }
        case "fill": {
          const ref = args.ref?.trim();
          if (!ref || args.text === undefined) {
            return { output: [{ type: "text", text: "action 'fill' requires 'ref' and 'text'." }], isError: true };
          }
          cliArgs = ["fill", ref, args.text];
          break;
        }
        case "press": {
          const key = args.key?.trim();
          if (!key) {
            return { output: [{ type: "text", text: "action 'press' requires 'key' (e.g. 'Enter')." }], isError: true };
          }
          cliArgs = ["press", key];
          break;
        }
        case "screenshot": {
          mkdirSync(uploadsDir, { recursive: true });
          screenshotPath = join(uploadsDir, `browser-${Date.now()}-${randomBytes(4).toString("hex")}.png`);
          cliArgs = ["screenshot", screenshotPath];
          break;
        }
        case "eval": {
          const js = args.js?.trim();
          if (!js) {
            return { output: [{ type: "text", text: "action 'eval' requires 'js'." }], isError: true };
          }
          cliArgs = ["eval", js];
          break;
        }
        case "close":
          cliArgs = ["close"];
          break;
      }

      const result = await runWithEngineFallback(config, cliArgs);
      if (!result.ok) {
        return { output: [{ type: "text", text: result.text }], isError: true };
      }

      if (screenshotPath) {
        return {
          output: [{ type: "text", text: `MEDIA:${screenshotPath}\n${result.text}` }],
        };
      }
      return { output: [{ type: "text", text: result.text }] };
    },
  });

  return defineExtension({
    name: "browser",
    namespace: {
      name: "browser",
      description: "Drive a headless browser (open, snapshot, click, fill, press, screenshot, eval, close).",
    },
    tools: [browserTool],
  });
}
