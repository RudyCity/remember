# AGENTS.md — remember

## Mandatory Language Policy (English for Repo)

- **All repository content MUST be written in English**: code, comments, documentation (`README.md`, `AGENTS.md`, guides), commit messages, pull requests, issues, release notes, and public messages.
- Do not add new non-English text to this repository unless the operator explicitly requests it.
- **Direct chat replies**: Match the user's language (Indonesian is fine when the user chats in Indonesian).

Working guide for agents working on this repository. The rules below are established operator decisions — do not violate them silently.

## Execution Discipline — MANDATORY (`instruction-fidelity` skill)

On every turn, before any action: load the `instruction-fidelity` skill (installed globally at `%USERPROFILE%\.agents\skills\instruction-fidelity`, `SKILL.md` v2.5.96) and execute its contract through completion. This applies to ALL tasks — coding, debugging, refactoring, UI/UX, audits, reviews, and subagent delegation — not only when the skill is named explicitly. `SKILL.md` wins if there is any conflict with this summary.

1. **Declare intent once per turn**: intent, target file scope, plan, and constraints (`C⁻`). Stop and wait for `"Lanjut"` / explicit approval only for destructive, external, irreversible, costly, or shared-owner actions; read-only or explicit low-risk requests proceed directly. Begin subsequent steps with the previous tool result (finding/error/`file:line`), not a repeated declaration.
2. **Preflight & read-before-write**: run `git status` first — parallel work is active (see hard rule no. 5) — then read files before editing.
3. **Minimal diff**: no unrelated reformatting/refactoring and no unrequested new dependencies.
4. **Finish 100%**: cover every in-scope caller, test, and edge case; no `TODO`/stubs, and do not push remaining work back to the operator.
5. **Terminal proof**: confirm build/test/CLI with exit code `0` before claiming done; quote actual output instead of theoretical explanations. Include 1–3 screenshots only when the task touches UI/visual/rendered artifacts.
6. **Circuit breaker**: 2× consecutive failures with the same root cause → stop repeating similar variations, switch hypothesis, or report `BLOCKED` with terminal evidence.
7. **Concise report**: status (`DONE`/`PARTIAL`/`BLOCKED`), links to changed files, and Option C next steps (compact decision table for multi-file tasks, 1–2 lines for small tasks) with no filler.

Do not copy the skill contents into this repository — reference the skill name only. Update the skill with: `git -C "$env:USERPROFILE\.agents\skills\instruction-fidelity" pull`.

## Project Identity

- Name/brand: **`remember`** (binary and crate, not `agent-memory`).
- Stack: **Rust** host + **Rune** scripting integration (https://rune-rs.github.io/). **Do not use RudyLang** — the operator explicitly rejected it.
- CLI: `add` (legacy alias `remember` is still accepted), `recall`, `list`, `forget`, `stats`, `run`, `bench`, `judge`, `embed-sessions`, `consolidate`, `serve`.
- Canonical DB env var: `REMEMBER_DB` (`AGENT_MEMORY_DB` legacy fallback).
- Default store: JSON; optional SQLite via feature `sqlite` for `*.db|*.sqlite|*.sqlite3` paths (entries + FTS5 porter + per-entry and per-session vectors in `session_vectors`).
- Default embedding: deterministic local hashing. Neural embeddings are opt-in.

## Operator Hard Rules

1. **Always use FREE models.** Only `*-free` models on TokenRouter:
   - Primary reader: `z-ai/glm-5.3-flash-free`
   - Judge/alternative: `deepseek/deepseek-v4.1-flash-1017-free`
   - `deepseek/deepseek-v4.1-flash-1214-free` is also in the free catalog (2026-12-16).
   - `nvidia/nemotron-3-nano-omni-30b-a3b-reasoning:free` is in the catalog but hits consecutive 429s on the free tier — avoid it.
   - Paid models always return 403 `insufficient_user_quota` on this key ($0.00 balance). **Do not** waste time retrying them.
   - **Status 2026-12-16: the operator provided a valid new TokenRouter key** (via process env var `REMEMBER_LLM_API_KEY`; never write its value to files or commits). The old key returned 401 and was discarded. `/v1/models` OK (174 models); GLM free and DeepSeek free respond. Paid/embedding API quota remains $0.00.
2. **No local servers.** Do not run `llama-server`/Ollama for either reader or embeddings. All external LLM/embedding traffic goes through the TokenRouter API (`https://api.tokenrouter.com/v1`). The API embedding route (`openai/text-embedding-3-small`) is also out of quota — treat it as blocked until the operator tops up.
3. **Never write real API keys** into files, README, commits, logs, or summaries. Keys live only in process env vars (`REMEMBER_LLM_API_KEY` / `REMEMBER_EMBED_API_KEY`).
4. **Do not claim overall superiority** over large systems before equal-k, full-dataset evidence with an explicit judge protocol. Report partial wins honestly, including losses.
5. **Parallel work is active in the same workspace** (especially `src/mcp.rs`, `src/tenant.rs`, parts of `src/audit.rs`, `src/auth.rs`, `src/reflect.rs`, and changes in `src/main.rs` / `src/lib.rs` / `src/memory.rs`). Treat them as user work: inspect current contents/diffs before editing those files, and never overwrite without reading.
6. **OpenRouter key (2026-12-16)**: the operator provided an OpenRouter key (`sk-or-v1-...`, never write it to files or commits). **Only `:free` models may be used — do NOT use paid models (including `openrouter/auto`, which routes to `gpt-6.2-sol` at ~$0.005/bench question) even if credit remains; operator directive 2026-12-16.** `:free` models have a **daily quota of 1,000 requests per key** (`GET /api/v1/auth/key` → `free_model_daily_requests`), resetting daily (`X-RateLimit-Reset` header; observed: next UTC midnight). GLM-5.3:free and other free models frequently hit consecutive upstream 429s (shared pool overload). Free reasoning models require `reasoning: {enabled:false, exclude:true}` to be fast — the reader sends this when `REMEMBER_LLM_REASONING=off`; without it, latency is ~20 s/question and answers can land in the `reasoning` field (the reader now falls back to it). Some free providers reject the `reasoning` field (400, e.g., `meta/muse-ember`) — the reader automatically retries without it. The reader now supports a fallback chain: `REMEMBER_LLM_MODEL_FALLBACK="m1,m2"` (rotates on 429/5xx, sticky to the last successful model). Receipts `locomo-conv4-nemotron35-{short,timeline}` and `locomo-conv4-muse-ember-temporal` (different model, not comparable) already exist; rerun temporal/multi with nemotron after the daily reset, and calculate the request budget before sweeping (260 questions × retries can far exceed 1,000 — real incident: `used=2026` in one day because 429 retries count in full). **Circuit breaker is active in the reader**: 3× consecutive 429s → 5-minute cooldown; subsequent requests fail immediately without touching the provider until cooldown expires (live smoke: 11 s vs 30 s full backoff). For large sweeps: run a single probe first; if it returns 429, wait for the reset — do not force the benchmark.
7. **Second TokenRouter key (2026-12-16)**: the operator provided a valid TokenRouter key (`REMEMBER_LLM_API_KEY`, never write it to files or commits). `z-ai/glm-5.3-flash-free` responds (requires `REMEMBER_LLM_MAX_TOKENS` ≥ 256 because the reasoning head consumes budget before content). **This is the primary reader for reader-mode comparison receipts** — GLM conv-4 short/timeline/multi receipts already use it, so the GLM `temporal` run compares prompt modes on the SAME reader. GLM latency is ~16 s/question (long reasoning) → 260 questions at parallel 4 ≈ 18 minutes per mode.

## Safe Build & Benchmark Workflow

- The binary at `target/release/remember.exe` can be overwritten by parallel builds without `llm`/`embeddings` features (symptom: `llm reader needs a rebuild with --features llm`). For long benchmarks, always:
  1. `CARGO_TARGET_DIR=data/target-mine cargo build --release --features sqlite,embeddings,llm`
  2. Copy the binary to `data/bench-remember<N>.exe` (incrementing number).
  3. Run the benchmark immediately.
- Test suite: `cargo test --lib --features sqlite,embeddings,llm` (81 tests passing as of 2026-12-16; count grows with parallel work).
- Latest benchmark binary: `data/bench-remember8.exe` (multi-hop retry + automatic token escalation on `finish_reason == "length"`). Initial `max_tokens` still comes from `REMEMBER_LLM_MAX_TOKENS`; if the answer is truncated, the reader retries the same prompt with 2× up to 4× the initial budget. This closes the finding where 19/98 held-out multi-hop predictions were truncated reasoning dumps (~900–1,100 chars) at the 256-token cap.
- Drive `D:` previously hit 100% full (0 GB) and silently killed processes — check `Get-PSDrive D` before long runs; do not accumulate wheel/tool downloads under `data/tools/`.
- Benchmark checkpoints appear only in Phase 3 (after all answers for an item complete in Phase 2). Missing checkpoints ≠ hung. Progress prints every 50 questions to redirected stderr.

## Best Measured Configurations (with receipts in `bench-results/`)

| Benchmark | Configuration | Result |
|---|---|---|
| LongMemEval-S (500 q) | SessionRrf + meanlist (weight 0.5), BGE, window=2 | strict@5 **0.906**, strict@10 0.946 (published session-fusion baseline: 0.876 / 0.952 on 470 q) |
| LongMemEval-S hash | SessionRrf + meanlist, hash | strict@5 0.726, strict@10 0.792 |
| LoCoMo QA held-out conv4–6 (660 q) | additive, window=2, dates, top-20, reader GLM-free | judge GLM 0.676 overall / 0.640 answerable-only; multi-hop 25/98 |
| LoCoMo QA conv-4 (260 q) | same, judged by DeepSeek (cross-family) | 0.669 overall / 0.603 answerable-only |
| LoCoMo QA conv-4, two-pass multi v2 (260 q) | additive, `--reader-mode multi --multi-hop`, max_tokens 512 + escalation, false-premise guard | judge GLM **0.804** overall / 0.759 answerable-only; judge DeepSeek 0.773 / 0.719; multi-hop 17/37 |
| LoCoMo QA combined 660 q, two-pass multi v2 | conv-4 dev (260) + conv-5–6 eval (400); not equal-context with short | judge GLM **0.792** overall / **0.742** non-adversarial; cross-family judge DeepSeek 0.764 / 0.704; multi-hop 47/98 (GLM) / 37/98 (DeepSeek) |
| LoCoMo QA conv-4, prompt-mode sweep (short/timeline/temporal) | same GLM-free reader, GLM judge | short **0.685** > temporal 0.627 > timeline 0.623 — all prompt variations REJECTED; temporal own category 13/40 vs short 21/40 |

The LME-S comparison is not yet equal-set: `remember` covers 500 questions, while the published baseline covers 470. Re-compare on the same subset. Historical LoCoMo scores use different evidence budgets and judge protocols than published systems. **Overall superiority is not yet proven.**

## Measured and REJECTED Approaches — Do Not Retry Without New Evidence

- Entry-level RRF & truncated RRF; session-mean as primary signal; `--sess-topk 2`; `--sess-bm25-text`; session diversity/boost; rerank; qstop; sentence-split; fact extraction replacing turns (item-1 retrieval dropped 0.909→0.741).
- Direct session embedding: worst on held-out LoCoMo (0.833); failed three times on LME-S (`llama-server` crash on long batch, CPU ORT 180 s/item, HTTP direct-dedup stopped at 150/500 with strict@10 ceiling 0.948).
- Steps / evidence-first / **timeline** prompts (GLM timeline conv-4: 162/260 vs short 178/260, multi-hop 4/37 vs 7/37 — rejected).
- Swapping flash readers (DeepSeek↔GLM): within noise (±2 points).
- ORT CUDA EP: does not engage on this machine (GPU measured idle across 3 test paths).
- Local Qwen2.5-7B reader: stopped per operator directive (no local servers), not a quality verdict.

## Benchmark Protocol

- Datasets: `data/locomo10.json`, `data/longmemeval_s_cleaned.json`.
- Verified LoCoMo category mapping: 1=multi-hop, 2=temporal, 3=open-domain, 4=single-hop, 5=adversarial. Empty gold answers are evaluated via **abstention**. Category 5 also contains a few non-empty gold answers; metrics excluding all of category 5 must be labeled non-adversarial.
- Never report tuning conversations as holdout. For v2 reading, keep conv-4 (dev) separate from conv-5–6 (eval).
- The judge should ideally be from a different model family than the reader. Judge-swap effect is measured at ±2 points; GLM self-family bias is measured at +1.6 points — always disclose it.
- Every claimed number must have a JSON receipt in `bench-results/` (config embedded in the JSON). Update `bench-results/README.md` for partial/non-standard receipts with reasons.
- A run mathematically guaranteed not to reach its target from a checkpoint (e.g., strict@10 ceiling < target) may be stopped early — keep its partial snapshot as a receipt and record the math.

## Example Commands (no key values — populate from operator env)

```powershell
$env:REMEMBER_LLM_BASE_URL="https://api.tokenrouter.com/v1"
# $env:REMEMBER_LLM_API_KEY is already set by the operator in this process
$env:REMEMBER_LLM_MODEL="z-ai/glm-5.3-flash-free"
$env:REMEMBER_LLM_MAX_TOKENS="256"
./data/bench-remember<N>.exe bench --dataset data/locomo10.json --format locomo `
  --reader llm --skip-items 3 --limit-items 1 --topk 20 --window 2 --dates `
  --parallel 4 --predictions-out data/pred.jsonl --out data/report.json
```

HTTP embedding (when quota is available): `REMEMBER_EMBED_BASE_URL`, `REMEMBER_EMBED_MODEL`, `REMEMBER_EMBED_API_KEY`, `REMEMBER_EMBED_CHUNK` (default 4; increase for hosted APIs), `REMEMBER_EMBED_PARALLEL` (default 4).

Sweepable retrieval flags: `--cos-weight`, `--tag-weight`, `--sess-mean-list`, `--sess-mean-weight` (default 0.5), `--sess-topk`, `--sess-boost`, `--temporal-bias`, `--reader-mode short|timeline|multi` (+`--multi-hop` for hop groups).
