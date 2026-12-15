use crate::memory::{Result, ScoredEntry};

/// Reads retrieved memories and produces an answer to a question.
/// `Send + Sync` so a benchmark can warm multiple in-flight requests at once.
pub trait Reader: Send + Sync {
    fn answer(&self, question: &str, hits: &[ScoredEntry]) -> Result<String>;
    fn name(&self) -> &str;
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

impl Reader for ExtractiveReader {
    fn name(&self) -> &str {
        "extractive"
    }

    fn answer(&self, _question: &str, hits: &[ScoredEntry]) -> Result<String> {
        Ok(hits
            .iter()
            .map(|h| h.entry.content.trim())
            .collect::<Vec<_>>()
            .join(" "))
    }
}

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
enum PromptStyle {
    Short,
    Evidence,
    Steps,
}

#[cfg(feature = "llm")]
pub struct LlmReader {
    api_key: String,
    model: String,
    base_url: String,
    max_tokens: u32,
    style: PromptStyle,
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
        Ok(Self {
            api_key,
            model: std::env::var("REMEMBER_LLM_MODEL")
                .unwrap_or_else(|_| "gpt-4o-mini".to_string()),
            base_url,
            max_tokens: std::env::var("REMEMBER_LLM_MAX_TOKENS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(512),
            style: match std::env::var("REMEMBER_READER_PROMPT")
                .unwrap_or_else(|_| "short".to_string())
                .to_ascii_lowercase()
                .as_str()
            {
                "evidence" => PromptStyle::Evidence,
                "steps" => PromptStyle::Steps,
                _ => PromptStyle::Short,
            },
        })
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
    fn request_once(&self, prompt: &str) -> std::result::Result<String, String> {
        let url = format!("{}/chat/completions", self.base_url);
        let mut response = ureq::post(&url)
            .header("Authorization", format!("Bearer {}", self.api_key))
            .send_json(serde_json::json!({
                "model": self.model,
                "temperature": 0,
                // Reasoning models spend tokens before emitting `content`,
                // so this needs headroom; override via REMEMBER_LLM_MAX_TOKENS.
                "max_tokens": self.max_tokens,
                "messages": [{"role": "user", "content": prompt}]
            }))
            .map_err(|e| format!("{e:?}"))?;
        let body: serde_json::Value = response
            .body_mut()
            .read_json()
            .map_err(|e| format!("parse: {e:?}"))?;
        let message = &body["choices"][0]["message"];
        // Prefer `content`; reasoning models may expose the answer in
        // `reasoning_content` when they hit the token cap before answering.
        let raw = message["content"]
            .as_str()
            .filter(|t| !t.trim().is_empty())
            .or_else(|| message["reasoning_content"].as_str())
            .unwrap_or_default();
        Ok(extract_final(&strip_thinking(raw)))
    }
}

#[cfg(feature = "llm")]
impl Reader for LlmReader {
    fn name(&self) -> &str {
        "llm"
    }

    fn answer(&self, question: &str, hits: &[ScoredEntry]) -> Result<String> {
        let context = render_context(hits);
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
        };
        // Free/hosted endpoints occasionally return 500s or drop connections;
        // a benchmark over thousands of questions must not die on one.
        let mut last_error = String::new();
        for attempt in 0..5 {
            match self.request_once(&prompt) {
                Ok(text) => return Ok(text),
                Err(e) => {
                    last_error = e;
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
        Err(format!("LLM request failed after 5 attempts: {last_error}").into())
    }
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
/// some reasoning models leave in the visible text.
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
    trimmed.to_string()
}

#[cfg(all(test, feature = "llm"))]
mod tests {
    use super::*;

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
}
