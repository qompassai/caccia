# caccia

MCP face for a local SearXNG instance: metasearch over a
loopback, on-demand SearXNG, with results returned as data with
per-engine provenance.

SearXNG is the estate's web **access layer** — upstream SearXNG
run unmodified under its AGPL terms, bound to 127.0.0.1, woken
by a systemd socket unit when a call arrives and stopped again
when it idles. caccia is the MCP face in front of it; it holds
no index of its own and is not a search engine. It is denied as
an index replacement by design (Pax planning ruling, P0 spike,
2026-12-15).

## Tools

| Tool | What it does |
|---|---|
| `caccia_search` | Search via the local instance. Returns titles, URLs, snippets, the engine behind each result, the engines that did not answer (with reasons), and a provenance block. Default engine: `bing` — the engine measured answering 60/60 from this host in the P0 spike, while google (access denied), brave (rate-limited) and duckduckgo (CAPTCHA wall) contributed nothing. |
| `caccia_engines` | The instance's registered engines with enabled state and categories, as the instance reports them. |
| `caccia_health` | Whether the instance answers, the call latency, and whether the call woke the on-demand service. |

Every answer is data with provenance (instance, retrieval time,
per-engine attribution). A result is what an engine returned —
never a verified fact.

## Shape

- `crates/caccia-core` — framework-free client: bounded
  loopback HTTP/1.1 (no TLS stack for a loopback socket),
  wake-retry against the socket-activated service, argument
  validation, response mapping.
- The root crate is the server surface: rmcp (fleet pin
  `=3.8.0`, modern era 2026-07-28 only) behind the fleet's era
  guard — sessions open with `server/discover`; a legacy
  `initialize` is refused at the door with `-32022`.

## Configuration

- `CACCIA_SEARXNG_URL` — instance base URL, default
  `http://127.0.0.1:8888` (http, loopback only).

## Probes

- `scripts/probe.py` — era-protocol probe of the binary
  (discover, tools/list, legacy refusal).
- `scripts/e2e.py` — end-to-end search through the MCP face
  against the real local instance.
