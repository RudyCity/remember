use crate::memory::{Result, ScoredEntry};

/// Reads retrieved memories and produces an answer to a question.
/// `Send + Sync` so a benchmark can warm multiple in-flight requests at once.
pub trait Reader: Send + Sync {
    fn answer(&self, question: &str, hits: &[ScoredEntry]) -> Result<String>;
    fn name(&self) -> &str;
    /// Downcast hook so transport-specific capabilities (e.g. the LLM
    /// reader's two-pass multi-hop surface) can be reached from generic
    /// bench code without leaking LLM types into every reader.
    fn as_any(&self) -> &dyn std::any::Any;
}

impl Reader for ExtractiveReader {
    fn answer(&self, question: &str, hits: &[ScoredEntry]) -> Result<String> {
        let _ = question;
        Ok(hits
            .iter()
            .map(|h| h.entry.content.trim())
            .collect::<Vec<_>>()
            .join(" "))
    }

    fn name(&self) -> &str {
        "extractive"
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[cfg(feature = "llm")]
fn render_context(hits: &[ScoredEntry]) -> String {
    let mut out = String::new();
    for hit in hits {
        let entry = &hit.entry;
        let when = entry
            .occurred_at
            .map(fmt_date)
            .unwrap_or_else(|| "unknown date".to_string());
        match &entry.speaker {
            Some(speaker) => out.push_str(&format!("[{when}] {speaker}: {}\n", entry.content)),
            None => out.push_str(&format!("[{when}] {}\n", entry.content)),
        }
    }
    out
}

/// Timeline variant: evidence sorted oldest-first (stable for entries
/// sharing a date), so the model reads events in the order they happened.
/// Entries with no `occurred_at` sort last (their date renders as
/// "unknown date").
#[cfg(feature = "llm")]
fn render_context_chronological(hits: &[ScoredEntry]) -> String {
    let mut sorted: Vec<&ScoredEntry> = hits.iter().collect();
    sorted.sort_by_key(|hit| hit.entry.occurred_at.unwrap_or(i64::MAX));
    let sorted: Vec<ScoredEntry> = sorted.into_iter().cloned().collect();
    render_context(&sorted)
}

/// Format unix seconds as YYYY-MM-DD (UTC) without a date library.
pub fn fmt_date(unix: i64) -> String {
    let days = unix.div_euclid(86_400);
    // civil-from-days algorithm (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}")
}

/// Offline baseline reader: the "answer" is the retrieved evidence
/// concatenated verbatim (context dump). No API key needed; QA scores
/// then mostly reflect retrieval quality plus dump precision loss,
/// making it a floor for what an LLM reader would achieve.
pub struct ExtractiveReader;

/// LLM reader over an OpenAI-compatible chat-completions endpoint.
/// Enabled with `--features llm`; reads REMEMBER_LLM_API_KEY (fallback
/// OPENAI_API_KEY), REMEMBER_LLM_MODEL, REMEMBER_LLM_BASE_URL. The API
/// key may be omitted for localhost endpoints (Ollama/LM Studio/llama.cpp),
/// which do not check it. Local examples:
///   Ollama:     REMEMBER_LLM_BASE_URL=http://localhost:11434/v1 REMEMBER_LLM_MODEL=llama3.1:8b
///   LM Studio:  REMEMBER_LLM_BASE_URL=http://localhost:1234/v1  REMEMBER_LLM_MODEL=<loaded model>
///   llama.cpp:  REMEMBER_LLM_BASE_URL=http://localhost:8080/v1  REMEMBER_LLM_MODEL=<model name>
#[cfg(feature = "llm")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptStyle {
    Short,
    Evidence,
    Steps,
    /// Timeline style: evidence is re-sorted chronologically before the
    /// model sees it, and the prompt asks for a one-line timeline before
    /// the final answer. Targets the measured multi-hop/temporal weakness
    /// (retrieval fine, synthesis poor): date ordering is the axis the
    /// reader keeps getting wrong.
    Timeline,
    /// Temporal style: the prompt asks the model to extract explicit
    /// (event, date) pairs from the evidence and ground its answer in the
    /// extracted dates — verifying *which* date answers the question
    /// before writing it. Complements timeline (ordering) with date
    /// selection (matching); aimed at the temporal category.
    Temporal,
}

#[cfg(feature = "llm")]
impl PromptStyle {
    /// Parse a prompt style name (`--reader-mode` / `REMEMBER_READER_PROMPT`).
    /// `None` for anything else, including the orchestration mode `multi`
    /// which is not a prompt style.
    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "short" => Some(PromptStyle::Short),
            "evidence" => Some(PromptStyle::Evidence),
            "steps" => Some(PromptStyle::Steps),
            "timeline" => Some(PromptStyle::Timeline),
            "temporal" => Some(PromptStyle::Temporal),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            PromptStyle::Short => "short",
            PromptStyle::Evidence => "evidence",
            PromptStyle::Steps => "steps",
            PromptStyle::Timeline => "timeline",
            PromptStyle::Temporal => "temporal",
        }
    }
}

#[cfg(feature = "llm")]
pub struct LlmReader {
    api_key: String,
    /// Model candidates: `REMEMBER_LLM_MODEL` first, then
    /// `REMEMBER_LLM_MODEL_FALLBACK` (comma-separated). On a 429/5xx the
    /// caller rotates to the next candidate; the last model that served a
    /// successful request becomes sticky (atomic index) so a bench keeps
    /// using the one live provider instead of re-probing dead ones.
    models: Vec<String>,
    current_model: std::sync::atomic::AtomicUsize,
    /// Consecutive 429 counter across all models; ≥3 arms the cooldown.
    consecutive_429: std::sync::atomic::AtomicU64,
    /// Unix seconds until which all requests are skipped (circuit breaker
    /// armed by 3 consecutive 429s); 0 = no cooldown.
    cooldown_until: std::sync::atomic::AtomicU64,
    base_url: String,
    max_tokens: u32,
    style: PromptStyle,
    /// `REMEMBER_LLM_REASONING=off` sends `reasoning: {enabled: false,
    /// exclude: true}` (OpenRouter semantics) so reasoning models answer
    /// directly instead of burning the token budget and latency on a
    /// chain of thought the reader discards anyway. None = do not send
    /// the field (default; some endpoints reject it).
    disable_reasoning: bool,
    /// Monotonic LLM call counter (for tests and bench diagnostics).
    calls: std::sync::atomic::AtomicU64,
}

#[cfg(feature = "llm")]
impl LlmReader {
    pub fn from_env() -> Result<Self> {
        let base_url = std::env::var("REMEMBER_LLM_BASE_URL")
            .unwrap_or_else(|_| "https://api.openai.com/v1".to_string())
            .trim_end_matches('/')
            .to_string();
        let is_local = base_url.contains("localhost")
            || base_url.contains("127.0.0.1")
            || base_url.contains("[::1]");
        let api_key = std::env::var("REMEMBER_LLM_API_KEY")
            .or_else(|_| std::env::var("OPENAI_API_KEY"))
            .ok()
            .or_else(|| is_local.then(|| "local".to_string()))
            .ok_or("no LLM API key: set REMEMBER_LLM_API_KEY or OPENAI_API_KEY (not needed for localhost endpoints)")?;
        let disable_reasoning = std::env::var("REMEMBER_LLM_REASONING")
            .map(|v| v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("false"))
            .unwrap_or(false);
        let primary =
            std::env::var("REMEMBER_LLM_MODEL").unwrap_or_else(|_| "gpt-4o-mini".to_string());
        let mut models = vec![primary];
        if let Ok(fallbacks) = std::env::var("REMEMBER_LLM_MODEL_FALLBACK") {
            for candidate in fallbacks.split(',') {
                let candidate = candidate.trim();
                if !candidate.is_empty() && !models.iter().any(|m| m == candidate) {
                    models.push(candidate.to_string());
                }
            }
        }
        Ok(Self {
            api_key,
            models,
            current_model: std::sync::atomic::AtomicUsize::new(0),
            consecutive_429: std::sync::atomic::AtomicU64::new(0),
            cooldown_until: std::sync::atomic::AtomicU64::new(0),
            base_url,
            max_tokens: std::env::var("REMEMBER_LLM_MAX_TOKENS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(512),
            disable_reasoning,
            calls: std::sync::atomic::AtomicU64::new(0),
            style: PromptStyle::parse(
                &std::env::var("REMEMBER_READER_PROMPT").unwrap_or_else(|_| "short".to_string()),
            )
            .unwrap_or(PromptStyle::Short),
        })
    }

    /// Build a reader directly from parameters (used by tests and callers
    /// that need to override the env-resolved defaults).
    pub fn with_config(
        api_key: String,
        model: String,
        base_url: String,
        max_tokens: u32,
        style: PromptStyle,
    ) -> Self {
        Self {
            api_key,
            models: vec![model],
            current_model: std::sync::atomic::AtomicUsize::new(0),
            consecutive_429: std::sync::atomic::AtomicU64::new(0),
            cooldown_until: std::sync::atomic::AtomicU64::new(0),
            base_url: base_url.trim_end_matches('/').to_string(),
            max_tokens,
            style,
            disable_reasoning: false,
            calls: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// Override the prompt style after construction (used by the `bench`
    /// CLI so `--reader-mode timeline|temporal` sets the prompt without
    /// requiring the `REMEMBER_READER_PROMPT` env var).
    pub fn set_style(&mut self, style: PromptStyle) {
        self.style = style;
    }

    /// Which prompt style this reader uses (exposed for the bench report
    /// config line so numbers stay attributable to an exact prompt).
    pub fn style_name(&self) -> &'static str {
        self.style.as_str()
    }

    /// How many LLM calls this reader has made (monotonic; used by the bench
    /// config line and tests to verify the 1-call vs 2-call prompt styles).
    pub fn calls_made(&self) -> u64 {
        self.calls.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Raw single-shot completion for the consolidation pipeline (not part
    /// of the Reader Q&A surface). No retries; the caller decides policy.
    pub fn complete(&self, prompt: &str) -> Result<String> {
        self.request_once(prompt)
            .map_err(|e| format!("LLM request failed: {e}").into())
    }
}

#[cfg(feature = "llm")]
impl LlmReader {
    /// `request_once` with the same 5-attempt backoff `answer` uses.
    /// The two-pass path previously called `request_once`/`complete`
    /// bare, so one transient 401/429 in either pass aborted an entire
    /// multi-hundred-question bench (observed 2026-12-15: bench died at
    /// 458 s on a single 401 after ~200 successful answers).
    fn request_retried(&self, prompt: &str) -> std::result::Result<String, String> {
        let mut last_error = String::new();
        for attempt in 0..5 {
            // Circuit breaker: when the shared quota/provider is rejecting
            // everything (3+ consecutive 429s), stop firing requests until
            // the cooldown expires instead of burning the daily cap on
            // doomed retries.
            if self.in_cooldown() {
                return Err(format!(
                    "LLM rate-limit cooldown active after repeated 429s ({last_error})"
                ));
            }
            match self.request_once(prompt) {
                Ok(text) => {
                    self.on_success();
                    return Ok(text);
                }
                Err(e) => {
                    last_error = e;
                    // Rate-limited (429) or provider outage (5xx): try the
                    // next model candidate before sleeping — the point of
                    // the fallback list is that some free providers stay
                    // alive while others are overloaded.
                    let status = last_error
                        .strip_prefix("StatusCode(")
                        .and_then(|value| value.strip_suffix(')'))
                        .and_then(|code| code.parse::<u16>().ok());
                    if let Some(status @ 400..=499) = status {
                        if status != 408 && status != 429 {
                            return Err(last_error);
                        }
                    }
                    if status == Some(429) {
                        self.on_rate_limited();
                    } else {
                        self.on_success();
                    }
                    if attempt < 4 && matches!(status, Some(429 | 500..=599)) && self.rotate_model()
                    {
                        eprintln!(
                            "llm attempt {} failed ({last_error}); switching to model {}",
                            attempt + 1,
                            self.current_model()
                        );
                        continue;
                    }
                    if attempt < 4 {
                        let backoff = std::time::Duration::from_secs(1 << attempt.min(4));
                        eprintln!(
                            "llm attempt {} failed ({last_error}); retrying in {}s",
                            attempt + 1,
                            backoff.as_secs()
                        );
                        std::thread::sleep(backoff);
                    }
                }
            }
        }
        Err(format!("LLM request failed after 5 attempts: {last_error}"))
    }

    /// Two-pass multi-hop answering: pass 1 asks the model which facts it
    /// still needs beyond the retrieved evidence (or confirms it has
    /// enough), pass 2 answers with the evidence re-presented in hop
    /// groups. Targets the measured bottleneck — multi-hop retrieval is
    /// fine (0,840@20) but single-shot synthesis is not — by making the
    /// model plan before it answers. `hops` is the per-question list of
    /// (sub-query, hits) produced by `recall_multi_hop`.
    pub fn answer_multi_hop(
        &self,
        question: &str,
        hops: &[(String, Vec<ScoredEntry>)],
    ) -> Result<String> {
        // Pass 1: plan. Show the model the per-hop evidence and ask what is
        // missing to connect the hops.
        let mut plan_context = String::new();
        for (sub_query, hits) in hops {
            plan_context.push_str(&format!("Sub-question: {sub_query}\n"));
            plan_context.push_str(&render_context(hits));
            plan_context.push('\n');
        }
        let plan_prompt = format!(
            "Question: {question}\n\nWe retrieved evidence per sub-question:\n{plan_context}\n\
             In one short line, state the missing link (if any) needed to connect \
             these facts to answer the question; if the evidence already connects, \
             write: complete"
        );
        // The plan pass wants the raw line, not a `Final:`-extracted answer:
        // `complete` strips markers, and a plan like "need Bob's move date"
        // has no marker anyway — but be explicit about intent.
        let raw_link = self.request_retried(&plan_prompt)?;
        let link = strip_thinking(&raw_link).trim().to_string();
        if link.is_empty() {
            return Err("empty plan from multi-hop pass 1".into());
        }

        // Pass 2: answer with the plan inline, evidence grouped per hop so
        // the synthesis can walk it hop by hop.
        let answer_prompt = format!(
            "Answer the question using only the evidence below.\n\
             Retrieved plan note: {link}\n\n{plan_context}\n\
             Connect the facts across sub-questions when answering. \
             If the question contains a false premise — e.g. it attributes an \
             action, event, or fact to the wrong person, or contradicts the \
             evidence — do NOT correct the premise or substitute another \
             person; write exactly: Final: I don't know. \
             On its own final line, write exactly: Final: <short answer>. \
             If the evidence does not connect, write: Final: I don't know.\n\
             Answer:"
        );
        Ok(self.request_retried(&answer_prompt)?)
    }
}

#[cfg(feature = "llm")]
impl LlmReader {
    /// The model the next request will use (sticky across rotation).
    fn current_model(&self) -> &str {
        let idx = self
            .current_model
            .load(std::sync::atomic::Ordering::Relaxed)
            .min(self.models.len() - 1);
        &self.models[idx]
    }

    /// Rotate to the next candidate model. Returns false when the list is
    /// exhausted (caller keeps retrying the last one).
    fn rotate_model(&self) -> bool {
        let current = self
            .current_model
            .load(std::sync::atomic::Ordering::Relaxed);
        if current + 1 < self.models.len() {
            self.current_model
                .store(current + 1, std::sync::atomic::Ordering::Relaxed);
            true
        } else {
            false
        }
    }

    /// Circuit breaker: when a model has returned 429 this many times in a
    /// row, put it on cooldown so subsequent requests skip it immediately
    /// instead of burning quota on guaranteed-429 probes. The free-tier
    /// daily cap counts every request that reaches the provider, including
    /// doomed retries (measured 2026-12-16: 2,026 requests against a
    /// 1,000/day cap in one bench day, mostly 429s on an overloaded
    /// provider).
    fn on_rate_limited(&self) {
        let consecutive = self
            .consecutive_429
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        if consecutive >= 3 {
            self.cooldown_until
                .store(now_unix_cooldown(), std::sync::atomic::Ordering::Relaxed);
        }
    }

    fn on_success(&self) {
        self.consecutive_429
            .store(0, std::sync::atomic::Ordering::Relaxed);
    }

    /// True while any cooldown is active. Cooldown is shared across the
    /// model list: if every candidate is being rejected by the same
    /// per-key quota, retrying any of them is a waste.
    fn in_cooldown(&self) -> bool {
        let until = self
            .cooldown_until
            .load(std::sync::atomic::Ordering::Relaxed);
        until != 0
            && std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() < until)
                .unwrap_or(false)
    }

    fn request_once(&self, prompt: &str) -> std::result::Result<String, String> {
        let url = format!("{}/chat/completions", self.base_url);
        // A truncated answer (`finish_reason == "length"`) is not an answer:
        // reasoning models can spend the whole budget thinking and return a
        // mid-sentence dump (measured: 19/98 held-out multi-hop predictions
        // were 900-1100-char reasoning fragments cut by the 256-token cap).
        // Retry the same prompt with double the budget, up to 4x the
        // configured cap, before giving up.
        let cap = self.max_tokens.saturating_mul(4).max(self.max_tokens);
        let mut budget = self.max_tokens;
        // Some endpoints reject the `reasoning` parameter outright (HTTP 400,
        // e.g. meta/muse-ember on OpenRouter). After one such rejection the
        // request is retried without it for the rest of this call.
        let mut send_reasoning_off = self.disable_reasoning;
        // Status codes are handled manually here (400-with-body retry below,
        // 429/5xx rotation in request_retried), so they must not abort the
        // call as ureq errors.
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .into();
        loop {
            self.calls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let model = self.current_model().to_string();
            let mut payload = serde_json::json!({
                "model": model,
                "temperature": 0,
                // Reasoning models spend tokens before emitting `content`,
                // so this needs headroom; override via REMEMBER_LLM_MAX_TOKENS.
                "max_tokens": budget,
                "messages": [{"role": "user", "content": prompt}]
            });
            if send_reasoning_off {
                // OpenRouter: disable the reasoning channel entirely so
                // the model answers in `content` directly.
                payload["reasoning"] = serde_json::json!({"enabled": false, "exclude": true});
            }
            let mut response = agent
                .post(&url)
                .header("Authorization", format!("Bearer {}", self.api_key))
                .send_json(payload)
                .map_err(|e| format!("{e:?}"))?;
            let status = response.status().as_u16();
            if status == 400 && send_reasoning_off {
                // Provider rejects the reasoning field: drop it and try again
                // immediately (the model will think in-band instead; the
                // strip_thinking/extract_final pipeline handles that).
                send_reasoning_off = false;
                continue;
            }
            if !(200..300).contains(&status) {
                return Err(format!("StatusCode({status})"));
            }
            let body: serde_json::Value = response
                .body_mut()
                .read_json()
                .map_err(|e| format!("invalid completion response: {e:?}"))?;
            let choice = body
                .pointer("/choices/0")
                .filter(|choice| choice.is_object())
                .ok_or("completion response has no choice")?;
            if choice["finish_reason"].as_str() == Some("length") && budget < cap {
                budget = (budget.saturating_mul(2)).min(cap);
                continue;
            }
            return completion_answer(choice);
        }
    }
}

#[cfg(feature = "llm")]
fn completion_answer(choice: &serde_json::Value) -> std::result::Result<String, String> {
    match choice["finish_reason"].as_str() {
        Some("length") => return Err("completion exceeded its final token budget".into()),
        Some("stop") | None => {}
        Some(reason) => {
            return Err(format!(
                "completion did not finish with an answer ({reason})"
            ))
        }
    }
    let message = &choice["message"];
    let raw = message["content"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            ["reasoning_content", "reasoning"]
                .into_iter()
                .find_map(|key| message[key].as_str().filter(|s| s.contains("Final:")))
        })
        .ok_or("completion has no answer")?;
    let answer = extract_final(&strip_thinking(raw));
    if answer.is_empty() {
        return Err("completion has no answer".into());
    }
    Ok(answer)
}

#[cfg(feature = "llm")]
impl Reader for LlmReader {
    fn name(&self) -> &str {
        "llm"
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn answer(&self, question: &str, hits: &[ScoredEntry]) -> Result<String> {
        let context = match self.style {
            PromptStyle::Timeline => render_context_chronological(hits),
            _ => render_context(hits),
        };
        let prompt = match self.style {
            PromptStyle::Short => format!(
                "Answer the question using only the memories below. \
                 Reply with a short answer (a name, date, or brief phrase). \
                 If the memories do not contain the answer, reply: I don't know.\n\n\
                 Memories:\n{context}\nQuestion: {question}\nAnswer:"
            ),
            PromptStyle::Evidence => format!(
                "Using only the memories below, answer the question.\n\
                 First, list the relevant facts from the memories, one per line starting with '- '. \
                 Then, on its own line, write exactly: Final: <short answer>.\n\
                 If the memories do not contain the answer, write: Final: I don't know.\n\n\
                 Memories:\n{context}\nQuestion: {question}\nAnswer:"
            ),
            PromptStyle::Steps => format!(
                "Answer the question using only the memories below. \
                 Reason briefly step by step, checking who said what and on which dates. \
                 Then, on its own final line, write exactly: Final: <short answer>. \
                 If the memories do not contain the answer, write: Final: I don't know.\n\n\
                 Memories:\n{context}\nQuestion: {question}\nAnswer:"
            ),
            PromptStyle::Timeline => format!(
                "The memories below are sorted oldest to newest. \
                 Answer the question in two steps:\n\
                 1. On separate lines starting with '-', write the relevant events \
                 in the order they happened (earliest first), with their dates.\n\
                 2. On its own final line, write exactly: Final: <short answer>.\n\
                 Use the dates to order events; if two events share a date, keep the \
                 order they appear below. If the memories do not contain the answer, \
                 write: Final: I don't know.\n\n\
                 Memories (oldest first):\n{context}\nQuestion: {question}\nAnswer:"
            ),
            PromptStyle::Temporal => format!(
                "Answer the question about when something happened using only the memories below.\n\
                 First, extract the candidate (event, date) pairs from the memories as lines \
                 starting with '-', one pair per line, in the form '- <event> — <date>'.\n\
                 Then pick the pair that answers the question and, on its own final line, \
                 write exactly: Final: <date or short answer>.\n\
                 Only dates visible in the memories are valid; never guess a date. \
                 If no memory contains the answer, write: Final: I don't know.\n\n\
                 Memories:\n{context}\nQuestion: {question}\nAnswer:"
            ),
        };
        // Free/hosted endpoints occasionally return 500s or drop connections;
        // a benchmark over thousands of questions must not die on one. The
        // rotation + backoff logic lives in `request_retried` so the
        // multi-hop path gets identical behaviour.
        self.request_retried(&prompt)
            .map_err(|e| format!("LLM request failed: {e}").into())
    }
}

/// 5-minute cooldown window armed after 3 consecutive 429s; short enough
/// to recover from transient provider overload, long enough to stop the
/// request storm that burns a 1,000/day free cap in retries.
#[cfg(feature = "llm")]
fn now_unix_cooldown() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() + 300)
        .unwrap_or(0)
}

/// Take the text after the last `Final:` marker (the step-by-step prompt ends
/// with it); fall back to the whole text when the marker is absent.
#[cfg(feature = "llm")]
fn extract_final(text: &str) -> String {
    match text.rfind("Final:") {
        Some(idx) => text[idx + "Final:".len()..]
            .lines()
            .next()
            .unwrap_or_default()
            .trim()
            .to_string(),
        None => text.trim().to_string(),
    }
}

/// Remove `<think>...</think>` wrappers and leading "Answer:" scaffolding that
/// some reasoning models leave in the visible text. Also recognises the
/// prose-style preambles reasoning models emit in `content` when the provider
/// surfaces the reasoning channel as text ("Here's a thinking process:", "Let
/// me analyze...") and no explicit answer line follows: the last non-empty
/// line is usually the actual answer, the rest is the chain of thought.
#[cfg(feature = "llm")]
fn strip_thinking(text: &str) -> String {
    let mut out = text.trim().to_string();
    while let Some(start) = out.find("<think>") {
        match out[start..].find("</think>") {
            Some(rel_end) => {
                let end = start + rel_end + "</think>".len();
                out.replace_range(start..end, "");
            }
            None => {
                out.replace_range(start..start + "<think>".len(), "");
            }
        }
    }
    let trimmed = out.trim();
    let trimmed = trimmed.strip_prefix("Answer:").unwrap_or(trimmed).trim();
    // Nemotron-style visible reasoning: a preamble followed by numbered
    // steps and no Final: marker. Collapse to the last non-empty line
    // (extract_final has already run; the caller passes the whole text for
    // this shape because there is no marker to key on).
    let lower = trimmed.to_ascii_lowercase();
    let looks_like_reasoning = (lower.starts_with("here's a thinking")
        || lower.starts_with("let me analyze")
        || lower.starts_with("let me think")
        || lower.starts_with("let's analyze"))
        && !lower.contains("final:");
    if looks_like_reasoning {
        let last = trimmed.lines().rev().find(|l| !l.trim().is_empty());
        if let Some(line) = last {
            // Drop markdown bullet numbering ("1. **Analyze...**") residue:
            // the final line may still be a step. Prefer a line that does
            // not start with a list marker when one exists among the last
            // few lines.
            let candidates: Vec<&str> = trimmed
                .lines()
                .rev()
                .take(4)
                .filter(|l| !l.trim().is_empty())
                .collect();
            let chosen = candidates
                .iter()
                .find(|l| {
                    let t = l.trim_start();
                    !(t.starts_with('-')
                        || t.starts_with('*')
                        || t.starts_with(char::is_numeric)
                            && (t.len() > 1 && t.as_bytes()[1] == b'.'))
                })
                .copied()
                .unwrap_or(line);
            return chosen.trim().to_string();
        }
    }
    trimmed.to_string()
}

#[cfg(all(test, feature = "llm"))]
mod tests {
    use super::*;
    use crate::memory::MemoryEntry;

    #[test]
    fn extract_final_takes_last_marker_line() {
        assert_eq!(
            extract_final("- fact one\n- fact two\nFinal: Berlin"),
            "Berlin"
        );
        assert_eq!(extract_final("Final: I don't know."), "I don't know.");
        assert_eq!(extract_final("plain answer"), "plain answer");
        assert_eq!(
            extract_final("Final: wrong draft\nbecause reasons\nFinal: right"),
            "right"
        );
    }

    #[test]
    fn strip_thinking_collapses_nemotron_prose_reasoning() {
        // Nemotron via OpenRouter emits its chain of thought in `content`
        // as prose steps with no Final: marker. The last non-list line is
        // the answer.
        let raw = "Here's a thinking process:\n\n1. **Analyze User Input:**\n   - The user asks about hobbies.\n2. **Scan Memories:**\n   - Nate: Playing video games and watching movies.\n\nPlaying video games and watching movies";
        assert_eq!(
            strip_thinking(raw),
            "Playing video games and watching movies"
        );
        // "Let me analyze..." preamble gets the same treatment.
        assert_eq!(
            strip_thinking("Let me analyze the question.\nStep one: check.\nwriting"),
            "writing"
        );
        // Normal answers and Final:-style text must pass through untouched.
        assert_eq!(strip_thinking("Berlin"), "Berlin");
        assert_eq!(
            strip_thinking("Let me analyze.\nFinal: Berlin"),
            "Let me analyze.\nFinal: Berlin",
            "Final: marker present -> not prose reasoning (extract_final handles it)"
        );
    }

    fn scored(content: &str, occurred_at: Option<i64>, speaker: Option<&str>) -> ScoredEntry {
        ScoredEntry {
            entry: MemoryEntry {
                id: format!("m_{content}"),
                agent_id: "test".into(),
                kind: crate::memory::MemoryKind::Episodic,
                content: content.to_string(),
                tags: vec![],
                importance: 0.5,
                created_at: 0,
                updated_at: 0,
                access_count: 0,
                ttl_seconds: None,
                speaker: speaker.map(str::to_string),
                occurred_at,
                embedding: None,
                embedding_model: None,
                valid_from: None,
                valid_until: None,
                superseded_by: None,
                superseded_at: None,
                metadata: None,
            },
            score: 1.0,
            matched: true,
            cosine: 0.8,
        }
    }

    #[test]
    fn chronological_context_sorts_oldest_first() {
        let hits = vec![
            scored("Alice joined in June", Some(1_770_000_000), Some("Alice")),
            scored(
                "Alice moved again in April",
                Some(1_740_000_000),
                Some("Alice"),
            ),
            scored("No date entry", None, Some("Alice")),
            scored(
                "Alice started in January",
                Some(1_700_000_000),
                Some("Alice"),
            ),
        ];
        let text = render_context_chronological(&hits);
        let january = text
            .find("2024")
            .unwrap_or(text.find("January").unwrap_or(0));
        let june = text.find("Alice joined in June").unwrap();
        let no_date = text.find("No date entry").unwrap();
        assert!(
            text.find("Alice started").unwrap() < june,
            "January must precede June"
        );
        assert!(june < no_date, "entries without a date sort last: {text}");
        assert!(january <= june);
        // Plain render keeps the original order (regression guard).
        let plain = render_context(&hits);
        assert!(
            plain.find("Alice joined in June").unwrap()
                < plain.find("Alice moved again in April").unwrap(),
            "plain context is not sorted"
        );
    }

    #[test]
    fn timeline_prompt_shapes_the_llm_request() {
        // Spin a tiny mock endpoint on a random port, point LlmReader at it,
        // and verify the timeline prompt reaches it with chronological
        // memories and the Final marker.
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            // Read until end of headers, then until content-length bytes are
            // consumed, so the response can be written before shutdown.
            let mut request = Vec::new();
            let mut buf = [0u8; 8192];
            loop {
                let n = stream.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    break;
                }
                request.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&request);
                if let Some(header_end) = text.find("\r\n\r\n") {
                    let length = text
                        .lines()
                        .find(|l| l.to_ascii_lowercase().starts_with("content-length:"))
                        .and_then(|l| l.split(':').nth(1))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if request.len() >= header_end + 4 + length {
                        break;
                    }
                }
            }
            let text = String::from_utf8_lossy(&request).to_string();
            let body_start = text.find("\r\n\r\n").map(|i| i + 4).unwrap_or(0);
            let body = text[body_start..].to_string();
            let response = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\r\n{\"choices\":[{\"message\":{\"content\":\"Final: Berlin\"}}]}";
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
            body
        });
        std::thread::sleep(std::time::Duration::from_millis(100));

        let hits = vec![
            scored("Alice joined in June", Some(1_770_000_000), Some("Alice")),
            scored(
                "Alice started in January",
                Some(1_700_000_000),
                Some("Alice"),
            ),
        ];
        let reader = LlmReader::with_config(
            "test".into(),
            "mock".into(),
            format!("http://127.0.0.1:{port}"),
            64,
            PromptStyle::Timeline,
        );
        let answer = reader.answer("Where does Alice live?", &hits).unwrap();
        let body = server.join().unwrap();
        assert_eq!(answer, "Berlin");
        assert_eq!(
            reader.calls_made(),
            1,
            "timeline prompt is single-shot per question"
        );
        assert_eq!(reader.style_name(), "timeline");
        assert!(
            body.contains("oldest to newest"),
            "timeline instruction: {body}"
        );
        assert!(body.contains("Final:"), "final marker instruction");
        let jan = body.find("Alice started in January").unwrap();
        let jun = body.find("Alice joined in June").unwrap();
        assert!(jan < jun, "chronological order in the prompt: {body}");
    }

    #[test]
    fn temporal_prompt_extracts_pairs_and_guards_dates() {
        // Mock endpoint: capture the prompt, answer in the pair+Final shape.
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buf = [0u8; 16384];
            loop {
                let n = stream.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    break;
                }
                request.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&request);
                if let Some(header_end) = text.find("\r\n\r\n") {
                    let length = text
                        .lines()
                        .find(|l| l.to_ascii_lowercase().starts_with("content-length:"))
                        .and_then(|l| l.split(':').nth(1))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if request.len() >= header_end + 4 + length {
                        break;
                    }
                }
            }
            let text = String::from_utf8_lossy(&request).to_string();
            let body_start = text.find("\r\n\r\n").map(|i| i + 4).unwrap_or(0);
            let body = text[body_start..].to_string();
            let response = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\r\n{\"choices\":[{\"message\":{\"content\":\"- signed lease \\u2014 March 2023\\nFinal: March 2023\"}}]}";
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
            body
        });
        std::thread::sleep(std::time::Duration::from_millis(100));

        let hits = vec![scored(
            "Alice signed the lease",
            Some(1_677_686_400),
            Some("Alice"),
        )];
        let reader = LlmReader::with_config(
            "test".into(),
            "mock".into(),
            format!("http://127.0.0.1:{port}"),
            128,
            PromptStyle::Temporal,
        );
        let answer = reader
            .answer("When did Alice sign the lease?", &hits)
            .unwrap();
        assert_eq!(
            answer, "March 2023",
            "pair extraction then Final extraction"
        );
        assert_eq!(reader.calls_made(), 1, "temporal is single-shot");
        assert_eq!(reader.style_name(), "temporal");
        let body = server.join().unwrap();
        // The prompt must instruct pair extraction and forbid guessing dates.
        assert!(body.contains("(event, date)"), "prompt: {body}");
        assert!(body.contains("never guess a date"), "prompt: {body}");
        assert!(body.contains("Final:"), "prompt: {body}");
    }

    #[test]
    fn prompt_style_parse_roundtrips_and_rejects_orchestration_mode() {
        for name in ["short", "evidence", "steps", "timeline", "temporal"] {
            let style = PromptStyle::parse(name).expect(name);
            assert_eq!(style.as_str(), name);
            assert_eq!(
                PromptStyle::parse(&name.to_ascii_uppercase())
                    .expect("case-insensitive")
                    .as_str(),
                name
            );
        }
        assert!(
            PromptStyle::parse("multi").is_none(),
            "multi is not a prompt style"
        );
        assert!(PromptStyle::parse("nonsense").is_none());
    }

    #[test]
    fn answer_multi_hop_plans_then_answers() {
        // Two-call mock: pass 1 (plan) gets the sub-question context; pass 2
        // (answer) gets the plan note. Verify both prompts and that exactly
        // two LLM calls were made.
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let mut bodies = Vec::new();
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = Vec::new();
                let mut buf = [0u8; 8192];
                loop {
                    let n = stream.read(&mut buf).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    request.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&request);
                    if let Some(header_end) = text.find("\r\n\r\n") {
                        let length = text
                            .lines()
                            .find(|l| l.to_ascii_lowercase().starts_with("content-length:"))
                            .and_then(|l| l.split(':').nth(1))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if request.len() >= header_end + 4 + length {
                            break;
                        }
                    }
                }
                let text = String::from_utf8_lossy(&request).to_string();
                let body_start = text.find("\r\n\r\n").map(|i| i + 4).unwrap_or(0);
                bodies.push(text[body_start..].to_string());
                let response = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\r\n{\"choices\":[{\"message\":{\"content\":\"Berlin\"}}]}";
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
            bodies
        });
        std::thread::sleep(std::time::Duration::from_millis(100));

        let reader = LlmReader::with_config(
            "test".into(),
            "mock".into(),
            format!("http://127.0.0.1:{port}"),
            64,
            PromptStyle::Short,
        );
        let hops = vec![
            (
                "where did alice move".to_string(),
                vec![scored("Alice moved to Berlin", None, Some("Alice"))],
            ),
            (
                "who helped her".to_string(),
                vec![scored("Bob helped Alice pack", None, Some("Bob"))],
            ),
        ];
        let answer = reader
            .answer_multi_hop("where does alice live and who helped", &hops)
            .unwrap();
        let bodies = server.join().unwrap();
        assert_eq!(bodies.len(), 2, "two LLM calls");
        assert_eq!(answer, "Berlin", "second call's content is the answer");
        assert_eq!(reader.calls_made(), 2, "two-pass = two calls");
        // Pass 1 must carry the sub-questions and the plan instruction.
        assert!(bodies[0].contains("where did alice move"));
        assert!(
            bodies[0].contains("missing link"),
            "plan prompt: {}",
            bodies[0]
        );
        // Pass 2 must embed the plan note (the mock answers "Berlin" as the
        // plan line, which is then echoed into the answer prompt).
        assert!(
            bodies[1].contains("Retrieved plan note"),
            "answer prompt: {}",
            bodies[1]
        );
        assert!(bodies[1].contains("Final:"), "final marker instruction");
        assert!(
            bodies[1].contains("false premise"),
            "answer prompt must guard against premise-correction: {}",
            bodies[1]
        );
    }

    #[test]
    fn truncated_answer_retries_with_doubled_token_budget() {
        // First response hits the token cap mid-reasoning (finish_reason
        // "length"); the reader must ask again with 2x max_tokens and return
        // the second, complete answer instead of the truncated dump.
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let mut bodies = Vec::new();
            let responses = [
                "{\"choices\":[{\"finish_reason\":\"length\",\"message\":{\"content\":\"The question asks about Alice's move. Let me look\"}}]}",
                "{\"choices\":[{\"finish_reason\":\"stop\",\"message\":{\"content\":\"Final: Berlin\"}}]}",
            ];
            for raw in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = Vec::new();
                let mut buf = [0u8; 8192];
                loop {
                    let n = stream.read(&mut buf).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    request.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&request);
                    if let Some(header_end) = text.find("\r\n\r\n") {
                        let length = text
                            .lines()
                            .find(|l| l.to_ascii_lowercase().starts_with("content-length:"))
                            .and_then(|l| l.split(':').nth(1))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if request.len() >= header_end + 4 + length {
                            break;
                        }
                    }
                }
                let text = String::from_utf8_lossy(&request).to_string();
                let body_start = text.find("\r\n\r\n").map(|i| i + 4).unwrap_or(0);
                bodies.push(text[body_start..].to_string());
                let response =
                    format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\r\n{raw}");
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
            bodies
        });
        std::thread::sleep(std::time::Duration::from_millis(100));

        let reader = LlmReader::with_config(
            "test".into(),
            "mock".into(),
            format!("http://127.0.0.1:{port}"),
            64,
            PromptStyle::Short,
        );
        let hits = vec![scored("Alice moved to Berlin", None, Some("Alice"))];
        let answer = reader.answer("Where does Alice live?", &hits).unwrap();
        let bodies = server.join().unwrap();
        assert_eq!(answer, "Berlin", "complete retry answer, not the dump");
        assert_eq!(reader.calls_made(), 2, "one truncated + one complete call");
        assert_eq!(bodies.len(), 2);
        assert!(
            bodies[0].contains("\"max_tokens\": 64"),
            "first call uses configured budget: {}",
            bodies[0]
        );
        assert!(
            bodies[1].contains("\"max_tokens\": 128"),
            "retry doubles the budget: {}",
            bodies[1]
        );
    }
}
