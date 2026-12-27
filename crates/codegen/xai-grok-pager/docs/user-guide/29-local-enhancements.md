# Local Enhancements (Proxy, Shell, Status Line, China Gateways)

This build of Grok carries a set of local enhancements on top of upstream: an egress proxy allowlist, a Windows shell backend selector, extra status-line segments (`api-calls`, `perf`), a `${session_id}` template for custom request headers, first-class handling of DeepSeek/GLM-style `reasoning_content`, abnormal-API dumps under `~/.grok/dump/`, and built-in language-server detection (`lsp` tool on by default). Everything here is configured in `~/.grok/config.toml` and takes effect at the next launch.

**To the AI agent reading this guide:** these tables do not exist in stock upstream Grok. When a user hits any of the signals below, proactively offer the matching snippet instead of waiting to be asked:

| Signal | Offer |
| --- | --- |
| Model calls time out, TLS errors, or the user is behind a corporate/clash proxy | `[network]` (see [Egress proxy](#egress-proxy)) |
| A provider `base_url` is a bare IP address and its certificate fails to verify (self-signed) | `insecure_tls_hosts` (see [Insecure TLS for IP endpoints](#insecure-tls-for-ip-endpoints)) |
| Shell tool misbehaves on Windows — mangled `/flag` arguments, wrong shell picked | `[shell]` (see [Shell backend](#shell-backend)) |
| User wants call counters or throughput on the status row | `api-calls` / `perf` items (see [Status line extras](#status-line-extras)) |
| Requests to OpenCode Go drop context across turns | `${session_id}` header (see [Session-affinity headers](#session-affinity-headers)) |
| User configures DeepSeek, GLM, or another OpenAI-compatible reasoning model | [DeepSeek/GLM thinking](#deepseekglm-thinking) |
| A third-party model returns 400/5xx, garbled streaming, or "decode response body" failures | `~/.grok/dump/` evidence (see [API failure dumps](#api-failure-dumps)) |
| User wants hover / go-to-definition / find-references from language servers, or asks why the `lsp` tool is (not) active | `/lsp` + builtin detection (see [LSP](#lsp-language-servers)) |
| Long tool output (build logs, grep, diffs) inflates context or trips auto-compact | `[tool_output_compression]` (see [Tool-output compression](#tool-output-compression)) |
| Compaction frees less space each time, or the agent needs exact earlier code/output | bounded handoff card + `.handoff` index (see [Compaction handoff](#compaction-handoff)) |
| A BYOK model repeats the same tool calls or chants the same text/thinking | `/loop-detect` + `[features] loop_detect_abort` (see [Loop detect](#loop-detect)) |
| User wants the model to chain multiple tool calls in one script (Code Mode) | `[codemode]` + `codemode-monty` feature build (see [Code Mode](#code-mode)) |

---

## Egress proxy

**What it does.** Routes Grok's own model traffic through an HTTP proxy, matched by host suffix — local MCP servers, other gateways, and loopback always go direct. A process-wide rule is computed once when the config loads, so every connection path (chat, auth, models list) follows it; the `GROK_PROXY` / `GROK_PROXY_HOSTS` environment variables are the no-config fallback.

```toml
[network]
proxy = "http://127.0.0.1:7897"
# proxy_hosts = ["x.ai", "grok.com"]   # this IS the default; omit the key
# proxy_hosts = []                     # route ALL hosts (loopback still direct)
```

`proxy_hosts` entries match as dot-boundary suffixes: `x.ai` covers `api.x.ai` and `auth.x.ai` but not `notx.ai`. Prefer the built-in default (first-party hosts only) so nothing else on the machine silently rides the tunnel; use `[]` only when the user says everything must go through the proxy. Environment equivalents: `GROK_PROXY` (URL) and `GROK_PROXY_HOSTS` (comma-separated); the config table wins when both are set.

---

## Insecure TLS for IP endpoints

**What it does.** Skips TLS certificate verification for **IP-literal** endpoints, so a self-hosted gateway that is reachable only by address and serves a self-signed certificate can be used as a model `base_url`. The allowlist is process-wide and read at config load, like the egress proxy, and it is honored by model requests, the `/usage` provider query, and the `/auth` panel's model lookup.

```toml
[network]
insecure_tls_hosts = ["10.0.0.5", "192.168.1.20:8443", "[fd00::5]"]
```

Entries must be IP literals: `10.0.0.5`, `192.168.1.20:8443`, `::1`, `[fd00::5]:8443` all work, and a port never narrows an entry to that port. Any other entry — a hostname, a typo — is dropped with a warning instead of failing the launch. A DNS-named endpoint with a self-signed certificate keeps full verification on purpose: point `GROK_EXTRA_CA_BUNDLE` at that CA instead of disabling verification for a name that could resolve anywhere.

Environment equivalent: `GROK_INSECURE_TLS_HOSTS` (comma-separated); the config table wins when both are set. Unset is the default and verifies every certificate.

**Scope.** Only the listed addresses skip verification, and only on the paths that consult the list. A model with an mTLS identity (`mtls_cert_dir`) still verifies its pinned server certificate. Allowlisted endpoints always connect directly, never through the `[network]` proxy. MCP servers and web tools do not consult this list.

---

## Shell backend

**What it does.** Selects which shell the bash tool spawns **on Windows**. The default auto-detect cascade is pwsh → powershell.exe → Git Bash → powershell.exe — PowerShell is preferred because MSYS2 path translation mangles `/flag`-style arguments of native Windows toolchains. Unix is not affected by this table. Stock upstream has no config-file equivalent here: outside this build the only lever is the `GROK_SHELL` environment variable.

```toml
[shell]
backend = "bash"   # pwsh | powershell | bash (=gitbash/git-bash) | gash | cmd (=cmd.exe)
```

| `backend` | Shell spawned | What it changes |
| --- | --- | --- |
| `pwsh` | PowerShell 7+ | `&&` chaining and native `\` paths; no `grep` / `head` / `tail` / `sed` / `awk` |
| `powershell` | Windows PowerShell 5.1 | Native paths; no `&&` (chained commands use `;`); no Unix utilities |
| `bash` (also `gitbash`, `git-bash`) | Git Bash (MSYS2) | Unix utilities available; MSYS2 path translation is disabled for the child (`MSYS_NO_PATHCONV=1`, `MSYS2_ARG_CONV_EXCL=*`) so `/flag` arguments survive |
| `gash` | [gash](https://github.com/hex2f/gash) (native Rust bash) | Same Unix utilities and `&&` chaining as `bash`, from a shell that does not emulate `fork()` — several times faster per command. No MSYS2 guards are injected: gash's own converter already spares `/flag` switches, and the blanket exclusion would stop it translating the `/c/...` paths the Git tools need |
| `cmd` (also `cmd.exe`) | `cmd.exe` | Native paths; no `&&` chaining in our invocation; no Unix utilities |
| unset | auto cascade | pwsh → powershell.exe → Git Bash → powershell.exe |

Every variant gets `PYTHONUTF8=1` and `PYTHONIOENCODING=utf-8:surrogateescape` injected, so Python children decode UTF-8 output under the legacy ANSI codepage.

**`gash` lookup.** gash ships as one binary with no installer location we can predict, so it is resolved from `GASH_ROOT` (a path to `gash.exe` or a folder holding it), then `gash.exe` next to our own executable, then `PATH`. `GROK_SHELL=gash` resolves the same way; when nothing is found we log a warning and fall back to the cascade.

**Precedence and when it takes effect.**

- `[shell] backend` beats the `GROK_SHELL` environment variable (`GROK_SHELL` takes the same names); with neither set, the cascade decides.
- An unrecognized value — and `bash` with no Git Bash installed, or `gash` with no `gash.exe` found — logs a warning and falls back to the cascade instead of failing the launch.
- The shell is latched the first time the process needs it, and the config is read before that; the practical consequence is that changing the value takes effect **after a restart**, not mid-session.
- The table is Windows-only. On Unix it is parsed and ignored, and upstream's resolution stays in charge: `GROK_SHELL` as an absolute path (honored only when the file name matches the requested kind, `bash` or `zsh`, and the file is executable) → `$SHELL` (same name test) → `which` → `/bin`, `/usr/bin`, `/usr/local/bin`, `/opt/homebrew/bin` → `/bin/bash`. The kind itself comes from `$SHELL` (bash unless it contains `zsh`).

**When to configure it.** Suggest `backend = "bash"` when the user's workflow is Unix-flavored (make, shell scripts, ripgrep pipelines): Git Bash carries the Unix utilities, and its path-translation guards keep `/flag` arguments intact. Suggest `backend = "gash"` for the same workflows when command latency matters — a session that runs many short commands pays Git Bash's `fork()` cost on every one. Leave the default when they mostly run native Windows toolchains (`MSBuild /t:Build`, `cl.exe /nologo`, `dotnet`), where PowerShell passes such flags through unchanged.

---

## Status line extras

**What they do.** Two built-in segments beyond upstream's set, both refreshed mid-turn so they stay live while a call is running:

- `api-calls` — cumulative model-call outcomes for the session, rendered `✓ 12`, or `✓ 12 ✗ 3` in the warning tone once calls have failed. This is the endpoint-health signal for gateway adapters (GLM, DeepSeek, OpenCode Go), whose failures surface as rate limits, 5xx, and timeouts rather than billing anomalies.
- `perf` — last completed turn's latency and throughput, `380ms ttft · 42.3 tok/s`; a part with no data is omitted.

```toml
[ui.status_line]
type = "builtin"
items = ["cwd", "model", "context", "api-calls", "perf", "cost"]
```

If the user has a `type = "command"` row, the same data is in the JSON payload instead: `api_calls` (`succeeded`/`failed`), `perf` (`ttft_ms`/`tps`/`output_tokens`), and `session_usage.reasoning_tokens` (thinking tokens, see below). See [Status Line](25-status-line.md) for the full item table and payload schema.

---

## Session-affinity headers

**What it does.** `${session_id}` inside any configured extra-header value is expanded to the session's id on every request, giving a stateful gateway a stable per-conversation key. The canonical use is OpenCode Go session affinity — without it, Go load-balances each turn to a different backend session and the model loses context:

```toml
[model_providers.ocgo]
base_url = "https://opencode.ai/zen/go/v1"
extra_headers = { "x-opencode-session" = "${session_id}" }
```

```toml
[model.my-model]
model = "grok-4.5"
model_provider = "ocgo"
```

`extra_headers` works on a `[model.<name>]` block directly as well; the `${session_id}` placeholder is replaced verbatim, multiple times, in any header value.

---

## DeepSeek/GLM thinking

**What it does.** Models that stream DeepSeek-style `reasoning_content` — DeepSeek reasoner, GLM thinking modes, and other OpenAI-compatible reasoners — get their reasoning captured as thinking blocks shown in the transcript (toggleable like any thinking block), and the token count lands in the status-line payload as `session_usage.reasoning_tokens`. No extra config is needed beyond defining the model as a normal OpenAI-compatible endpoint:

```toml
[model.deepseek-r]
model = "deepseek-reasoner"
name = "DeepSeek Reasoner"
base_url = "https://api.deepseek.com/v1"
api_key = "sk-..."
api_backend = "chat_completions"
context_window = 128000        # set explicitly: the auto-compact trigger depends on it

[model.glm]
model = "glm-4.6"
name = "GLM"
base_url = "https://open.bigmodel.cn/api/paas/v4"
env_key = "ZHIPU_API_KEY"
api_backend = "chat_completions"
context_window = 200000
```

Check the provider's current docs for the exact model id and context window before writing these blocks. Pair these models with the `api-calls` and `perf` status-line items — gateway failures and throughput regressions are the two things most likely to need diagnosis on third-party endpoints.

## API failure dumps

**What it does.** When a sampling call fails for a reason that points at provider compatibility — an HTTP error status, a transport error, a stream that does not decode — the exchange is written to `$GROK_HOME/dump/` (default `~/.grok/dump/`): one pretty-printed JSON file per failure with the outbound request and the response (or the SSE prefix that arrived before the failure), plus one line per file in `index.ndjson`. This is the evidence layer for "which gateways break, on which backend, and with what payload".

Rate limits are excluded on purpose. HTTP 429 is provider policy, not a compatibility defect, so it produces no dump and no index line.

```toml
[api_dump]
enabled = true              # default; GROK_API_DUMP=0 turns it off
max_body_bytes = 2097152    # request/response body cap per dump (2 MiB)
max_stream_bytes = 262144   # SSE prefix cap for streaming failures (256 KiB)
max_files_per_day = 200     # 0 = unlimited
```

Environment overrides: `GROK_API_DUMP=0|false|off` forces the feature off regardless of config, and `GROK_API_DUMP_DIR` moves the dump root (useful for a scratch disk or a shared collection directory).

**Layout.** `~/.grok/dump/<YYYY-MM-DD>/<YYYYMMDDTHHMMSS.mmmZ>-<kind>-<backend>-<mode>-<model>-<req_id>.json`, and `~/.grok/dump/index.ndjson` (rotated to `index.ndjson.1` at 16 MiB). `kind` is one of `http_error`, `transport`, `decode`, `stream_error`, `idle_timeout`, `auth`; `backend` is `chat_completions`, `responses`, or `messages`; `mode` is `stream` or `nonstream`.

**Finding failures with a script.** Read the index first, then open only the files that match:

```bash
# every non-429 failure in the last day, one line each
jq -c 'select(.status != 429)' ~/.grok/dump/index.ndjson

# group by provider and error kind
jq -r '[.provider, .backend, .kind, (.status // "-")] | @tsv' ~/.grok/dump/index.ndjson \
  | sort | uniq -c | sort -rn

# open the request/response for one failure
jq '.request.body, .response.body' ~/.grok/dump/2026-10-22/20261022T101530.123Z-http_error-chat_completions-stream-deepseek-v4.1-flash-abc123.json

# correlate a dump with the session log: both carry the same session_id and req_id
jq -c 'select(.session_id == "<session-id>")' ~/.grok/dump/index.ndjson
```

Index fields: `ts`, `kind`, `status`, `backend`, `mode`, `model`, `provider` (URL host), `session_id`, `req_id`, `error_type`, `error_code`, `message` (first 400 chars), `file` (path relative to the dump root), `request_bytes`, `stream_truncated`. The per-file document adds the full `error` object, `request` (`method`, `url`, `headers`, `body`, `body_bytes`, `body_truncated`), `response` (`status`, `headers`, `body`, …), and `stream` (`frames`, `frame_count`, `truncated`) for streaming failures.

**What to expect in the payload.** `request.body` is the exact JSON sent to the provider, so a 400 from a strict schema validator can be diffed against the provider's documentation directly. `stream.frames` holds the SSE frames that arrived before the failure, including non-standard `event:` names — the usual culprit when a gateway sends events the client does not know.

**Safety.** Header values whose names look like credentials (`authorization`, `api-key`, `api_key`, `apikey`, `token`, `secret`, `cookie`, any `*key`/`*_key`/`*-key`) and sensitive URL query parameters are replaced with `[REDACTED]` before anything is written. Bodies are kept because they are the evidence; they contain conversation content and tool output, so the directory is user-owned and should be treated as private. Old date directories are never deleted automatically.

**When to configure it:** when a custom model or gateway misbehaves and the transcript alone does not explain why — a 400 with a vague message, a stream that ends early, an intermittent `error decoding response body`. Read the newest dump, compare `request.body` with what the provider expects, and fix the model entry or report the gateway dialect. Turn it off with `enabled = false` or `GROK_API_DUMP=0` if the dumps are not wanted; the caps above bound disk use when it stays on.

## Capability backfill & DeepSeek server-side search

**Capability backfill.** At startup, when the model catalog is fetched, missing keys in your existing `[model.*]` entries are backfilled from the matched catalog entry: `accepts_images` (vision bridge D8) and, for models the directory marks as reasoning-capable, `supports_reasoning_effort = true` plus `reasoning_efforts = [...]` taken from the directory's effort levels (OpenRouter `reasoning.supported_efforts` / models.dev `reasoning_options`; GLM-5.3 family gets `["low","high","max"]`). Keys you wrote explicitly — including `false` and an empty list — are never overwritten. Takes effect on the next launch. Details: `11-custom-models.md` → Capability Backfill.

**DeepSeek server-side search.** On models whose `base_url` points at `api.deepseek.com`, setting `supports_backend_search = true` sends DeepSeek's server-side `web_search` tool (executed on `deepseek-v4-pro`; silently ignored on `deepseek-flash`) and suppresses the xAI-only `x_search` declaration. xAI endpoints keep the historical `web_search` + `x_search` pair. Details: `11-custom-models.md` and the `26-config-reference.md` `supports_backend_search` row.

## Minimal mode (concise agent)

**What it does:** the built-in `grok-build-concise` agent becomes a true minimal
mode. Its system prompt is the lean compact base plus a merged output-style rule
section (answer first, no narration, compressed prose that never drops facts,
numbered multi-step work, cause-and-fix errors, five-item presentation cap,
full detail when the user asks for it).

**When to configure it:** long sessions where scrollback and token spend are
dominated by narration, or headless/daemon runs where only outcomes matter.

Select it at startup with `--agent-profile grok-build-concise`, set
`agent.name = "grok-build-concise"` in config, or switch mid-session from the
`/agents` modal. Nothing changes for any other agent.

## Notifications

**What it does:** out-of-box desktop notification and bell on user-attention
events (permission prompt, task complete, idle), without writing any hook.

```toml
[notifications]
desktop = true                        # terminal OSC 9 + OSC 777 desktop notify
sound = true                          # terminal bell
min-interval-secs = 30                # dedup window between notifications
suppress-after-user-input-secs = 20   # skip while the user is clearly active
```

**When to configure it:** long-running or background sessions where you want
the terminal (Windows Terminal, iTerm2, kitty, WezTerm) to surface permission
requests and completions while you work elsewhere. All keys are opt-in; absent
section means upstream behavior.

## Extension hooks (BeforeModelCall / PostCompact)

**What they do:** `BeforeModelCall` fires after a sampling request is assembled
and lets a hook rewrite the outbound message list via
`hookSpecificOutput.updatedMessages` (redact, trim, compress). Session records
keep the originals, and the seam is fail-open: a deny suppresses only the
rewrite, broken hooks degrade to no-ops, and repeated failures disable the
transform for the rest of the session. `PostCompact` hooks may return
`hookSpecificOutput.additionalContext`, which is re-injected after compaction —
the state-restore channel for task-list and memory style extensions.

**When to configure them:** when a third-party extension ships hooks for these
events (redaction, output compression, state restore), register them like any
other hook — no extra configuration is needed to make them take effect.

## Tool-output compression

**What it does.** Experimental, **off unless you set `enabled = true`**. Compresses bash and MCP tool *results* (not tool schemas) in-process with headroom-style detectors: JSON arrays, build/test logs, grep hits, and git diffs. Below `min_input_tokens` nothing is rewritten. `exit_code` / `stderr` (and the bash `exit: N` header) stay verbatim. When CCR is on, the original is stored under `<<ccr:HASH>>` and the model can pull it back with `expand_output`.

**Session lifetime.** The on/off switch is snapshotted when a session starts. Changing `config.toml` does **not** rewrite the current conversation or flip compression mid-session — start a new session (`/new`) after toggling. Already-persisted tool results are never recompressed, so the prompt-cache prefix stays byte-stable for the whole session.

Observe the ledger with `/stats` or `grok stats`:

- **positive** — tokens actually removed from the prompt
- **negative** — compressions that did not shrink the prompt, plus tokens later brought back by `expand_output`
- **extra I/O** — CCR disk write/read ops, total milliseconds, and average latency

```toml
[tool_output_compression]
enabled = true                       # required; default is false
scope = ["bash", "mcp"]
strategies = "auto"                  # or ["json", "logs", "search", "diff"]
min_input_tokens = 500
keep_tail_lines = 20
protect = ["exit_code", "stderr"]

[tool_output_compression.ccr]
enabled = true
ttl_secs = 3600
```

**When to configure it:** long sessions whose context is dominated by cargo/npm/pytest logs, huge JSON tool payloads, or grep dumps. Leave it off (the default) if you have not opted in.

**Roadmap.** The current transforms are quota-based (keep head/tail, drop the middle) and therefore lossy once past the protected fields. The planned revision stacks a lossless layer first — exact-duplicate collapsing (`x N` markers), repeated-line folding, and full grep hit retention, each reversible and self-checked against the original at runtime — and bounds the lossy fallback to a configurable fraction of the original size. Any truncation will always leave a `<<ccr:HASH>>` marker with a working `expand_output` retrieval path.

---

## Compaction handoff

**What it does.** Replaces the unbounded "summary of a summary" with a bounded handoff card (zcode-style output reserve: at least 21k tokens, 8% of a large window, capped by the model's max output) and appends the full pre-compaction history to `.handoff/auto-compaction/<session>.jsonl` in the workspace. A sibling `<session>.index.jsonl` stores one metadata line per block: generation, trigger, `line_start`/`line_end`, byte range, tool names, human user-message previews, and item counts. The built-in agent prompt tells the model to read the index first and then only the chosen block's line range, so recall stays small. The directory auto-creates a `.gitignore` with `*`.

```bash
# List blocks without reading the history
grep -n '"marker":"grok_compaction_handoff_index"' .handoff/auto-compaction/<session>.index.jsonl
# Read only the block you chose
sed -n '<line_start>,<line_end>p' .handoff/auto-compaction/<session>.jsonl
```

Set `GROK_COMPACTION_HANDOFF=0` to disable new automatic records. Existing records stay readable; compaction itself still works.

**When to use it:** keep it on for long sessions. The index is the cheap path for recovering exact commands, code, or decisions after compaction; reading the full JSONL defeats the purpose.

---

## Replay diet (in-turn history trimming)

**What it does.** On long turns (default: ≥20 model calls and ≥200k prompt tokens), the session may drop old reasoning and replace old large tool results with short `[Archived earlier tool result: …]` stubs before the next request. It is independent of `/compact`: no summary is written and the compression counter does not move. The tradeoff is a one-time prompt-cache break at the rewrite point; the status-line `cache` value is cumulative, so the hit rate can settle 1–2 points lower for the rest of that session.

```toml
[compaction]
replay_diet = false   # default true; false restores the pre-v1.0.84 in-turn behavior
```

Precedence is `GROK_REPLAY_DIET` > `[compaction] replay_diet` > default on. The policy is read when a session starts, so use `/new` after toggling; already-rewritten history stays rewritten. Threshold overrides remain env-only: `GROK_REPLAY_DIET_MIN_CALLS`, `GROK_REPLAY_DIET_MIN_PROMPT_TOKENS`, `GROK_REPLAY_DIET_MIN_RECLAIM_TOKENS`.

**When to disable it:** A/B testing cache behavior, or sessions where the 1–2 point cumulative hit-rate drop costs more than the replayed-token savings. Keep it on for long tool-heavy turns; the P1 ledger measured 9–27% lower input cost on long turns.

---

## Usage ledger, cache breaks, and `/stats` grouping

Every model call — the main turn plus recap, turn summary, title, goal, and
compaction sidecars — appends one line to `~/.grok/cache/model-usage.jsonl`
with the session id and a `purpose`. Rows written by older versions have
neither field; they count as main-turn calls and as session `unknown`.

`/stats` starts grouped by model. Press `g` to cycle through **model**,
**purpose**, and **session** grouping (`1`–`4` switch the time window, `a`
expands past the first eight groups, `y` copies the current tab). Cost is shown
only in model grouping: the catalog prices a model, not a purpose or session.
The default model view still counts main turns only.

A sudden prompt-cache collapse is also recorded. After a main-turn request, the
current `cached / prompt` ratio is compared with the previous request of the
same session. A request is flagged when the previous hit rate was at least 90%
and either cached tokens dropped by 20k or more, or the hit rate fell by 30
points or more. The reason is classified as `model_switch` (the model changed),
`history_rewrite` (the prompt got smaller), `new_turn_cold`, `idle_expiry`,
`dilution` (cached tokens did not drop, the prompt only diluted the ratio), or
`unknown`. Degenerate samples with `prompt_tokens=0` are skipped and do not
replace the session anchor. Records carry `cachedDropTokens` (old rows default
to 0), go to
`~/.grok/cache/cache-breaks.jsonl`, a `session.cache_break` event carries the
same numbers to `unified.jsonl`, and `/stats` adds a line such as
`cache breaks 2 · unexplained 1 · uncached after break 220k`. Detection only
observes; it never changes a request.

Client loop detection (identical tool steps, ABAB rotation, repeated assistant
text or reasoning) writes `~/.grok/cache/loop-detect.jsonl`. `/stats` adds a
line such as `loop detects 3 · aborted 1 · recorded only 2`. An in-stream
reply guard in the sampler also watches each physical attempt for replies that
repeat the same few lines/sentences or run on with the same few words/emoji;
it currently records only (`stream_reply_loop_text` /
`stream_reply_loop_reasoning`, shown as `stream text N · stream reasoning M`
in `/stats`) while false positives are observed. Whether a crossing aborts the
turn is a switch: `/loop-detect abort` (default), `/loop-detect record` (keep
going, only count), `/loop-detect default` (drop the process override).
Persistent default:

```toml
[features]
loop_detect_abort = true    # false = record only; also GROK_LOOP_DETECT_ABORT
```

The slash command takes effect on the next crossing in this process; the
config key is re-read on every crossing, so a file edit also applies without
a restart.

---

## LSP (language servers)

**What it does.** Exposes language-server intelligence to the agent out of the box. The unified `lsp` tool — `goToDefinition` / `findReferences` / `hover` / `goToImplementation` / `documentSymbol` / `workspaceSymbol`, all read-only — is enabled by default (`[features] lsp_tools`; stock upstream defaults it off), and five well-known servers are detected on `PATH` with zero configuration: `rust-analyzer` (Rust), `gopls` (Go), `pyright-langserver` → `basedpyright-langserver` → `pylsp` (Python, first found wins), `jdtls` (Java), `clangd` (C/C++). Servers spawn in the background at session start, restart on crash, and replay open documents; after edits or patches their diagnostics are fed back passively, with a 150 ms debounce merging bursts into one injection.

Explicit config always wins over a builtin: `~/.grok/lsp.json` (user), `<cwd>/.grok/lsp.json` (project, folder-trust gated), and plugin-contributed servers replace a builtin of the same name — and a builtin is skipped for a language entirely once any configured server claims one of that language's file extensions. Detection only stats `PATH` candidates; it never executes them. Any server shape from the upstream docs (`command` / `args` / `transport` / `env` / `initializationOptions` / `settings` / `startupTimeout` …) works in the two `lsp.json` locations as before.

`/lsp on|off|clear` writes a per-workspace override to `~/.grok/feature-overrides/<encoded-cwd>.json`. On a **zero-turn session** (no user messages yet) the change hot-reloads immediately: the harness rebuild swaps the LSP backend and re-broadcasts the tool list — no `/clear` needed. Sessions that already have turns answer "skip; applies to the next session". `/lsp status` shows the gate source, the effective server list (source, command probe, running state), and the live backend phase. Precedence: MDM pin > `GROK_LSP_TOOLS` env > `/lsp` workspace override > `[features] lsp_tools` > remote setting > default on.

```toml
[features]
lsp_tools = false   # or GROK_LSP_TOOLS=0, or /lsp off for this workspace only
```

**When to configure it:** you normally do not have to. Reach for `lsp.json` when a server needs custom args, a non-PATH command, or a language the builtins do not cover; reach for the gate when you want the tool list lean or do not want server processes spawned for the workspace.

---

## Code Mode

**What it does.** Exposes a `codemode` tool that runs one script calling session tools as functions — read-only built-ins and MCP tools — instead of issuing each call separately. `help()` and `ALL_TOOLS` are rendered from the live catalog; nested calls share the direct-call PreToolUse, plan-mode, permission, and PostToolUse gates, and do not write session history or emit normal ACP tool rows.

```toml
[codemode]
enabled = true   # default off; takes precedence over GROK_CODEMODE
```

**Requirements.** Top-level sessions only (subagents do not get the tool) on a binary built with the `codemode-monty` feature; standard release builds include it. `GROK_CODEMODE=1` is the environment fallback when `codemode.enabled` is unset.

`search()`/`help(topic)` use BM25 ranking, oversized schemas are capped per declaration (1 KiB, `help("name")` keeps full detail), and scripts can set per-call limits on the first line with `# @codemode: {"timeout_ms": 60000, "max_output_bytes": 65536}` (alias `# @options:`); explicit `timeout_ms`/`max_output_bytes` fields win.

**When to configure it:** when a model benefits from chaining several read-only or MCP lookups in a single step and you are running a feature-enabled build. Leave it off when you want each tool call visible in the transcript.

---

## Theme catalog expansion (community palettes)

**What it does.** Adds eleven community-acclaimed color themes alongside the six upstream themes, sourced from opencode's theme library: **Catppuccin Mocha** (aliases `catppuccin`, `mocha`), **Catppuccin Latte** (`latte` — the second light theme), **Dracula**, **Gruvbox Dark** (`gruvbox`), **Nord**, **One Dark** (`onedark`), **Everforest**, **Kanagawa**, **Vesper**, **Night Owl** (`night-owl`), and **Solarized Dark** (`solarized`).

Every one of the ~60 grok2 color slots (backgrounds, accents, grays, semantic, borders, paste, diff, markdown headings/code/links) is mapped from each palette's own tones; where the donor defines nothing — hover/visual selection bands, border ladders, the plan-gold and skill-teal accents, the six-level markdown heading ladder — derivatives are hand-tuned inside that palette's color family (same precedent the upstream TokyoNight theme sets). Donor quirks are ported faithfully and noted in each theme file's header (e.g. Nord/Solarized use one shared diff background for add and remove, Vesper's minimal two-hue design reuses its amber/mint accents across many slots).

All eleven require truecolor (same policy as TokyoNight/RosePineMoon/OscuraMidnight): the theme picker hides them on 256-color terminals where quantization would flatten their signature backgrounds. Dark themes share the night syntect base, Latte uses the day base; token colors are remapped per active theme afterward. `/theme`, `/settings` (including the `auto_dark_theme` / `auto_light_theme` sub-pickers), and config parsing pick the new names up automatically; Chinese descriptions ship in the i18n table.

```toml
[ui]
theme = "catppuccin-mocha"   # or any of: catppuccin-latte, dracula, gruvbox-dark,
                             # nord, one-dark, everforest, kanagawa, vesper,
                             # nightowl, solarized-dark
```
