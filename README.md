# remember

**Persistent memory for AI agents, scriptable with [Rune](https://rune-rs.github.io/).**

`remember` stores what an agent learns across sessions — facts about the user, events that occurred, procedures, and temporary notes — in a single JSON store on disk. The host is Rust; its behavior can be written and customized via `.rn` scripts without recompiling the host.

No API key, no external service, no database server: just one binary and one JSON file.

## Features

- **4 memory kinds** — `episodic` (session events), `semantic` (user/world facts), `procedural` (how to do things), and `working` (temporary notes that can expire with a TTL).
- **Automatic persistence** — every change writes straight to the JSON file; memories survive process exits and finished scripts. Embedding vectors are computed at ingest time (by default) and persisted alongside entries, so the first recall in a new process is already indexed.
- **Score-based recall** — matching tokens in tags weigh more than in content, combined with importance, recency decay, and access count. Frequently recalled memories rank higher.
- **Scriptable with Rune** — agent logic (when to store, what to prioritize, what to forget) is written in `.rn` files and run inside the embedded Rune VM with preinstalled `mem_*` APIs.
- **Multi-agent** — each entry records its creator agent ID, allowing multiple agents to share one memory file.
- **Multi-tenant** — `--tenant alice` isolates memory into a separate store file; one binary serves many users/projects/agents with full isolation. MCP HTTP supports per-tenant auth and write quotas via `tokens.json`.
- **MCP server** — `remember serve` exposes memory as MCP tools (add/recall/multi-hop/list/get/forget/supersede/consolidate/stats) for Claude Desktop or other MCP clients — over stdio or HTTP with bearer tokens — all scoped per tenant.
- **Consolidation** — `remember consolidate` distills clusters of similar episodes into semantic facts and supersedes the originals (bi-temporal, non-destructive).
- **Scheduled reflection** — `remember reflect` combines consolidation and pruning of old superseded entries in a single pass, with `--dry-run`; ready for cron. Both stdio and HTTP servers can run it automatically in the background (`serve --reflect-every-secs N`), with per-tenant schedules via `schedule.json`.
- **Per-entry subscriptions** — `resources/subscribe` + SSE filter `?subscribe=memory://<tenant>/<id>` emits `created` / `superseded` / `deleted` notifications per entry over the stream per the MCP spec; with a `client` id, subscriptions persist and restore automatically (`?client=`) across server restarts. Stdio transport also pushes per-entry notifications via `REMEMBER_STDIO_NOTIFY=1` (notification lines on stdout).
- **Write deduplication** — `add` on near-duplicate text (cosine ≥ 0.92, configurable via `REMEMBER_DEDUP_COS`) merges tags into the existing entry instead of duplicating.
- **Multi-hop recall** — compound questions are decomposed per hop and merged; entries matching multiple hops receive a boost. In MCP, `remember_recall` detects compound questions automatically.
- **JSONL export/import** — backups, cross-machine migration, and store merging; idempotent with `--on-conflict skip`, or content-syncing with `overwrite`.
- **Cross-process safe** — saves use advisory file locks plus read-merge-write, so the CLI and server can write to the same store without losing updates.
- **Audit log** — `REMEMBER_AUDIT=1` records all mutations (CLI, Rune, stdio, HTTP) to append-only JSONL with monotonic `seq` across restarts and replay support for disaster recovery; read back via MCP tool `remember_audit` (filter by tool/limit/since_seq for polling).
- **Large scale (SQLite)** — `--features sqlite` + `.db` path: incremental UPSERT + WAL, FTS5 prefilter, and deleting entries cleans up the index.
- **Lightweight** — core dependencies are only `rune` 0.14.2 + `rune-modules` 0.14.2 (scripting) and `serde`/`serde_json` (persistence); HTTP MCP requires `--features mcp-http` (axum/tokio).

## Build

Requires Rust ≥ 1.88 (Rune 0.14 MSRV).

```sh
cargo build --release   # binary at target/release/remember
cargo run -- --help     # or directly target/debug/remember --help
cargo test              # unit + integration tests
```

## Quick Start

```sh
# Store two memories
remember add "User prefers concise answers in English" \
  --kind semantic --tag preference,user --importance 0.9
remember add "Deploy every Friday after tests pass" \
  --kind procedural --tag deploy

# Recall memories relevant to a query
remember recall "user preference concise"
```

Output:

```
remembered m_6b1f9e11_0_b50520bc [semantic]
remembered m_6b1f9e11_0_1e7f89a8 [procedural]
[semantic] User prefers concise answers in English [preference, user]  (m_6b1f9e11_0_b50520bc, agent=main-agent, score=8.75)
```

Generated IDs follow the format `m_<timestamp>_<seq>_<hash>`. Entries with no matching query tokens do not appear in recall results (recency/importance scores alone are not enough).

Then run the example agent script:

```sh
remember run scripts/agent_example.rn
```

## CLI Reference

```
remember [--db PATH] [--agent ID] [--tenant ID] <command> [args]

Commands:
  add      <text...> [--kind K] [--tag a,b] [--importance 0..1] [--ttl SECONDS]
  recall   <query...> [--kind K] [--limit N]
  list     [--kind K] [--limit N]
  get      <id>
  forget   <id>
  stats
  serve    [--tenants-root DIR] [--tenant ID]   MCP server over stdio
  tenants  list | delete <id>                   Manage tenants
  run      <script.rn>
```

| Command | Purpose |
|---|---|
| `add <text...>` | Store one memory. Legacy alias `remember` is still accepted. Near-duplicates (cosine ≥ 0.92) are merged; `--no-dedup` forces insertion. |
| `recall <query...>` | Search matching memories, sorted by highest score. Omit query only to inspect recent entries — prefer `list` for that. `--multi-hop` splits compound questions into sub-queries and merges their evidence. |
| `list` | Show newest entries first. `--agent ID` filters to one agent ID. |
| `get <id>` | Show a single full entry by ID (including speaker/event timestamp). |
| `forget <id>` | Delete an entry by ID (shown in `recall`/`list` output). |
| `stats` | Total entries and counts by kind. |
| `ingest <chat.jsonl>` | Ingest a conversation: one JSON turn per line (`speaker`, `content`, `date?` YYYY-MM-DD/unix, `tags?`). `--window N` bundles neighboring turns, `--dates` prepends dates to indexed text. Turns become episodic entries with speaker and `dia_id` tags. |
| `embed-sessions` | Compute and store one vector per session (`session:` tag) for session-level fusion. |
| `consolidate` | Distill clusters of episodes into semantic facts and supersede the originals (see [Memory Consolidation](#memory-consolidation)). |
| `export <path.jsonl>` | Write all entries (optional `--kind K`) as JSONL — one JSON object per line, including embeddings, sorted by ID. |
| `import <path.jsonl>` | Load JSONL entries produced by `export`. `--on-conflict skip` (default) preserves local entries; `overwrite` replaces them. |
| `serve` | Run the MCP server over stdio (or HTTP with `--http` and `--features mcp-http`). |
| `tenants list/delete` | Manage multi-tenant stores. |
| `doctor` | Offline read-only diagnostics: store integrity (duplicate IDs, supersede chains, TTLs, future timestamps, empty content, mixed embedding models, leftover `.tmp` files), tenant files, audit `seq` continuity + corrupt audit lines, `tokens.json`/`subscriptions.json`/`schedule.json`, invalid retrieval env overrides, backend compatibility (`.db` vs `sqlite` feature), and free disk space (`<100 MiB` = fail, `<1 GiB` = warning). Exits `1` if any check fails — usable as a cron/CI gate. `--json` outputs findings as JSON for CI dashboards. |
| `run <script.rn>` | Execute a Rune script (must define `pub fn main()`). |

Options:

| Flag / env | Default | Description |
|---|---|---|
| `--db PATH` / `$REMEMBER_DB` | `./data/memory.json` | JSON storage file. |
| `--agent ID` / `$AGENT_ID` | `main-agent` | Agent ID attached to new entries. |
| `--tenant ID` / `$REMEMBER_TENANT` | — | Scope command to `<tenants-root>/<ID>.json` (ignores `--db`). |
| `--tenants-root DIR` / `$REMEMBER_TENANTS_ROOT` | `./data/tenants` | Directory containing per-tenant store files (used by `--tenant`, `serve`, `tenants`). |
| `--kind K` | `episodic` on `add` | `episodic` \| `semantic` \| `procedural` \| `working`. |
| `--tag a,b` | — | Comma-separated tags; repeatable. Tags are scored during recall. |
| `--importance 0..1` | `0.5` | Importance weight (clamped to `0..1`). |
| `--ttl SECONDS` | — | Entry expires after N seconds; useful for `working`. Expired entries are dropped automatically on load/query. |
| `--limit N` | `5` (`recall`), `20` (`list`) | Maximum number of results. |

Global flags (`--db`, `--agent`) must appear **before** the subcommand. Legacy env var `$AGENT_MEMORY_DB` is still accepted as a fallback for `--db`.

## How Recall Works

1. Query and content are tokenized (lowercased, split on non-alphanumerics, common English/Indonesian stopwords such as `"the"`, `"yang"`, `"dan"` are removed).
2. Per-entry score:
   - **BM25** over content tokens (+speaker tokens when present): rare matching tokens (high IDF) contribute more; ubiquitous tokens contribute almost nothing.
   - Query tokens matching **tags**: `+1.5` bonus per token.
   - **cosine** × `2.0` from the embedding provider selected via `--embedding`: default `hash` (local feature-hashing), or `gemma-q4` — local 4-bit EmbeddingGemma 300M (`embeddings` feature).
   - MCP/REST recall results include per-entry `cosine` (raw similarity `0..1`, rounded to 3 decimal places) so clients can threshold or debug the semantic signal without re-embedding.
   - **importance** × `0.5`, **recency** exponential decay against event time (30 days old ≈ × `0.37`), plus a small bonus from **access count**.
3. An entry qualifies if it has a matching token or embedding similarity ≥ `0.55` (unless the query is empty).

**Tokenization** uses lowercasing + light stemming (plural `-s/-ies/-es`, past tense `-ed`, progressive `-ing`, adverb `-ly`, with doubled-consonant stripping), so `prefer` matches `preferred`, `run` matches `running`, and `move` matches `moved`. English and Indonesian stopwords are stripped.

**Signal fusion** defaults to weighted sum (`additive`) because BM25 magnitude carries useful signal. `REMEMBER_FUSION=rrf` enables weighted Reciprocal Rank Fusion (BM25 `1.0` / cosine `0.5` / tag `1.0`, `k=60`) — provided for experiments, **not** default, because on LoCoMo RRF lowered Recall@5 (see tables below). Default hashing embeddings are local and deterministic — no external model required, though this is lexical similarity rather than neural semantic embedding.
4. Recalled entries increment their `access_count` for subsequent recalls.

Note: exact dedup is **not** forced when `--no-dedup` is passed; by default `add` merges near-duplicates (cosine ≥ 0.92). In Rune scripts, check `mem_recall` before `mem_remember` if you need custom deduplication.

## JSONL Export / Import

Back up, migrate across machines, and merge stores:

```sh
# All entries (including precomputed embeddings)
remember export backup.jsonl
remember --tenant work export work-backup.jsonl

# A single kind only
remember export facts.jsonl --kind semantic

# Load into another store / machine
remember --db restored.json import backup.jsonl
# ID conflict: --on-conflict skip (default, local entry wins)
#              or --on-conflict overwrite (imported entry wins)
```

Re-running the same import with `skip` is idempotent (0 entries rewritten). Embeddings are preserved verbatim when the model matches, so imported stores do not need to recompute vectors.

## Memory Consolidation

`remember consolidate` mimics memory consolidation: similar episodic/working entries (cosine ≥ threshold, default `0.62`) are clustered, each cluster is distilled into **one semantic fact** (`--llm` uses the LLM configured via `REMEMBER_LLM_*`; without it, a local extractive summary is used), and the source entries are **superseded** — nothing is deleted, so point-in-time recall can still inspect the original episodes.

```sh
remember consolidate [--threshold 0.62] [--max-clusters 10] [--session-scoped] [--llm]
                     [--dry-run]
remember --tenant work consolidate --session-scoped --llm
```

Ingesting a conversation first and then consolidating is a common workflow:

```sh
remember ingest chat.jsonl --window 1 --dates   # turns become episodic + session: tag
remember consolidate --threshold 0.1 --llm      # distill into semantic facts
```

Consecutive turns with the same event timestamp are automatically tagged `session:<n>` during ingestion, so `--session-scoped` restricts clusters to one session, and `embed-sessions`/session-level fusion work out of the box.

## Scheduled Reflection (Maintenance Pass)

`remember reflect` is a maintenance pass suitable for periodic execution (cron / Task Scheduler):

```sh
# daily cron at 03:00:
0 3 * * * remember --tenant work reflect --threshold 0.3 --llm --prune-after-days 30
```

Two steps in one pass:
1. **Consolidation** — same as `consolidate` (cluster → fact → supersede).
2. **Prune** — hard-delete entries that were superseded more than `--prune-after-days` ago (default `30`; `never` disables hard-deletion). Retention is measured from the supersede timestamp, not the event date. Legacy entries without a recorded supersede timestamp are not pruned automatically. Bi-temporal history stays intact inside the retention window; point-in-time recall remains accurate for the retained period.

Other options: `--no-consolidate` (prune only), `--dry-run` (preview without modifying anything, reporting how many entries would be pruned and consolidated).

From MCP, the equivalent tool is `remember_reflect` (arguments `threshold`, `prune_after_days`, `dry_run`, `tenant`). The server can also run this pass automatically in the background:

```sh
# HTTP: tokio task every N seconds
remember serve --http --reflect-every-secs 21600
# stdio: background OS thread (stdin loop remains unblocked)
remember serve --reflect-every-secs 3600
```

### Per-Tenant Schedule (`schedule.json`)

Place `schedule.json` in `tenants-root` to configure reflection per tenant:

```json
{
  "default": {"every_secs": 3600, "threshold": 0.3},
  "alice":   {"every_secs": 0},
  "work":    {"every_secs": 600, "threshold": 0.55, "prune_after_days": 7}
}
```

- `every_secs: 0` disables reflection for that tenant (e.g., `alice`).
- Tenants without an entry inherit `default`; `--reflect-every-secs` only acts as a fallback when `schedule.json` does not specify an interval.
- `threshold` and `prune_after_days` override reflection defaults for that tenant (chatty tenants can use a lower threshold without affecting others).
- The file is reloaded only when it changes (`mtime`+`size` fingerprint) — editing `schedule.json` while the server is running takes effect on the next pass without restart or repeated parsing overhead. Invalid tenant IDs are rejected on load.

Consolidated facts are tagged `consolidated` and merge tags from their source entries (including `session:` tags so session-level fusion continues to work). Superseded entries are excluded from subsequent clustering passes, making a second pass a no-op. From MCP, the equivalent tool is `remember_consolidate`.

## Audit Log (JSONL, Append-Only)

Every store mutation can be recorded to an append-only JSONL audit log with monotonic sequence numbers across restarts. Enable it with `REMEMBER_AUDIT=1`; it covers every path:

- **CLI / Rune scripts / stdio MCP / library** — hooked at the `MemoryStore` level itself, so every `add`/`forget`/`supersede`/`ingest` writes to `<store-dir>/audit/tenants/<tenant>.jsonl`.
- **MCP HTTP** — the dispatcher also logs summaries to the same location under `tenants-root` (including `consolidate`/`reflect`, which are not a single store-level event).

```json
{"ts":1797322840,"seq":3,"tool":"supersede","tenant":"default","entry_id":"m_...","change":"superseded","extra":{"new_id":"m_...","old_id":"m_..."}}
```

Audit write failures do not block mutations (the store is already saved) — they are only logged to stderr.

`remember::audit::replay` can replay supported operations such as `add`, `forget`, and `supersede`. The audit log is not a replacement for full store backups. Legacy logs placed directly under `audit/` are not read by MCP. Do not move them into `audit/tenants/` without verifying their contents and owner: legacy logs may mix tenant data or contain credentials.

**Read via MCP**: tool `remember_audit` returns one tenant's log events across both transports (stdio and HTTP) — arguments `tenant`, `limit` (tail N newest, default `50`), `tool` (tool-name filter), and `since_seq` (events with a higher `seq` only, for incremental polling):

```json
{"name": "remember_audit", "arguments": {"tenant": "live", "since_seq": 42, "limit": 100}}
```

Agent clients can poll the log with `since_seq` to follow mutations without keeping an SSE stream open.

**Push notifications on stdio**: `remember serve` with `REMEMBER_STDIO_NOTIFY=1` writes `notifications/resources/updated` to stdout (one JSON line per change, interleaved between responses) for every entry mutation. Per JSON-RPC, stdio clients must tolerate notifications arriving between responses — this now powers real per-entry pushes:

```
{"id":1,"result":...}                                          <- add response 1
{"jsonrpc":"2.0","method":"notifications/resources/updated",
 "params":{"uri":"memory://nt/m_...","change":"created"}}       <- push
{"id":2,"result":...}                                          <- add response 2
{"jsonrpc":"2.0","method":"notifications/resources/updated",
 "params":{"uri":"memory://nt/m_...","change":"created"}}
```

## Token Management (`auth` CLI)

`remember auth` manages `tokens.json` from the command line without manual file editing:

```sh
remember auth grant web-token alice,work      # tenant list (+ optional quota)
remember auth list                            # list all tokens and grants
remember auth rotate web-token                # new 64-hex token; old token stops working immediately
remember auth revoke web-token                # delete token
```

Rotation swaps the token key while keeping the same grants; the old token stops working on the next request (the file is reloaded per request). Generated tokens are 64 hex characters long. These tokens gate MCP HTTP (`Authorization: Bearer`) and stdio (`REMEMBER_TOKEN`), and `max_entries` can be added in `tokens.json` to enforce write quotas.

Every token change is recorded in a **dedicated token audit log**: `<tenants-root>/admin-audit/auth.jsonl` — append-only, monotonic `seq` across restarts, one line per grant/revoke/rotate with `actor: "cli"`:

```json
{"ts":1797328590,"seq":1,"action":"grant","tenants":["alice","work"],"actor":"cli"}
{"ts":1797328590,"seq":2,"action":"rotate","tenants":["alice","work"],"actor":"cli"}
{"ts":1797328614,"seq":3,"action":"revoke","tenants":[],"actor":"cli"}
```

New logs do not store bearer tokens. Restrict access to legacy `audit/auth.jsonl` files and rotate any tokens that may have been exposed. `subscribe`/`unsubscribe` events store the client label and tenant in the admin log.

## Multi-Tenant

Multiple agents, users, and projects can share one installation without seeing each other's memories — each tenant has its own store file under one root directory, so isolation is complete: recall scores, deduplication, access counts, and supersession chains never cross tenants.

```sh
# Store and recall inside a tenant scope (file: data/tenants/alice.json)
remember --tenant alice add "Alice prefers tea" --kind semantic
remember --tenant alice recall "tea"

# List all tenants + entry counts per kind
remember tenants list
#   alice  total=1  episodic:0 semantic:1 procedural:0 working:0  (data\tenants\alice.json)
#   bob    total=3  ...

# Delete a tenant (removes its store file)
remember tenants delete alice
```

Tenant ID rules: 1–64 characters from `A-Z a-z 0-9 _ - .`, starting with an alphanumeric character — `../evil`, `a/b`, and Windows reserved device names (`con`, `nul`) are rejected, so IDs cannot escape the root directory. Default root: `data/tenants/` (override via `--tenants-root` or `REMEMBER_TENANTS_ROOT`). Default tenant: `default` (env `REMEMBER_TENANT`).

## MCP Server (Model Context Protocol)

`remember serve` runs an MCP server — stdio (default) or **streamable HTTP** (JSON-RPC 2.0, protocol `2024-11-05`). Both transports take one JSON request per line (stdio) or per POST (HTTP), return JSON on stdout/body, and log to stderr.

**stdio** (Claude Desktop, etc.):

```json
{
  "mcpServers": {
    "remember": {
      "command": "D:/path/to/remember.exe",
      "args": ["serve", "--tenants-root", "D:/path/to/data/tenants"],
      "env": { "REMEMBER_TENANT": "default" }
    }
  }
}
```

**HTTP** (requires `--features mcp-http`):

```sh
remember serve --http                       # http://127.0.0.1:7650/mcp
REMEMBER_HTTP_TOKEN=secret remember serve --http 0.0.0.0:7650
# in-process scheduled reflection: consolidate+prune every 6 hours:
remember serve --http --reflect-every-secs 21600
```

`GET /health` is unauthenticated for load balancers. `/mcp` accepts POST (JSON-RPC; `initialize` sets `Mcp-Session-Id`, which subsequent requests must send) and replies `202` for notifications.

**SSE push**: `GET /mcp?tenant=<id>` opens a Server-Sent Events stream (server-initiated, per streamable HTTP transport). Subscribers immediately receive `notifications/initialized` (hello), followed by one `notifications/resources/updated` (`hint: "store changed"`) event whenever any mutating tool (`add`, `forget`, `supersede`, `consolidate`, `reflect`) succeeds for any client — built-in keep-alive prevents proxies/load balancers from dropping the stream. Without a session header, the stream emits one `error` event and closes. All auth gates (`REMEMBER_HTTP_TOKEN`, `tokens.json`) apply to GET as well.

**Per-entry subscriptions**: `resources/subscribe` / `resources/unsubscribe` with URI `memory://<tenant>/<entry-id>` (entry must exist; tenant must be granted to the token). On the stream side, pass `?subscribe=` with a comma-separated URI list — subscribers only receive events for listed URIs, with `uri` and `change` (`created` / `superseded` / `deleted`) in the payload:

```
GET /mcp?tenant=live&subscribe=memory://live/m_6b20f159_0_710ffa94

event: message
data: {"jsonrpc":"2.0","method":"notifications/resources/updated",
       "params":{"uri":"memory://live/m_6b20f159_0_710ffa94","change":"superseded"}}
```

**Subscription persistence**: include `"client": "<id>"` in `resources/subscribe`/`unsubscribe` — the URI list is saved atomically (tmp+rename) to `<tenants-root>/subscriptions.json`. After a server restart, the client simply reconnects with `?client=<id>` and the server reloads its URI list from disk — no need to re-subscribe one by one. The final `unsubscribe` removes the client entry from the file.

### Per-Tenant Auth (`tokens.json`)

On top of the server-wide token, place `tokens.json` in `tenants-root` to map tokens to allowed tenants plus optional per-tenant write quotas:

```json
{
  "alice-token": {"tenants": ["alice"], "max_entries": 1000},
  "ops-token":   {"tenants": ["alice", "bob"]}
}
```

- Reloaded on every request — new tokens take effect without restarting.
- An empty `tenants` array grants no access to any tenant.
- `max_entries` (optional): `remember_add` is rejected (error `-32603`) once the tenant reaches the limit; recall/list remain allowed.
- The target tenant comes from the tool's `tenant` argument; tokens without access to that tenant receive error `-32000`.
- For shared deployments, set `REMEMBER_REQUIRE_TENANT_AUTH=1` so the server denies tenant access even if `tokens.json` is absent at startup. Invalid policies are always rejected. Once a policy is detected, removing the file does not open access until restart.
- When using two distinct tokens, send `X-Remember-Server-Token` for `REMEMBER_HTTP_TOKEN` and `Authorization: Bearer` for the tenant token.
- On Windows, use lowercase tenant IDs so two IDs cannot alias the same file. `tokens`, `subscriptions`, and `schedule` are reserved names.

All tools are tenant-scoped; `tenant` is taken from tool arguments, falling back to `REMEMBER_TENANT`, then `"default"`.

| Tool | Arguments | Purpose |
|---|---|---|
| `remember_add` | `content`, `kind?`, `tags?`, `importance?`, `ttl_seconds?`, `id?`, `metadata?`, `agent?`, `tenant?` | Store a memory; near-duplicates (cosine ≥ 0.92) are merged instead of duplicated. With an explicit `id`: deterministic upsert — same ID replaces the old entry (cosine dedup skipped). `metadata` (object) and `agent` (`agent_id` attribution) are stored as well. |
| `remember_recall` | `query`, `kind?`, `limit?`, `agent?`, `filter?`, `tenant?` | Hybrid recall, sorted by score. `agent` filters `agent_id`; `filter` (object) filters metadata (subset match). |
| `remember_recall_multi_hop` | `query`, `kind?`, `limit?`, `tenant?` | Multi-hop recall: compound questions are split into sub-queries ("when did X move **and** who helped?"), merged, and entries matching multiple hops receive a boost. |
| `remember_list` | `kind?`, `limit?`, `agent?`, `filter?`, `tenant?` | Newest entries first, optional `agent`/metadata filters. |
| `remember_get` | `id`, `tenant?` | Fetch a single entry by ID. |
| `remember_forget` | `id`, `tenant?` | Delete one entry. |
| `remember_forget_where` | `filter`, `tenant?` | Bulk-delete all entries whose metadata contains every key/value pair in `filter` (cascade delete by `documentId`/`productId`/`sourceId`). |
| `remember_forget_agent` | `agent`, `tenant?` | Bulk-delete all entries belonging to one agent ID. |
| `remember_clear` | `tenant?` | Clear an entire tenant store; returns the number of deleted entries. |
| `remember_supersede` | `old_id`, `new_id`, `tenant?` | Non-destructive bi-temporal correction. |
| `remember_consolidate` | `threshold?`, `max_clusters?`, `session_scoped?`, `tenant?` | Distill clusters of similar episodic/working entries into one semantic fact and supersede the originals (see [Memory Consolidation](#memory-consolidation)). |
| `remember_stats` | `tenant?` | Total count plus breakdown by kind. |
| `remember_doctor` | `tenant?` | Read-only deployment self-check diagnostics: store integrity, tenant files, audit, sidecars, env, disk space. Returns `healthy` + `[ok]/[warning]/[fail]` findings — agents can check deployment health without shell access. |
| `remember_audit` | `tenant?`, `limit?`, `tool?`, `since_seq?` | Read tenant audit log (tail N newest; filter by tool/`seq` for incremental polling). |
| `remember_reflect` | `threshold?`, `prune_after_days?`, `dry_run?`, `tenant?` | Maintenance pass: consolidation + hard-deletion of old superseded entries. |

MCP resource: `stats://<tenant>` (via `resources/list` / `resources/read`) exposes total count and the 10 newest entries for that tenant. Other supported methods: `initialize`, `ping`. Notifications (`notifications/initialized`, `cancelled`) are accepted without replies; JSON-RPC batches (arrays of requests) return batch responses. Unknown tool → error `-32603`; unknown method → `-32601`.

## REST Surface (HTTP, without MCP handshake)

For apps (Bun/Node adapters, etc.) that do not need the MCP protocol, the HTTP server (`remember serve --http`) exposes the same plain-JSON API under `/v1/*` — same bearer tokens, same per-tenant auth + write quota rules, and mutations are still audited and push SSE events. No `Mcp-Session-Id` session; one request, one JSON reply.

| Endpoint | Body / Query | Response |
|---|---|---|
| `POST /v1/memory` | `{tenant?, id?, agent?, content, kind?, tags?, importance?, metadata?, ttlSeconds?}` | Stored entry (explicit `id` = upsert) |
| `POST /v1/recall` | `{tenant?, query, kind?, limit?, agent?, filter?}` | `{results: [...]}` sorted by score |
| `POST /v1/list` | `{tenant?, kind?, limit?, agent?, filter?}` | `{entries: [...]}` newest first |
| `POST /v1/forget` | `{tenant?, id}` | `{forgot: true/false}` |
| `POST /v1/forget-where` | `{tenant?, filter}` | `{deleted: n}` |
| `POST /v1/forget-agent` | `{tenant?, agent}` | `{deleted: n}` |
| `POST /v1/clear` | `{tenant?}` | `{deleted: n}` |
| `POST /v1/supersede` | `{tenant?, old_id, new_id}` | `{superseded: true/false}` |
| `POST /v1/audit` | `{tenant?, limit?, tool?, since_seq?}` | `{events: [...], log_path}` |
| `GET /v1/stats?tenant=` | — | `{total, by_kind: {...}}` |

REST errors use `{"error": "<CODE>", "message": "..."}` with appropriate HTTP status codes (`400` invalid input, `401` token error, `403` tenant forbidden / quota exceeded). `/v1/health` and `/health` are unauthenticated.

```sh
REMEMBER_HTTP_TOKEN=secret remember serve --http 0.0.0.0:7650

curl -X POST http://127.0.0.1:7650/v1/memory \
  -H "Authorization: Bearer secret" -H "Content-Type: application/json" \
  -d '{"tenant":"acme","id":"r-faq-12","agent":"sales",
       "content":"30-day product warranty","kind":"semantic",
       "metadata":{"tenantId":"t1"}}'

curl -X POST http://127.0.0.1:7650/v1/recall \
  -H "Authorization: Bearer secret" -H "Content-Type: application/json" \
  -d '{"tenant":"acme","query":"warranty","agent":"sales","limit":5}'
```

## Scripting with Rune

Scripts are `.rn` files containing `pub fn main()`. The host invokes `main()` inside the Rune VM with these native functions registered:

| Function | Purpose |
|---|---|
| `mem_remember(content, kind, tags, importance) -> id` | Store memory; immediately persisted to disk |
| `mem_remember_ttl(content, kind, tags, importance, ttl) -> id` | Same, with TTL in seconds (`0` = no TTL) |
| `mem_ingest(speaker, content, occurred_at, tags) -> id` | Ingest one conversation turn (`occurred_at` unix; `0` = now) |
| `mem_recall(query, limit) -> [MemoryHit]` | Recall across all kinds, sorted by score |
| `mem_recall_kind(query, kind, limit) -> [MemoryHit]` | Same, restricted to one kind |
| `mem_recall_multi_hop(query, limit) -> [MemoryHit]` | Multi-hop recall: splits compound questions and merges |
| `mem_list(limit) -> [MemoryHit]` | Newest entries first |
| `mem_forget(id) -> bool` | Delete an entry |
| `mem_supersede(old_id, new_id) -> bool` | Mark old entry superseded by new entry |
| `mem_stats() -> [(kind, count)]` | Entry counts per kind |
| `mem_count() -> int` | Total entries |

`MemoryHit` is an external Rune struct exposing: `id`, `agent_id`, `kind`, `content`, `tags`, `importance`, `score`, `created_at`, `access_count`, `speaker` (source speaker, empty if none), and `occurred_at` (event time, unix seconds).

Example (`scripts/agent_example.rn`):

```rune
pub fn main() {
    mem_remember(
        "User prefers concise answers in English",
        "semantic",
        ["preference", "user", "language"],
        0.9,
    );
    // Working memory with a 1-hour TTL:
    mem_remember_ttl("Draft budget numbers", "working", ["finance"], 0.5, 3600);
    // Ingest one conversation turn:
    mem_ingest("Alice", "Alice moved to Berlin", 0, ["life"]);

    println!("total memories: {}", mem_count());

    let hits = mem_recall("user preference language", 5);
    for hit in hits {
        println!("- [{}] {} (score: {})", hit.kind, hit.content, hit.score);
    }
}
```

Run with `remember run scripts/agent_example.rn`; `println!` output from the script goes to host stdout. TTL is available from scripts via `mem_remember_ttl`; `mem_ingest` automatically tags turns with `speaker:<name>`.

## Library (without Rune)

The store can also be used directly from Rust without scripting:

```rust
use remember::memory::{MemoryKind, MemoryStore};
use std::path::Path;

let mut store = MemoryStore::load(Path::new("data/memory.json"), "main-agent")?;

let entry = store.remember(
    "User prefers concise answers in English",
    MemoryKind::Semantic,
    vec!["preference".to_string(), "user".to_string()],
    0.9,
    None, // optional TTL in seconds
)?;

let hits = store.recall("preference user", None, 5);
for hit in hits {
    println!("{} (score: {:.2})", hit.entry.content, hit.score);
}

store.forget(&entry.id)?;
```

## LoCoMo / LongMemEval Benchmarks

The benchmark harness follows the standard three-stage pipeline (*indexing → retrieval → reading*):

```sh
# compare multiple benchmark results side-by-side (ablation sweep):
remember compare tbias-base.json tbias-3.json tbias-5.json
# row label: --key config (default) or --key name (filename)
```

1. **Public datasets** — LoCoMo (10 long conversations, ~1,540 questions: multi-hop, temporal, open-domain, single-hop, adversarial) and LongMemEval (500 questions, 5 types: single/multi-session, temporal, knowledge-update, abstention).
2. **Ingestion (session decomposition)** — each speaking turn becomes a separate episodic entry with `speaker`, `dia_id`/`session:<id>` tags, and `occurred_at` from the session date, grounding temporal questions.
3. **Hybrid retrieval** — BM25 + local cosine embeddings as described above.
4. **Reading** — two readers: `extractive` (offline, no API key; answer = concatenated retrieved evidence, representing a QA floor) and `llm` (built with `--features llm`, using any OpenAI-compatible endpoint via `REMEMBER_LLM_API_KEY`/`OPENAI_API_KEY`, `REMEMBER_LLM_MODEL`, `REMEMBER_LLM_BASE_URL`).

```sh
cargo build --release
./target/release/remember bench \
  --dataset data/locomo10.json --format locomo \
  --reader extractive --limit-items 3 --topk 5 --out report.json

# with a cloud LLM reader (requires API key):
cargo build --release --features llm
REMEMBER_LLM_API_KEY=... REMEMBER_LLM_MODEL=gpt-4o-mini \
  ./target/release/remember bench \
  --dataset data/locomo10.json --format locomo --reader llm --topk 5

# ... or a local LLM with no API key (localhost endpoint):
REMEMBER_LLM_BASE_URL=http://localhost:11434/v1 REMEMBER_LLM_MODEL=llama3.1:8b \
  ./target/release/remember bench \
  --dataset data/locomo10.json --format locomo --reader llm --topk 5

# reader prompt style (--features llm): short (default) | evidence | steps | timeline | temporal
# via --reader-mode (timeline|temporal) or env REMEMBER_READER_PROMPT;
# timeline sorts evidence chronologically oldest-first; temporal asks the model
# to extract (event, date) pairs before answering — for temporal/multi-hop questions.
# The report config line (reader=...) always reflects the style actually executed.
REMEMBER_READER_PROMPT=timeline ./target/release/remember bench \
  --dataset data/locomo10.json --format locomo --reader llm --topk 5
./target/release/remember bench \
  --dataset data/locomo10.json --format locomo --reader llm \
  --reader-mode temporal --topk 5

# OpenRouter endpoint: :free models live here; for reasoning models,
# REMEMBER_LLM_REASONING=off disables the reasoning channel (latency 20 s -> 1 s)
REMEMBER_LLM_BASE_URL=https://openrouter.ai/api/v1 \
REMEMBER_LLM_MODEL=nvidia/nemotron-3.5-lightning:free \
REMEMBER_LLM_REASONING=off \
  ./target/release/remember bench \
  --dataset data/locomo10.json --format locomo --reader llm --topk 20

# two-pass multi-hop reader: pass 1 asks for missing links, pass 2 answers
# using that plan (requires --multi-hop so hop groups are built)
./target/release/remember bench \
  --dataset data/locomo10.json --format locomo --reader llm \
  --reader-mode multi --multi-hop --topk 20
```

To measure planner value, compare `--reader-mode multi-direct` (single call) with `--reader-mode multi-plan` (planner + answerer). Both automatically enable multi-hop retrieval and render the same packed evidence block. Packing keeps each entry ID once, prioritizes top candidates from each hop, and fills the remaining budget from the combined ranking. `--topk` caps entry count; `--evidence-max-bytes` caps the UTF-8 evidence block per question (default `12288`). Entries that do not fit are skipped rather than truncated. This is not a token limit or full prompt-size cap. Legacy `multi` mode remains available as a historical baseline and does not enforce this budget.

Use the same dataset, split, reader model, and budget across both runs; disable model fallback for planner ablations. Reports record `provider_attempts` and `provider_prompt_bytes` including retries, plus `packed_evidence_bytes` counted once per question. Retrieval scores continue to measure the combined ranking, not the final packed evidence sent to the reader.

Local OpenAI-compatible servers: Ollama (`http://localhost:11434/v1`), LM Studio (`http://localhost:1234/v1`), llama.cpp server (`http://localhost:8080/v1`), and vLLM. For localhost endpoints, `REMEMBER_LLM_API_KEY` may be empty; cloud endpoints require a key.

OpenAI-compatible cloud providers work directly too — for example, TokenRouter with free model `deepseek/deepseek-v4.1-flash-1017-free`:

```sh
export REMEMBER_LLM_BASE_URL=https://api.tokenrouter.com/v1
export REMEMBER_LLM_MODEL=deepseek/deepseek-v4.1-flash-1017-free
export REMEMBER_LLM_API_KEY=...          # never commit the value
export REMEMBER_LLM_MAX_TOKENS=256       # headroom for reasoning tokens
```

Reasoning models (DeepSeek/R1-style) spend tokens on `reasoning_content` before emitting `content`; the reader handles this by supplying `max_tokens` (default `512`, configurable via `REMEMBER_LLM_MAX_TOKENS`), falling back to `reasoning_content` when `content` is empty, and stripping `<think>...</think>` wrappers. Without enough `max_tokens`, answers can truncate to empty strings on these models.

Local neural embeddings (optional, requires `--features embeddings`):

```sh
cargo build --release --features embeddings
./target/release/remember --embedding gemma-q4 bench \
  --dataset data/locomo10.json --format locomo --reader extractive --topk 5
```

`--embedding` can also be set via `REMEMBER_EMBEDDING` and applies to both CLI `recall` and Rune scripts (`mem_recall`). Without it, behavior is unchanged: deterministic local hashing.

GPU via ONNX Runtime CUDA EP (`REMEMBER_EMBED_DEVICE=cuda`, requires `--features embeddings` with `ort` `cuda` + `cudart64_12.dll`/`cublas64_12.dll` on `PATH`) **was not faster on our test machine** (RTX 3070 Ti Laptop): the same 20-item LongMemEval subset took 3,336 s on CPU and the CUDA run never finished; an isolated 1-item probe took 231 s with GPU at only 262 MB / 22% — the EmbeddingGemma graph partitioned back to CPU. Retrying with BGE-base (a BERT graph expected to be CUDA-friendly) **and** cuDNN 9.x from PyPI wheels on `PATH` behaved the same: GPU stayed at 259 MB / 0% while the process saturated CPU threads — the EP silently failed to engage in this build. The only working GPU path on this machine was `llama-server` (Vulkan) over HTTP, which proved unstable for direct session embeddings on long batches (`llama.cpp` encoder assert above 512 tokens). Definitive foreground test: BGE-base + CUDA EP + cudart/cublas 12.9 + cuDNN 9 took 577 s for 2 LME items at GPU 252 MB / 0% — measured silent CPU fallback, not slow GPU execution.

Reported metrics: **retrieval Recall@k** (gold evidence — `dia_id` for LoCoMo, answer session for LongMemEval — appears in top-k), **QA token-F1** and **containment** against the gold answer, average latency per question, and per-category breakdown. A small sample dataset for offline smoke tests lives at `tests/fixtures/sample_locomo.json`.

**Measured baseline** (original LoCoMo, first 3 conversations, 497 questions, extractive reader, top-k 5 — run when this README was written):

| Category | n | `hash` (pre-stemming) | `hash` + stemming | RRF + stemming | + rerank | + qstop |
|---|---|---|---|---|---|---|
| adversarial | 112 | 0.527 | 0.562 | 0.080 | — | — |
| multi-hop | 74 | 0.405 | 0.554 | 0.351 | — | — |
| open-domain | 21 | 0.158 | 0.263 | 0.105 | — | — |
| single-hop | 200 | 0.520 | 0.555 | 0.330 | — | — |
| temporal | 90 | 0.689 | 0.744 | 0.444 | — | — |
| **overall** | **497** | **0.521** | **0.580** | **0.289** | **0.788** | **0.832** |
| all-gold Recall@5 | | 0.495 | — | — | 0.709 | 0.741 |
| QA containment | | 0.159 | 0.179 | 0.099 | — | — |
| latency / question (hash) | | 114 ms* | 34 ms | — | — | — |

All rows above use per-turn ingestion **except** where noted next. **Sliding-window ingestion** (`--window 2`: each entry contains that turn ± 2 neighboring turns from the same session, tagging all included `dia_id`s) completely changes the picture:

| Configuration (hash, additive) | Recall@5 | all-gold@5 | coverage@5 |
|---|---|---|---|
| window 0 (per turn) | 0.580 | 0.495 | 0.533 |
| window 1 | 0.798 | 0.715 | 0.753 |
| **window 2** | **0.826** | **0.745** | **0.783** |
| window 2 + dates | 0.828 | 0.747 | 0.785 |
| window 2 + gemma-q4 | 0.826 | 0.747 | 0.784 |
| window 3 | 0.808 | 0.725 | 0.763 |
| window 2 + rerank20 | 0.788 | 0.709 | 0.746 |
| window 2 + qstop | 0.832 | 0.741 | 0.783 |
| window 2 + sentences | 0.701 | 0.616 | 0.654 |
| sentences only | 0.541 | 0.461 | 0.498 |

Windowing is the largest lever measured in this project (+24.6 points): many LoCoMo answers span adjacent turns, so local context matters far more than tiny units. Strict metrics (all-gold, coverage) rise alongside Recall@5, confirming this is not merely an artifact of packing extra `dia_id`s. Conversely, **splitting by sentence hurts** because conversational context is lost. Rerank and qstop were also rejected: rerank drops overall, and qstop is mixed (any-hit +0.6, all-gold −0.4 — within noise).

On top of windowing, EmbeddingGemma Q4 **no longer increases** total Recall@5 (0.826 → 0.826; all-gold 0.745 → 0.747), though category mix shifts (adversarial 0.938 and temporal 0.900 rise vs comparable hash, multi-hop drops to 0.622) and extractive QA containment reaches 0.272 (hash without window: 0.179). At 840 ms/question latency (vs 34 ms for cached hashing), Gemma is not the default — it is an opt-in with comparable quality at ~25× the cost.

Two findings contradicted initial intuition:

1. **Stemming (tokenization) gave +5.9 points** — larger than switching to neural embeddings (+2.2 points). The largest gains were in `multi-hop` (+14.9) and `open-domain` (+10.5), where wording differs most from the query.
2. **RRF hurt results** (0.580 → 0.289). With a weak semantic signal, ranking-and-summing discards BM25 magnitude: on `adversarial` questions with zero matching tokens, the BM25 list is empty and ranking falls back to near-random cosine similarity. Weighted sum therefore stays default, and RRF remains behind `REMEMBER_FUSION=rrf` for experiments.

### Full LoCoMo Run with LLM Reader (10 conversations, 1,986 questions)

The best retrieval-ablation configuration (window=2 + dates + stemming, additive, top-k 10) paired with a hosted LLM reader (`DeepSeek-v4.1-flash-free` via TokenRouter, short-answer prompt, parallel 4, retry + checkpoint). Results from report file (`data/locomo-llm-full10-top10.json`):

For new runs, `--predictions-out` writes to `PATH.partial` while running and replaces `PATH` on completion. Move partial files or choose a new output path before restarting. The numbers below are historical results, not re-scored after parser and retrieval-state fixes.

| Category | n | Recall@10 | QA F1 | Containment |
|---|---|---|---|---|
| adversarial | 446 | 0.946 | 0.826 | 0.827 |
| multi-hop | 282 | 0.770 | 0.354 | 0.202 |
| open-domain | 96 | 0.565 | 0.192 | 0.167 |
| single-hop | 841 | 0.922 | 0.670 | 0.587 |
| temporal | 321 | 0.810 | 0.391 | 0.271 |
| **overall** | **1986** | **0.871** | **0.592** | **0.515** |

all-gold Recall@10 = `0.771`, evidence coverage@10 = `0.817`, effective latency `1,238 ms/question` (parallel 4; older run latencies include retrieval, newer runs measure reader only — do not compare raw). The top-k 5 version of the same setup: Recall@5 `0.806`, F1 `0.571`, containment `0.487` — so top-k 10 consistently improves QA (+2–3 points, multi-hop containment nearly 2×) at +7% latency cost.

Honest interpretation:

- **Full-dataset retrieval (0.806) beats community "plain search" baselines (0.67–0.71)** on any-evidence recall. This is a retrieval win, not a QA win.
- **QA is not directly comparable to published scores.** Published LLM-judge baselines report 78.25–88.8 accuracy — neither is token-F1/containment. Our containment (every gold token must appear verbatim) is far stricter than a semantic judge: semantically correct paraphrases still score wrong. Do **not** claim judge-equivalent numbers from this table.
- **Clear failure pattern**: adversarial works well (0.84 — reader abstains), single-hop is solid, but **multi-hop (F1 0.299) and temporal (F1 0.357) remain weak despite 0.67/0.76 retrieval**. The next lever is reasoning over retrieved evidence (and write-side representation), not embeddings.
- Step-by-step prompt experiment (`Final:`) on 1 conversation: temporal F1 +12.6 points, multi-hop −6.3, latency +69% — mixed, not adopted as default.
- *Evidence-first* prompt (list facts first, then `Final:`) also rejected: on conversation 1, judge accuracy dropped `0.663 → 0.608` (both multi-hop and temporal dropped) at +55% latency. Prompt engineering on this reader class is saturated — model capacity is the bottleneck, not instruction format.
- *Timeline* prompt (`--reader-mode timeline` or `REMEMBER_READER_PROMPT=timeline`, `--features llm`): evidence sorted chronologically (oldest-first, stable) with instructions to list events in date order before `Final:`. **REJECTED**: GLM judge `162/260 = 0.623` vs short `0.685` (temporal 19/40 vs 21/40, multi-hop 4/37 vs 7/37) — intermediate lists pushed the flash-free reader further from the answer.
- *Temporal* prompt (`--reader-mode temporal` or `REMEMBER_READER_PROMPT=temporal`, `--features llm`): instructs the model to extract `(event, date)` pairs, pick the matching pair, and write `Final: <date>` without guessing. **REJECTED**: GLM judge `163/260 = 0.627` vs short `0.685`; temporal category itself dropped to 13/40 vs short 21/40 (multi-hop alone rose: 10/37 vs 7/37). Token-F1 `0.527` / containment `0.427`. Kept as an experimental flag; default remains `short`. Receipts: `bench-results/locomo-conv4-glm53-temporal-*`.
- OpenRouter reader (`REMEMBER_LLM_BASE_URL=https://openrouter.ai/api/v1`, free model `nvidia/nemotron-3.5-lightning:free`): on held-out conv-4 (260 questions, same retrieval as GLM runs), short style scored token-F1 **0.379** / containment `0.254`, timeline **0.373** / `0.250` — consistent with GLM that timeline does not beat short. `REMEMBER_LLM_REASONING=off` disables OpenRouter's reasoning channel and cuts latency from ~21 s → ~0.9 s per question; without it, reasoning models place answers in the `reasoning` field (now handled as fallback) or exhaust token budgets on chain-of-thought. Receipts: `bench-results/locomo-conv4-nemotron35-*`. No LLM judge was run for these receipts (daily quota exhausted) — token-F1 only. `temporal` mode ran on a DIFFERENT model (`meta/muse-ember-1.1:free`, the only free model remaining) and is **not comparable**: F1 `0.040` because it returned meta-language — `locomo-conv4-muse-ember-temporal-*` is reader-infrastructure evidence only. **Update 2026-12-16 (final receipt)**: a second operator TokenRouter key restored `z-ai/glm-5.3-flash-free` — the SAME reader used in GLM short/timeline/multi receipts — and GLM `temporal` was measured on conv-4 (260 questions, identical config: window=2, dates, top-20, parallel 4). **REJECTED as default**: token-F1 `0.527` / containment `0.427`; GLM judge **163/260 = 0.627** vs short `0.685` — and worse in the temporal category itself (13/40 vs short 21/40; multi-hop 10/37 vs 7/37, all else lower). Receipts: `bench-results/locomo-conv4-glm53-temporal-*`.
- **Reader model fallback** (`REMEMBER_LLM_MODEL_FALLBACK="m1,m2"`): on 429/5xx, the reader rotates to the next candidate and sticks to the last successful model; HTTP 400 rejecting the `reasoning` field is handled inline (strips the field and retries immediately). Status codes are handled manually (`http_status_as_error(false)`), so 429/400/5xx flow through retry logic instead of aborting the benchmark.
- **Quota circuit breaker** (reader, 2026-12-16): 3× consecutive 429s arm a 5-minute cooldown — subsequent requests fail immediately without touching the provider, protecting daily free quotas (1,000 requests/key) from retry storms (incident: 2,026 requests in one day, mostly 429s). Live smoke: failed in 11 s instead of 30 s full backoff. For large sweeps, run a single probe first; if it returns 429, wait for reset.
- **LLM atomic fact extraction at ingestion REJECTED**: on conversation 1, replacing raw turns with extracted facts dropped Recall@20 `0.909 → 0.741` and multi-hop containment `0.406 → 0.094`. Extractor paraphrasing breaks lexical alignment with queries, and windows over facts cover less conversational context. `--extract` stays experimental and off by default.
- Hashing cosine-weight sweep (`0/1/2/4`) and BM25 parameter sweep (`k1 0.9–2.2`, `b 0.5–0.9`) on the 3-conversation subset: all flat (±0.6 points, within noise) — lexical retrieval is saturated here.
- **Multi-hop query decomposition** (`--multi-hop`, split compound queries into sub-queries and merge): **REJECTED by ablation** on subset 3 — multi-hop retrieval stayed identical (`0.635 → 0.635` at top-5; `0.784 → 0.784` at top-20) across all configs (with and without temporal bias), while other categories dropped ~1 point. Confirms diagnosis: `0.635` (top-5) is the lexical retrieval ceiling for multi-hop, not a decomposition bug — two-hop evidence is already retrieved (`0.840@20`), and failures happen in reader synthesis. Flag remains available for other datasets; off by default.
- **Query temporal bias** (`--temporal-bias F` / `REMEMBER_TEMPORAL_BIAS`, default `0` = off): when a query names a year (and/or month), entries whose `occurred_at` falls in that window receive full bias `F` with a linear one-month falloff for neighbors. **3-conversation ablation** (window=2, top-5, extractive reader, 497 questions): overall Recall@5 rose **`0.826 → 0.844`** (bias 5), all-gold@5 **`0.745 → 0.764`**, coverage@5 **`0.783 → 0.801`** — fast rise then plateau (`b1 0.836`, `b2 0.840`, `b3 0.842`, `b5/b8 0.844`), zero regressions across the range, comparable latency. Per category: single-hop `+4.0`, adversarial `+0.8`, temporal `+1.1`; multi-hop/open-domain flat (queries rarely mention dates). **Held-out (conversations 4–6) confirmed**: overall `0.818 → 0.829` (`+1.1`), temporal `+2.2`, open-domain `+3.1`, zero regressions. Top-10 config used in full LLM-reader runs also improved: overall `0.883 → 0.891`, all-gold `0.788 → 0.796`. Recommended as `--temporal-bias 5` for dated conversational workloads; default remains `0` so measured baselines do not shift silently.
- EmbeddingGemma Q4 on the winning config (subset 3): Recall@10 `0.897` vs hashing `0.885` (`+1.2`; adversarial `0.973`, temporal `0.933`). Consistent but small and latency-expensive, so it remains opt-in.

Practical takeaway across all ablations: the right order of improvements is **ingestion context (window) → tokenization (stemming) → signal weighting → then embedding model**, not the reverse — and at this point the bottleneck is no longer retrieval, but reader reasoning over multi-hop and temporal evidence plus write-side representation (fact extraction, dedup, supersession).

\*114 ms was a pre-cache debug build; 34 ms is release + cache with identical results.

The QA numbers above are **not comparable** to published scores (≥0.8) because those papers use LLM readers while ours above used an offline extractive reader. Only retrieval numbers compare fairly; with a strong LLM reader, QA containment rises toward retrieval recall. (Benchmark latency is now dominated by LLM reader calls rather than embeddings: vectors are cached in-process and persisted per entry by default.)

**LLM-judge scoring** (`remember judge --predictions <jsonl>`): answers saved by `bench` (`--predictions-out`) are judged YES/NO by a judge model using the same abstention definition. On conversation 1 (top-20): **judge accuracy `0.663`** vs containment `0.492` — the gap is paraphrase credit that token metrics cannot award. Per category: temporal `0.811` (containment `0.351`), single-hop `0.700`, adversarial `0.745` (matching abstention `0.766`), open-domain `0.615`, multi-hop `0.312` (the judge is actually stricter than containment — answers containing all gold tokens but synthesized incorrectly still score NO). Strong caveat: judge and reader were the same model (`DeepSeek-flash`), creating potential self-preference bias; this is a judge-equivalent estimate, not a replacement for multi-judge protocols.

**Full judge results (1,986 questions, top-20, judge = same reader model):**

| Category | n | Judge accuracy |
|---|---|---|
| adversarial | 446 | 0.675 |
| multi-hop | 282 | 0.309 |
| open-domain | 96 | 0.344 |
| single-hop | 841 | 0.791 |
| temporal | 321 | 0.629 |
| **overall** | **1986** | **0.649** |
| **answerable only** | **1540** | **0.641** |

Compared with published numbers (far stronger readers+judges, so not an equal fight): published baselines report 79.7–88.8 (`gpt-4o-mini`) and 72.2 (Sonnet 5.5 answerer+judge, 1,540 base). We are at **64.1%** on the same base with free flash-class reader/judge — behind, and the failure ordering is instructive: multi-hop retrieval is `0.840@20` while judge is only `0.309`, so multi-hop failure is **evidence synthesis by the reader**, not search. Temporal is similar (recall `0.885`, judge `0.629`). The next measured improvement is reader reasoning over retrieved evidence (and adversarial abstention `0.675` vs regex `0.785` — the judge is stricter on hedged answers).

**Full cross-judge** (same predictions, judge switched to `z-ai/glm-5.3-flash-free`, different family from reader): **0.662** overall and **0.660** answerable-only (single-hop `0.815`, temporal `0.620`, adversarial `0.670`, multi-hop `0.355`, open-domain `0.333`) — slightly *higher* than DeepSeek self-judge (`0.641`), so no material self-preference inflation; judge-swap effect here is ±2 points rather than ±8 as reported across judge families in published benchmarks.

**Held-out (conversations 4–6, not used for tuning)**, best config (additive, window=2, top-20, DeepSeek-flash reader) judged by GLM: **0.658 overall / 0.644 answerable-only** (single-hop `0.839`, adversarial `0.700`, temporal `0.567`, multi-hop `0.316`, open-domain `0.156`) — consistent with full-set `0.660`, showing tuning on conversations 1–3 did not materially inflate held-out scores. Receipts: `bench-results/locomo-heldout-judge-glm.json`. GLM reader on the same held-out (judged by DeepSeek) scored `0.638` answerable-only — tied with DeepSeek (`0.644`), so swapping free flash readers is not the lever. A stronger reader (`deepseek-v4-pro`) was attempted on one held-out conversation, but its free tier hit consecutive 429/403 errors (160 logged errors) and could not finish — an operational free-tier limit, not a quality verdict. Retrying at parallel 1 also failed permanently with 403 from the gateway (`insufficient_user_quota` on paid models; only three `*-free` models available). Local `Qwen2.5-7B-Instruct Q4_K_M` was probed (7,259-token prefill in 5.5 s, 12 tokens/218 ms generation) but halted per operator directive to use the TokenRouter API only with no local servers. **GLM-5.3-flash-free** on the same held-out item (conv-4, skip 3, 260 questions, top-20, window=2, dates) reached token-F1 `0.569` / containment `0.531` (DeepSeek on the same item: `0.565` / `0.450`), judged by DeepSeek (cross-family): **0.669 overall / 0.603 answerable-only** — adversarial `0.885`, single-hop `0.793`, temporal `0.525`, open-domain `0.364`, multi-hop `0.189`. Retrieval Recall@20: `0.904`. Receipts: `bench-results/locomo-heldout-conv4-glm53-{report,judge-deepseek}.json` and predictions. Apples-to-apples comparison on the same item: DeepSeek reader predictions judged by GLM scored `166/260 = 0.638` overall / `0.608` answerable-only (multi-hop 7/37 and temporal 21/40 identical to GLM reader). The 660-question held-out set was completed with the same GLM reader on conv 5–6 (400 questions, token-F1 `0.587` / containment `0.620`). DeepSeek judge failed twice with free-tier 429s (parallel 4 and 1), so final scoring used GLM as judge — noting the +1.6 point self-family bias measured on conv-4 (`0.685` vs `0.669`). Combined 660 questions (GLM judge): **0.676 overall / 0.640 answerable-only** — adversarial 126/160, single-hop 236/280, temporal 53/90, multi-hop 25/98, open-domain 6/32. Receipts: `bench-results/locomo-heldout-conv56-glm53-*`. *Timeline* prompt style was tested on conv-4 with the same judge and **rejected**: `162/260` vs short `178/260`, multi-hop 4/37 vs 7/37, temporal 19/40 vs 21/40, token-F1 `0.496` vs `0.569` (receipts: `locomo-heldout-conv4-glm53-timeline-*`). `Nemotron-30B-free` hit consecutive free-tier 429s and was dropped. GLM reader on item 1 (judged by DeepSeek) scored `0.698` vs DeepSeek `0.663–0.688` — within noise; swapping flash readers does not solve multi-hop (`0.375`).

**Two-pass multi-hop reader** (`--reader-mode multi --multi-hop`: pass 1 asks for missing links per hop, pass 2 answers with the plan + evidence grouped per sub-query; `GLM-5.3-flash-free`, `max_tokens=512`, retry 5× + auto token escalation 2×–4× on `finish_reason=length`) tested on held-out conv-4 (260 q) **improved every answerable category** vs single-pass short: GLM judge **188/260 = 0.723 overall / 0.749 answerable-only** (short: `178/260 = 0.685 / 0.623`); multi-hop **15/37** (short 7/37), temporal **33/40** (21/40), single-hop 96/111 (93/111), open-domain 5/11 (3/11). Cross-family DeepSeek judge confirmed: **183/260 = 0.704 overall / 0.724 answerable-only** (short `174/260 = 0.669 / 0.603`); multi-hop 12/37, temporal 33/40. Token-F1 `0.502` / containment `0.458` (lower than `0.569 / 0.531` due to terser answers). Cost: `15.5 s/question` (vs ~0.8 s single-pass). **Adversarial regression**: 39/61 vs 54/61 — the model corrected false premises instead of abstaining, and the judge expected abstention. Receipts: `bench-results/locomo-heldout-conv4-glm53-multi-*`. Pass 2 was then updated to forbid correcting false premises (v2) and re-run on the same conv-4 (development data for v2, not an independent holdout). **v2 eliminated the regression without losing the gains**: GLM judge **209/260 = 0.804 overall / 0.759 answerable-only** (adversarial recovered to 58/61, multi-hop **17/37**, temporal 30/40, single-hop 100/111), cross-family DeepSeek judge **201/260 = 0.773 overall / 0.719 answerable-only** (multi-hop 13/37, temporal 29/40). Token-F1 `0.574` / containment `0.535` (matching short baseline). Latency remained ~15 s/question. Receipts: `bench-results/locomo-heldout-conv4-glm53-multi-v2-*`. These conv-4 numbers do not prove superiority over published systems: splits, context budgets, and judge protocols are not yet matched.

Separate results for conv 5–6 with the same two-pass v2 reader (400 q, GLM judge **314/400 = 0.785** — adversarial 94/99, multi-hop **30/61**, temporal 34/50, single-hop 151/169, open-domain 5/21; token-F1 `0.620` / containment `0.600`) vs **268/400 = 0.670** for short (same GLM judge). **Combined 660 questions (dev + eval, GLM judge): 523/660 = 0.792 overall / 0.742 answerable-only** — adversarial 152/160, single-hop 251/280, multi-hop **47/98**, temporal 64/90, open-domain 9/32. Compared against single-pass short on the same set and judge (`0.676` overall / `0.640` answerable / multi-hop 25/98), two-pass v2 adds **+11.6 points overall / +10.2 points answerable / +22 multi-hop questions**. Cross-family DeepSeek judge confirmed combined results: **504/660 = 0.764 overall / 0.704 answerable-only** (multi-hop 37/98, temporal 62/90) — GLM vs DeepSeek spread of ±2.9 points on the same set, consistent with the previously measured self-family bias. Latency ~11.5–15 s/question. Caveat: multi-hop uses per-sub-query evidence and two calls, not the same context as short. The delta reflects a pipeline change, not an equal-budget reader ablation. Receipts: `bench-results/locomo-heldout-conv56-glm53-multi-v2-*`.

### LongMemEval-S (session-level, different question coverage)

Same dataset (`longmemeval_s_cleaned.json`, 500 questions), same session-level metric (entries collapsed into session rankings): hashing + window=2, retrieval only, completed in 104 seconds total.

| Session metric | `remember` (hash) | `remember` (BGE GPU) | `remember` (BGE SessionRrf) | Reference session-fusion baseline (Gemma+FTS5, 470 q) |
|---|---|---|---|---|
| any@5 | 0.970 | 0.972 | **0.986** | 0.982 |
| strict@5 | 0.854 | 0.858 | **0.900** | 0.876 |
| coverage@5 | 0.919 | 0.923 | **0.952** | 0.942 |
| any@10 | 0.986 | 0.986 | **0.994** | 0.988 |
| strict@10 | 0.906 | 0.910 | 0.944 | 0.952 |

`remember` covers 500 questions; the reference baseline covers 470 because it excludes 30 abstention questions. Re-scoring on the identical subset is required to claim a win or loss. Furthermore, our retrieval unit remains entries collapsed to sessions (budget of 50 entries examined to form session rankings), not a per-session index — and on LoCoMo (where evidence is turn-level), the same SessionRrf lost to additive (held-out `0.864` vs `0.882`). Session fusion wins on session-level benchmarks; additive wins on turn-level benchmarks. A session-mean variant (cosine to mean turn vector, mimicking whole-session embedding) was even worse on held-out LoCoMo (`0.844`) — mean-pooling dilutes the turn signal needed there. Added as a third list inside SessionRrf (`--sess-mean-list`, weight `0.5` in the hybrid stage), it achieved `any@5 0.982 / strict@5 0.906 / cov@5 0.953 / any@10 0.994 / strict@10 0.946 / cov@10 0.976` on LME-S: the highest strict@5 we have measured. Differences vs the reference baseline are not on the same question set. As the *primary* vector signal (`--fusion session-mean`, replacing max), it was worse (`strict@5 0.886`, `strict@10 0.932`, LoCoMo held-out `0.844`) — mean replacing max is rejected; mean as a half-weight auxiliary list works. The mean-list weight is configurable via `--sess-mean-weight` (default `0.5` — all historical receipts used that value): on hashing LME-S it had virtually no effect (`strict@10 0.794/0.796/0.792/0.790/0.786` for weights `0/0.25/0.5/1.0/1.7` — monotonically decreasing), reflecting weak hash-vector means. A neural API replacement (`openai/text-embedding-3-small` on TokenRouter, chunk size configurable via `REMEMBER_EMBED_CHUNK`) answered one 1536d probe before hitting `403 insufficient_user_quota` ($0.00 balance) — closing the strict@10 gap via stronger API embeddings awaits quota/credentials. BM25 over combined session text (`--sess-bm25-text`, session-level DF replacing max-entry) was also rejected: on the first 300 questions `strict@5 0.763 / strict@10 0.877`, mathematically unable to reach `0.952` strict@10 — stopped and saved as a partial receipt. Moving lexical scoring to session level diluted entry precision that drives `@5`. Aggregating session cosine via **top-2 sum** (`--sess-topk 2`) was also strongly rejected: `strict@5` dropped to `0.824` (busy mediocre sessions outranked a session holding one exact match), and held-out LoCoMo scored `0.856`, below SessionRrf-max (`0.864`).

Direct session-text embedding (chunked and stored in `session_vectors`) also failed to help: worst config on held-out LoCoMo (`0.833`), and the LME-S run crashed `llama-server` repeatedly on long batches (encoder assert at `n_ubatch`). A second direct-session attempt (300-char truncation, batch 4, `-ub 2048`) hit its first 50-question checkpoint after ~35 minutes (~42 s/item, ~19× slower than additive-BGE) and was stopped. Follow-up diagnosis: direct session text was built from windowed entries duplicating each turn up to 5×; `embed_sessions_mode` now deduplicates transcript lines per session (preserving first occurrence), measuring 10.9 s/item on a 2-item GPU HTTP smoke (0 fallbacks). The full direct-dedup LME-S run (fusion `session-mean`) was stopped at checkpoint 150: `strict@5 0.720 / strict@10 0.827` — mathematically capped at `0.948` strict@10 (below the `0.952` reference target) and unable to reach `0.906` strict@5 without 345/350 perfect remaining items. Partial snapshot saved at `bench-results/longmemeval-s-bge-direct-dedup-partial150.json`. Direct-session embedding is therefore closed for the third time: window duplication was not the root cause; mean-pooling persisted entry vectors remains the best measured session representation.

BGE neural adds only `+0.2–0.4` points over hashing here — BM25 over query-overlapping evidence phrases already carries most of the signal. **Truncated RRF also loses** on held-out LoCoMo (conv 4–6, BGE: additive `0.882/0.759/0.813` vs RRF `0.753/0.641/0.691`), matching full-corpus and hashing versions. Session-level RRF operates at *session/event* level with two curated lists (vector + FTS); our entry-level RRF fights window duplication — the fusion structure, not the idea of RRF, is the mismatch. Additive stays default.

Two important notes:

- **Our Gemma path is impractical for this benchmark**: a 20-item subset took 3,336 seconds (vs 5.1 s hashing) for identical results because every item re-embedded ~1,150 windowed entries from scratch. Insert-time embedding into a persistent index avoids that cost — that architectural gap, not the model, drove the latency. Moving embedding to ingest time (vectors are now stored per entry) addresses this prerequisite.
- Our weakest LME-S category matches what published session-level benchmarks report: *partial recall* dominates failures (strict far below any). The remaining lever is granularity/grouping at insert time. Round-robin session diversity (`--sess-diverse`) had no effect (`any@5/strict@5` identical, `strict@10 +0.4`) and was rejected. Session-mean boost (`--sess-boost 2`) added only `+0.4` strict@5 over additive BGE (`0.862` vs `0.858`) — noise, rejected. Session-mean inside SessionRrf (mean entry vector instead of max) gave `any@5 0.982 / strict@5 0.886 / coverage@5 0.945`, below SessionRrf-max (`0.900`) on 500 questions.

### Position vs Published Systems (honest, not yet apples-to-apples)

Published LoCoMo scores below use an LLM reader + LLM judge and are **not directly comparable** to our Recall@5. Listed here to keep targets explicit:

| System (published) | Reported LoCoMo score | Conditions |
|---|---|---|
| Published baseline A (short–CoT) | 79.7 (short prompt) – 88.8 (step-by-step) | `gpt-4o-mini` reader; whole-conversation baseline 73.0–77.5 under same conditions |
| Published baseline A (mini) | 83.2 | `gpt-4.1-mini` reader; whole-conversation 83.1 (practically tied) |
| Published baseline B | 78.25 reference-only / 90.91 source-aware (cat. 1–4) | Local 27B Q4 Qwen reader, 24,000-token evidence cap |

Methodological warning from published evaluations: **switching the judge alone shifts scores by up to 7.2 points; switching the prompt shifts by 9.3 points**. Anyone reporting a single LoCoMo number without specifying reader, prompt, and judge is comparing apples and oranges — including us, until a full LLM-reader run is executed and reported under the same protocol.

## Project Structure

```
src/main.rs       CLI: add/recall/list/get/forget/stats/ingest/export/import/
                  embed-sessions/consolidate/reflect/serve/tenants/bench/run
src/memory.rs     MemoryStore: locked JSON persistence, BM25+embedding hybrid
                  recall, multi-hop decomposition, TTL
src/consolidate.rs Cosine clustering + distillation (extractive / LLM) + supersede
src/reflect.rs    Maintenance pass: consolidation + bi-temporal prune + dry-run +
                  shared scheduler (stdio thread / HTTP task) + schedule.json
src/audit.rs      Append-only per-tenant JSONL audit log + replay
src/tenant.rs     TenantRegistry: per-tenant isolation, anti-path-traversal ID rules
src/mcp.rs        MCP server: stdio + streamable HTTP (mcp-http feature),
                  tools, per-tenant auth, in-process scheduled reflection
src/rune_host.rs  Embedded Rune VM + native `mem_*` module + MemoryHit (Any)
src/bench/        Benchmark harness: dataset parsers, ingestion, readers, metrics
src/embeddings.rs Local EmbeddingGemma 300M Q4 provider (`embeddings` feature)
src/lib.rs        Exports `memory`, `consolidate`, `tenant`, `mcp`, etc.
scripts/*.rn      Example agent scripts
tests/cli.rs      CLI + Rune script + bench + tenant + MCP e2e integration tests
tests/fixtures/   Mini LoCoMo dataset for offline tests
```

## Limitations (Honest)

- Default embeddings are still **lexical** (feature-hashing); neural `gemma-q4` is available with `--features embeddings`. Ingestion now persists vectors by default (`REMEMBER_EMBED_AT_INGEST=0` disables it) so new processes do not have to recompute them.
- The JSON store is **cross-process locked** (advisory lock + read-merge-write on save). For large scale, use the SQLite backend (`--features sqlite`, `.db`/`.sqlite` files): incremental UPSERT + WAL, `O(changes)` saves rather than `O(store)`, and FTS5 index cleanup on delete.
- The MCP server supports stdio and streamable HTTP (one POST per request, optional bearer token); SSE push on `GET /mcp` covers store-changed and per-entry `resources/subscribe` (`memory://<tenant>/<entry-id>` via `?subscribe=`), with persistence across restarts via `subscriptions.json` (`?client=` to restore).
- Auto multi-hop in MCP `remember_recall` only detects compound queries via conjunctions; compound sentences without conjunctions are not split — call `remember_recall_multi_hop` explicitly when needed.
- File-based tenant isolation: `tokens.json` provides per-tenant auth and write quotas across both transports — MCP HTTP uses bearer tokens, stdio uses `REMEMBER_TOKEN`; manage tokens via `remember auth` (`list`/`grant`/`revoke`/`rotate`; rotation generates a new 64-hex token and invalidates the old token immediately), and every change is logged to `admin-audit/auth.jsonl` with monotonic `seq`.
- `remember doctor` runs offline read-only deployment health checks: store integrity (duplicate IDs, dangling `superseded_by`, unpruned TTLs, recall smoke, future timestamps, empty content, mixed embedding models, leftover `.json.tmp` files), unreadable tenant files, audit `seq` continuity (gaps = warning) + unparseable audit lines, `tokens.json`/`subscriptions.json`/`schedule.json` parsing, invalid retrieval env overrides (`REMEMBER_FUSION=bogus`, `REMEMBER_COS_WEIGHT=abc`, etc. — runtime silently falls back to defaults) reported as `fail`, `.db` paths without `--features sqlite` reported as `fail`, and free disk space on the store volume (`<100 MiB` `fail`, `<1 GiB` `warning`). Exits `1` on any `fail`; emits `[ok]/[warning]/[fail]` per check or `--json` for CI/dashboards. MCP tool `remember_doctor` exposes the same results without shell access (`healthy` + `findings`). Diagnostic only — modifies no files.
- Consolidation without `--llm` concatenates sentences (extractive) rather than paraphrasing; fact quality depends on the chosen model with `--llm`. Lower the clustering threshold (default `0.62`) down to e.g. `0.05–0.15` for multi-topic chat turns — hashing cosine between different speakers is low; `--llm` with a low threshold is recommended for conversations.
- Scheduled reflection works in two modes: CLI/cron (`remember reflect`) or in-process (`serve [--http] --reflect-every-secs N` — background OS thread for stdio, tokio task for HTTP), with per-tenant schedules via `schedule.json`. The file reloads automatically when changed (`mtime`+`size` fingerprint), including live while the server runs.

## Version

`remember` 0.1.0 — Rust ≥ 1.88, Rune 0.14.2. Apache-2.0 license (`LICENSE`).
CI (`.github/workflows/ci.yml`) runs tests across the feature matrix (default / `mcp-http` / `sqlite`), plus `clippy -D warnings` and `rustfmt`.
