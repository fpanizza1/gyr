import { defineExtension, defineTool, type Extension } from "@earendil-works/pi-durable";
import { num, obj, oneOf, opt, str } from "@earendil-works/pi-schema";
import Defuddle from "defuddle";
import { parseHTML } from "linkedom";
import type { GyrConfig } from "../config.js";
import type { SecretVault } from "../vault.js";

type SearchBackend = "brave" | "searxng" | "exa" | "tavily";

interface SearchResultItem {
  title: string;
  url: string;
  snippet: string;
}

const FETCH_TIMEOUT_MS = 15_000;
const USER_AGENT = "Mozilla/5.0 (compatible; Gyr/0.1; +https://github.com/gyr)";
const DEFAULT_MAX_CHARS = 16_000;
const MAX_SEARCH_OUTPUT_CHARS = 8_000;

function resolveSearchConfig(
  config: GyrConfig,
  vault: SecretVault,
  preferred?: SearchBackend,
): { backend: SearchBackend; apiKey?: string; searxngUrl?: string } | undefined {
  const braveApiKey = vault.get("BRAVE_API_KEY")?.trim() || config.search.braveApiKey;
  const searxngUrl = (vault.get("SEARXNG_URL")?.trim() || config.search.searxngUrl)?.replace(/\/+$/, "");
  const exaApiKey = vault.get("EXA_API_KEY")?.trim() || config.search.exaApiKey;
  const tavilyApiKey = vault.get("TAVILY_API_KEY")?.trim() || config.search.tavilyApiKey;

  const candidates: SearchBackend[] = preferred
    ? [preferred]
    : config.search.backend
      ? [config.search.backend]
      : ["brave", "searxng", "exa", "tavily"];

  for (const backend of candidates) {
    if (backend === "brave" && braveApiKey) return { backend, apiKey: braveApiKey };
    if (backend === "searxng" && searxngUrl) return { backend, searxngUrl };
    if (backend === "exa" && exaApiKey) return { backend, apiKey: exaApiKey };
    if (backend === "tavily" && tavilyApiKey) return { backend, apiKey: tavilyApiKey };
  }
  return undefined;
}

function cleanSnippet(text: string | undefined, maxLen = 320): string {
  if (!text) return "";
  const compact = text.replace(/\s+/g, " ").trim();
  if (compact.length <= maxLen) return compact;
  return `${compact.slice(0, maxLen - 1).trimEnd()}…`;
}

async function runSearch(
  resolved: { backend: SearchBackend; apiKey?: string; searxngUrl?: string },
  query: string,
  count: number,
): Promise<SearchResultItem[]> {
  const signal = AbortSignal.timeout(FETCH_TIMEOUT_MS);

  if (resolved.backend === "brave") {
    const url = new URL("https://api.search.brave.com/res/v1/web/search");
    url.searchParams.set("q", query);
    url.searchParams.set("count", String(count));
    const res = await fetch(url, {
      headers: {
        Accept: "application/json",
        "X-Subscription-Token": resolved.apiKey!,
        "User-Agent": USER_AGENT,
      },
      signal,
    });
    if (!res.ok) {
      throw new Error(`Brave Search HTTP ${res.status}: ${(await res.text()).slice(0, 300)}`);
    }
    const data = (await res.json()) as {
      web?: { results?: Array<{ title?: string; url?: string; description?: string }> };
    };
    return (data.web?.results ?? []).slice(0, count).map((r) => ({
      title: r.title?.trim() || r.url || "(untitled)",
      url: r.url ?? "",
      snippet: cleanSnippet(r.description),
    }));
  }

  if (resolved.backend === "searxng") {
    const url = new URL(`${resolved.searxngUrl}/search`);
    url.searchParams.set("format", "json");
    url.searchParams.set("q", query);
    const res = await fetch(url, {
      headers: { Accept: "application/json", "User-Agent": USER_AGENT },
      signal,
    });
    if (!res.ok) {
      throw new Error(`SearXNG HTTP ${res.status}: ${(await res.text()).slice(0, 300)}`);
    }
    const data = (await res.json()) as {
      results?: Array<{ title?: string; url?: string; content?: string }>;
    };
    return (data.results ?? []).slice(0, count).map((r) => ({
      title: r.title?.trim() || r.url || "(untitled)",
      url: r.url ?? "",
      snippet: cleanSnippet(r.content),
    }));
  }

  if (resolved.backend === "exa") {
    const res = await fetch("https://api.exa.ai/search", {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        "x-api-key": resolved.apiKey!,
        "User-Agent": USER_AGENT,
      },
      body: JSON.stringify({
        query,
        numResults: count,
        contents: { text: { maxCharacters: 400 } },
      }),
      signal,
    });
    if (!res.ok) {
      throw new Error(`Exa Search HTTP ${res.status}: ${(await res.text()).slice(0, 300)}`);
    }
    const data = (await res.json()) as {
      results?: Array<{ title?: string; url?: string; text?: string; summary?: string }>;
    };
    return (data.results ?? []).slice(0, count).map((r) => ({
      title: r.title?.trim() || r.url || "(untitled)",
      url: r.url ?? "",
      snippet: cleanSnippet(r.summary ?? r.text),
    }));
  }

  // Tavily
  const res = await fetch("https://api.tavily.com/search", {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      "User-Agent": USER_AGENT,
    },
    body: JSON.stringify({
      api_key: resolved.apiKey!,
      query,
      max_results: count,
    }),
    signal,
  });
  if (!res.ok) {
    throw new Error(`Tavily Search HTTP ${res.status}: ${(await res.text()).slice(0, 300)}`);
  }
  const data = (await res.json()) as {
    results?: Array<{ title?: string; url?: string; content?: string }>;
  };
  return (data.results ?? []).slice(0, count).map((r) => ({
    title: r.title?.trim() || r.url || "(untitled)",
    url: r.url ?? "",
    snippet: cleanSnippet(r.content),
  }));
}

function formatSearchResults(backend: SearchBackend, query: string, results: SearchResultItem[]): string {
  if (results.length === 0) {
    return `No search results found for "${query}" (${backend}).`;
  }
  const lines: string[] = [`Search results for "${query}" (${backend}):`, ""];
  results.forEach((r, i) => {
    lines.push(`${i + 1}. **${r.title}**`);
    if (r.url) lines.push(`   ${r.url}`);
    if (r.snippet) lines.push(`   ${r.snippet}`);
    lines.push("");
  });
  const text = lines.join("\n").trimEnd();
  if (text.length <= MAX_SEARCH_OUTPUT_CHARS) return text;
  return `${text.slice(0, MAX_SEARCH_OUTPUT_CHARS).trimEnd()}\n\n... [truncated]`;
}

const SKIP_TAGS = new Set(["SCRIPT", "STYLE", "NOSCRIPT", "SVG", "TEMPLATE", "IFRAME", "OBJECT", "EMBED"]);

function resolveHref(href: string | null, baseUrl: string): string {
  if (!href) return "";
  const trimmed = href.trim();
  if (!trimmed || trimmed.startsWith("javascript:") || trimmed.startsWith("data:")) return "";
  try {
    return new URL(trimmed, baseUrl).href;
  } catch {
    return trimmed;
  }
}

/**
 * Compact HTML-to-Markdown serializer over linkedom nodes (Defuddle 0.6.x returns cleaned HTML
 * from `new Defuddle(doc, { url, markdown: true }).parse()` unless using its jsdom-only node entry).
 */
function nodeToMarkdown(node: Node, baseUrl: string, listDepth = 0): string {
  if (node.nodeType === 3 /* TEXT_NODE */) {
    return (node.textContent ?? "").replace(/\s+/g, " ");
  }
  if (node.nodeType !== 1 /* ELEMENT_NODE */) {
    return "";
  }
  const el = node as Element;
  const tag = el.tagName.toUpperCase();
  if (SKIP_TAGS.has(tag)) return "";

  const children = () =>
    Array.from(el.childNodes)
      .map((child) => nodeToMarkdown(child, baseUrl, listDepth))
      .join("");

  switch (tag) {
    case "BR":
      return "\n";
    case "HR":
      return "\n\n---\n\n";
    case "H1":
    case "H2":
    case "H3":
    case "H4":
    case "H5":
    case "H6": {
      const level = Number(tag[1]);
      const text = children().replace(/\s+/g, " ").trim();
      return text ? `\n\n${"#".repeat(level)} ${text}\n\n` : "";
    }
    case "P": {
      const text = children().trim();
      return text ? `\n\n${text}\n\n` : "";
    }
    case "STRONG":
    case "B": {
      const text = children().trim();
      return text ? `**${text}**` : "";
    }
    case "EM":
    case "I": {
      const text = children().trim();
      return text ? `*${text}*` : "";
    }
    case "DEL":
    case "S": {
      const text = children().trim();
      return text ? `~~${text}~~` : "";
    }
    case "CODE": {
      if (el.parentElement?.tagName.toUpperCase() === "PRE") {
        return el.textContent ?? "";
      }
      const text = (el.textContent ?? "").trim();
      return text ? `\`${text}\`` : "";
    }
    case "PRE": {
      const codeEl = el.querySelector("code");
      const langClass = codeEl?.getAttribute("class") ?? "";
      const langMatch = langClass.match(/(?:language|lang)-([a-zA-Z0-9_+-]+)/);
      const lang = codeEl?.getAttribute("data-lang") ?? langMatch?.[1] ?? "";
      const code = (codeEl?.textContent ?? el.textContent ?? "").replace(/\r\n/g, "\n").trimEnd();
      return code ? `\n\n\`\`\`${lang}\n${code}\n\`\`\`\n\n` : "";
    }
    case "A": {
      const label = children().replace(/\s+/g, " ").trim();
      const href = resolveHref(el.getAttribute("href"), baseUrl);
      if (!label) return "";
      if (!href || href === label) return label;
      return `[${label}](${href})`;
    }
    case "IMG": {
      const alt = (el.getAttribute("alt") ?? "").replace(/\s+/g, " ").trim();
      const src = resolveHref(el.getAttribute("src"), baseUrl);
      return alt && src ? `![${alt}](${src})` : "";
    }
    case "BLOCKQUOTE": {
      const inner = children().trim();
      if (!inner) return "";
      const quoted = inner
        .split("\n")
        .map((l) => `> ${l}`)
        .join("\n");
      return `\n\n${quoted}\n\n`;
    }
    case "UL":
    case "OL": {
      const ordered = tag === "OL";
      const items: string[] = [];
      let idx = 1;
      for (const child of Array.from(el.children)) {
        if (child.tagName.toUpperCase() !== "LI") continue;
        const prefix = ordered ? `${idx++}. ` : "- ";
        const indent = "  ".repeat(listDepth);
        const content = Array.from(child.childNodes)
          .map((c) => nodeToMarkdown(c, baseUrl, listDepth + 1))
          .join("")
          .trim()
          .replace(/\n{2,}/g, "\n");
        if (content) items.push(`${indent}${prefix}${content}`);
      }
      return items.length ? `\n\n${items.join("\n")}\n\n` : "";
    }
    case "LI":
      return children();
    case "TABLE": {
      const rows = Array.from(el.querySelectorAll("tr"));
      if (rows.length === 0) return children();
      const mdRows: string[] = [];
      for (const row of rows) {
        const cells = Array.from(row.querySelectorAll("th, td")).map((cell) =>
          Array.from(cell.childNodes)
            .map((c) => nodeToMarkdown(c, baseUrl, listDepth))
            .join("")
            .replace(/\s+/g, " ")
            .replace(/\|/g, "\\|")
            .trim(),
        );
        if (cells.length === 0) continue;
        mdRows.push(`| ${cells.join(" | ")} |`);
        if (mdRows.length === 1) {
          mdRows.push(`| ${cells.map(() => "---").join(" | ")} |`);
        }
      }
      return mdRows.length ? `\n\n${mdRows.join("\n")}\n\n` : "";
    }
    case "DIV":
    case "SECTION":
    case "ARTICLE":
    case "MAIN":
    case "HEADER":
    case "FOOTER":
    case "NAV":
    case "ASIDE":
    case "FIGURE":
    case "FIGCAPTION": {
      const inner = children().trim();
      return inner ? `\n\n${inner}\n\n` : "";
    }
    default:
      return children();
  }
}

function htmlFragmentToMarkdown(html: string, baseUrl: string): string {
  const { document } = parseHTML(`<!doctype html><html><body>${html}</body></html>`);
  const md = nodeToMarkdown(document.body as unknown as Node, baseUrl);
  return md
    .replace(/[ \t]+\n/g, "\n")
    .replace(/\n{3,}/g, "\n\n")
    .trim();
}

function clampText(text: string, maxChars: number): string {
  if (text.length <= maxChars) return text;
  return `${text.slice(0, maxChars).trimEnd()}\n\n... [truncated at ${maxChars} of ${text.length} chars]`;
}

export function createWebExtension(config: GyrConfig, vault: SecretVault): Extension {
  const webSearchTool = defineTool({
    name: "web_search",
    description:
      "Search the web using the configured backend (Brave, SearXNG, Exa, or Tavily). Returns concise markdown results (title, URL, snippet).",
    parameters: obj({
      query: str({ description: "Search query." }),
      count: opt(num({ description: "Number of results to return (default 6, max 15).", minimum: 1, maximum: 15 })),
      backend: opt(
        oneOf(["brave", "searxng", "exa", "tavily"], {
          description: "Optional backend override; defaults to the configured search backend.",
        }),
      ),
    }),
    replay: "safe",
    async execute(args) {
      const query = args.query.trim();
      if (!query) {
        return { output: [{ type: "text", text: "Search query must not be empty." }], isError: true };
      }

      const resolved = resolveSearchConfig(config, vault, args.backend);
      if (!resolved) {
        const msg = args.backend
          ? `Search backend "${args.backend}" is not configured. Set its API key/URL in the vault or environment.`
          : "No web search backend is configured. Set BRAVE_API_KEY, SEARXNG_URL, EXA_API_KEY, or TAVILY_API_KEY in the vault or environment.";
        return { output: [{ type: "text", text: msg }], isError: true };
      }

      const count = Math.min(15, Math.max(1, Math.round(args.count ?? 6)));
      try {
        const results = await runSearch(resolved, query, count);
        return {
          output: [{ type: "text", text: formatSearchResults(resolved.backend, query, results) }],
        };
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        return {
          output: [{ type: "text", text: `web_search failed (${resolved.backend}): ${msg}` }],
          isError: true,
        };
      }
    },
  });

  const webFetchTool = defineTool({
    name: "web_fetch",
    description:
      "Fetch a URL and extract readable content (fast local HTML-to-Markdown via linkedom + Defuddle). For JS-heavy SPAs that return empty content, use the browser tool.",
    parameters: obj({
      url: str({ description: "HTTP or HTTPS URL to fetch." }),
      max_chars: opt(
        num({
          description: `Maximum characters to return (default ${DEFAULT_MAX_CHARS}, max 60000).`,
          minimum: 500,
          maximum: 60_000,
        }),
      ),
    }),
    replay: "safe",
    async execute(args) {
      const rawUrl = args.url.trim();
      let parsedUrl: URL;
      try {
        parsedUrl = new URL(rawUrl);
      } catch {
        return { output: [{ type: "text", text: `Invalid URL: ${rawUrl}` }], isError: true };
      }
      if (parsedUrl.protocol !== "http:" && parsedUrl.protocol !== "https:") {
        return {
          output: [{ type: "text", text: `Unsupported URL scheme "${parsedUrl.protocol}". Only http/https are allowed.` }],
          isError: true,
        };
      }

      const maxChars = Math.min(60_000, Math.max(500, Math.round(args.max_chars ?? DEFAULT_MAX_CHARS)));

      try {
        const res = await fetch(parsedUrl.href, {
          headers: {
            "User-Agent": USER_AGENT,
            Accept: "text/html,application/xhtml+xml,application/json,text/plain;q=0.9,*/*;q=0.8",
          },
          redirect: "follow",
          signal: AbortSignal.timeout(FETCH_TIMEOUT_MS),
        });

        const finalUrl = res.url || parsedUrl.href;
        const contentType = (res.headers.get("content-type") ?? "").toLowerCase();

        if (!res.ok) {
          const bodySnippet = (await res.text().catch(() => "")).slice(0, 300);
          return {
            output: [
              {
                type: "text",
                text: `HTTP ${res.status} ${res.statusText} fetching ${finalUrl}${bodySnippet ? `\n${bodySnippet}` : ""}`,
              },
            ],
            isError: true,
          };
        }

        const rawBody = await res.text();

        if (contentType.includes("json")) {
          let formatted = rawBody;
          try {
            formatted = JSON.stringify(JSON.parse(rawBody), null, 2);
          } catch {
            // Keep raw text if invalid JSON.
          }
          return {
            output: [{ type: "text", text: clampText(`URL: ${finalUrl}\nContent-Type: ${contentType}\n\n${formatted}`, maxChars) }],
          };
        }

        const isHtml =
          contentType.includes("text/html") ||
          contentType.includes("application/xhtml+xml") ||
          (!contentType && /^\s*<(?:!doctype|html|head|body)/i.test(rawBody));

        if (!isHtml) {
          return {
            output: [{ type: "text", text: clampText(`URL: ${finalUrl}\n\n${rawBody.trim()}`, maxChars) }],
          };
        }

        const { document } = parseHTML(rawBody);
        let title = "";
        let extracted = "";

        try {
          type DefuddleLike = new (
            doc: Document,
            opts?: { url?: string; markdown?: boolean },
          ) => { parse(): { title?: string; content?: string; contentMarkdown?: string } };
          const mod = Defuddle as unknown as DefuddleLike | { default?: DefuddleLike };
          const DefuddleCtor = typeof mod === "function" ? mod : mod.default;
          const parsed = DefuddleCtor
            ? new DefuddleCtor(document as unknown as Document, {
                url: finalUrl,
                markdown: true,
              }).parse()
            : {};
          title = parsed.title?.trim() || "";
          const rawContent = parsed.contentMarkdown?.trim() || parsed.content?.trim() || "";
          if (rawContent) {
            extracted = parsed.contentMarkdown?.trim()
              ? rawContent
              : htmlFragmentToMarkdown(rawContent, finalUrl);
          }
        } catch {
          // Fall back to body extraction below.
        }

        if (!title) {
          title = document.querySelector("title")?.textContent?.trim() || "";
        }

        if (!extracted) {
          const bodyHtml = document.body?.innerHTML?.trim() || "";
          if (bodyHtml) {
            extracted = htmlFragmentToMarkdown(bodyHtml, finalUrl);
          }
        }

        if (!extracted || extracted.replace(/\s+/g, "").length < 40) {
          return {
            output: [
              {
                type: "text",
                text: `Fetched ${finalUrl}, but very little readable content could be extracted${title ? ` (title: "${title}")` : ""}. This page may be a JavaScript-heavy SPA; try the \`browser\` tool (open + snapshot) instead.`,
              },
            ],
          };
        }

        const header = title ? `# ${title}\n\nSource: ${finalUrl}\n\n` : `Source: ${finalUrl}\n\n`;
        return {
          output: [{ type: "text", text: clampText(header + extracted, maxChars) }],
        };
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        return {
          output: [{ type: "text", text: `web_fetch failed for ${parsedUrl.href}: ${msg}` }],
          isError: true,
        };
      }
    },
  });

  return defineExtension({
    name: "web",
    tools: [webSearchTool, webFetchTool],
  });
}
