pub mod dataset;
pub mod reader;

use crate::memory::{
    Embedder, IngestConfig, MemoryStore, Result, RetrievalConfig, ScoredEntry, Turn,
};
use dataset::{BenchItem, BenchQuestion, DatasetFormat};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::io::Write;
use std::sync::Arc;
use std::time::Instant;

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct CategoryStats {
    pub questions: usize,
    pub retrieval_scored: usize,
    pub retrieval_hits: usize,
    /// Questions where every gold evidence item was retrieved.
    pub strict_hits: usize,
    /// Sum of the per-question fraction of gold evidence retrieved.
    pub evidence_coverage_sum: f64,
    pub f1_sum: f64,
    pub containment_sum: f64,
    /// Session-level metrics (LongMemEval): retrieved entries are collapsed
    /// to their first-appearance session ranking, then scored at 5/10
    /// sessions — the same protocol Uteke/MemPalace report.
    pub sess_scored: usize,
    pub sess_any5_hits: usize,
    pub sess_any10_hits: usize,
    pub sess_strict5_hits: usize,
    pub sess_strict10_hits: usize,
    pub sess_cov5_sum: f64,
    pub sess_cov10_sum: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchReport {
    pub format: String,
    pub reader: String,
    pub embedding: String,
    pub config: String,
    pub items: usize,
    pub questions: usize,
    pub topk: usize,
    /// Fraction of questions whose gold evidence was retrieved (Recall@k).
    pub retrieval_recall_at_k: Option<f64>,
    /// Stricter: fraction of questions where *all* gold evidence was
    /// retrieved. Robust to overlapping windows bundling several dia_ids.
    pub retrieval_strict_recall_at_k: Option<f64>,
    /// Mean fraction of per-question gold evidence recovered in top-k.
    pub evidence_coverage_at_k: Option<f64>,
    /// Session-level recall (LongMemEval-S protocol): entries collapsed to
    /// a session ranking, then any/strict/coverage at 5 and 10 sessions.
    pub session_any_at_5: Option<f64>,
    pub session_any_at_10: Option<f64>,
    pub session_strict_at_5: Option<f64>,
    pub session_strict_at_10: Option<f64>,
    pub session_coverage_at_5: Option<f64>,
    pub session_coverage_at_10: Option<f64>,
    /// Mean token F1 between predicted and gold answer.
    pub qa_f1: f64,
    /// Fraction where every gold-answer token appears in the prediction.
    pub qa_containment: f64,
    pub avg_latency_ms: f64,
    pub per_category: BTreeMap<String, CategoryStats>,
}

fn answer_tokens(text: &str) -> HashSet<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect()
}

fn token_f1(prediction: &str, gold: &str) -> f64 {
    let p = answer_tokens(prediction);
    let g = answer_tokens(gold);
    if p.is_empty() || g.is_empty() {
        return 0.0;
    }
    let overlap = p.intersection(&g).count() as f64;
    if overlap == 0.0 {
        return 0.0;
    }
    let precision = overlap / p.len() as f64;
    let recall = overlap / g.len() as f64;
    2.0 * precision * recall / (precision + recall)
}

fn containment(prediction: &str, gold: &str) -> f64 {
    let p = answer_tokens(prediction);
    let g = answer_tokens(gold);
    if g.is_empty() {
        return 0.0;
    }
    if g.iter().all(|t| p.contains(t)) {
        1.0
    } else {
        0.0
    }
}

/// Does this prediction abstain (say the answer is not in memory)? Used for
/// LoCoMo adversarial questions, whose gold answer is the empty string:
/// the correct behaviour is to refuse, so token overlap against "" is
/// meaningless and would score a correct refusal the same as a hallucination.
fn is_abstention(prediction: &str) -> bool {
    let t = prediction.to_lowercase();
    [
        "don't know",
        "do not know",
        "not mentioned",
        "no information",
        "no mention",
        "not specified",
        "not provided",
        "cannot determine",
        "can't determine",
        "unknown",
    ]
    .iter()
    .any(|phrase| t.contains(phrase))
}

#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct PredictionRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question_id: Option<String>,
    pub category: String,
    pub question: String,
    pub gold: String,
    pub predicted: String,
}

pub struct BenchOptions {
    pub topk: usize,
    pub limit_items: Option<usize>,
    pub limit_questions: Option<usize>,
    pub embedder: Option<Arc<dyn Embedder>>,
    pub ingest: IngestConfig,
    pub retrieval: RetrievalConfig,
    /// Concurrent LLM requests when answering an item's questions.
    pub parallel: usize,
    /// Write per-question predictions as JSONL here (enables offline
    /// LLM-judge scoring without re-running retrieval+reader).
    pub predictions_out: Option<std::path::PathBuf>,
    /// Skip the first N items (held-out conversation splits: tune on the
    /// head of the dataset, report on the untouched tail).
    pub skip_items: usize,
    /// Write an intermediate report here every 50 questions, so a failed
    /// or interrupted long run still leaves usable numbers behind.
    pub checkpoint: Option<std::path::PathBuf>,
    /// Use multi-hop decomposition for every question instead of the plain
    /// fused recall. Measured on LoCoMo multi-hop (the category that
    /// stagnates at 0.635 while its evidence is retrievable) — the ablation
    /// flag behind `--multi-hop`.
    pub multi_hop: bool,
    /// Reader mode for the LLM reader (`--features llm`): short (1-call),
    /// timeline (1-call chronological), or multi (two-pass plan-then-answer
    /// over the multi-hop recall groups). Extractive reader ignores it.
    pub reader_mode: String,
}

impl Default for BenchOptions {
    fn default() -> Self {
        Self {
            topk: 5,
            limit_items: None,
            limit_questions: None,
            embedder: None,
            ingest: IngestConfig::default(),
            retrieval: RetrievalConfig::default(),
            parallel: 1,
            skip_items: 0,
            checkpoint: None,
            predictions_out: None,
            multi_hop: false,
            reader_mode: "short".to_string(),
        }
    }
}

/// One-line description of the retrieval setup, stored in the report so
/// numbers are always attributable to an exact configuration.
pub fn describe(options: &BenchOptions) -> String {
    format!(
        "fusion={:?} cos={} tag={} k1={} b={} rerank={} qstop={} sessdiv={} sessmeanlist={} sessmeanw={} sessbm25={} sesstopk={} sessboost={} window={} dates={} sentences={} extract={} parallel={} tbias={} multihop={} reader={}",
        options.retrieval.fusion,
        options.retrieval.cos_weight,
        options.retrieval.tag_weight,
        options.retrieval.k1,
        options.retrieval.b,
        options.retrieval.rerank_depth,
        options.retrieval.drop_question_words,
        options.retrieval.session_diverse,
        options.retrieval.session_mean_list,
        options.retrieval.session_mean_weight,
        options.retrieval.session_bm25_text,
        options.retrieval.session_topk_agg,
        options.retrieval.session_boost,
        options.ingest.window,
        options.ingest.with_dates,
        options.ingest.split_sentences,
        options.ingest.extract_facts,
        options.parallel,
        options.retrieval.temporal_bias,
        options.multi_hop,
        options.reader_mode,
    )
}

/// Fill in the derived metrics on a cloned report from raw counters.
/// Used for both checkpoints and the final report, so partial numbers
/// are computed exactly the way final numbers are.
#[allow(clippy::too_many_arguments)]
fn snapshot(
    report: &BenchReport,
    retrieval_hits: usize,
    retrieval_strict: usize,
    retrieval_scored: usize,
    evidence_coverage_sum: f64,
    f1_sum: f64,
    containment_sum: f64,
    latency_sum: f64,
) -> BenchReport {
    let mut out = report.clone();
    if out.questions > 0 {
        out.qa_f1 = f1_sum / out.questions as f64;
        out.qa_containment = containment_sum / out.questions as f64;
        out.avg_latency_ms = latency_sum / out.questions as f64;
    }
    if retrieval_scored > 0 {
        out.retrieval_recall_at_k = Some(retrieval_hits as f64 / retrieval_scored as f64);
        out.retrieval_strict_recall_at_k = Some(retrieval_strict as f64 / retrieval_scored as f64);
        out.evidence_coverage_at_k = Some(evidence_coverage_sum / retrieval_scored as f64);
    }
    // Session-level aggregates from the per-category counters.
    let (mut s_scored, mut s_any5, mut s_any10, mut s_strict5, mut s_strict10) =
        (0usize, 0usize, 0usize, 0usize, 0usize);
    let (mut s_cov5, mut s_cov10) = (0.0f64, 0.0f64);
    for stats in out.per_category.values() {
        s_scored += stats.sess_scored;
        s_any5 += stats.sess_any5_hits;
        s_any10 += stats.sess_any10_hits;
        s_strict5 += stats.sess_strict5_hits;
        s_strict10 += stats.sess_strict10_hits;
        s_cov5 += stats.sess_cov5_sum;
        s_cov10 += stats.sess_cov10_sum;
    }
    if s_scored > 0 {
        let n = s_scored as f64;
        out.session_any_at_5 = Some(s_any5 as f64 / n);
        out.session_any_at_10 = Some(s_any10 as f64 / n);
        out.session_strict_at_5 = Some(s_strict5 as f64 / n);
        out.session_strict_at_10 = Some(s_strict10 as f64 / n);
        out.session_coverage_at_5 = Some(s_cov5 / n);
        out.session_coverage_at_10 = Some(s_cov10 / n);
    }
    out
}

/// Answer all questions for one item. Recall already happened sequentially
/// (it mutates store state); the expensive reader calls run in parallel
/// chunks when `parallel > 1`. Results are returned in question order.
fn fetch_answers(
    reader: &dyn reader::Reader,
    questions: &[&BenchQuestion],
    all_hits: &[Vec<ScoredEntry>],
    parallel: usize,
    latency_sum: &mut f64,
) -> Result<Vec<String>> {
    if parallel <= 1 {
        let mut out = Vec::with_capacity(questions.len());
        for (question, hits) in questions.iter().zip(all_hits.iter()) {
            let started = Instant::now();
            out.push(reader.answer(&question.question, hits)?);
            *latency_sum += started.elapsed().as_secs_f64() * 1000.0;
        }
        return Ok(out);
    }

    let started = Instant::now();
    let (tx, rx) = std::sync::mpsc::channel::<(usize, std::result::Result<String, String>)>();
    let chunk_size = (questions.len() + parallel - 1) / parallel.max(1);
    std::thread::scope(|scope| {
        for (chunk_idx, chunk) in questions.chunks(chunk_size.max(1)).enumerate() {
            let tx = tx.clone();
            let hits_slice = &all_hits[chunk_idx * chunk_size..];
            scope.spawn(move || {
                for (offset, (question, hits)) in chunk.iter().zip(hits_slice.iter()).enumerate() {
                    let mapped = reader
                        .answer(&question.question, hits)
                        .map_err(|e| e.to_string());
                    let _ = tx.send((chunk_idx * chunk_size + offset, mapped));
                }
            });
        }
        drop(tx);
    });
    let mut out: Vec<Option<String>> = vec![None; questions.len()];
    let mut first_err: Option<String> = None;
    for (idx, result) in rx {
        match result {
            Ok(text) => out[idx] = Some(text),
            Err(e) => {
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
        }
    }
    // Report latency as effective ms per question (batch wall / count),
    // accumulated once here: latency_sum / questions gives the same mean.
    *latency_sum += started.elapsed().as_secs_f64() * 1000.0;
    if let Some(e) = first_err {
        return Err(e.into());
    }
    Ok(out.into_iter().map(|o| o.unwrap_or_default()).collect())
}

/// `--reader-mode multi` path: drive the two-pass plan-then-answer reader
/// over the per-question hop groups. Requires an `LlmReader` underneath;
/// other readers fall back to the single-shot surface (and the bench
/// reports the mismatch via its config line).
#[cfg(feature = "llm")]
fn fetch_multi_hop_answers(
    reader: &dyn reader::Reader,
    questions: &[&BenchQuestion],
    all_hop_groups: &[Vec<(String, Vec<ScoredEntry>)>],
    parallel: usize,
    latency_sum: &mut f64,
) -> Result<Vec<String>> {
    let llm = reader
        .as_any()
        .downcast_ref::<reader::LlmReader>()
        .ok_or("reader-mode multi needs --reader llm (an LlmReader)")?;
    if parallel <= 1 {
        let mut out = Vec::with_capacity(questions.len());
        for (question, hops) in questions.iter().zip(all_hop_groups.iter()) {
            let started = Instant::now();
            out.push(llm.answer_multi_hop(&question.question, hops)?);
            *latency_sum += started.elapsed().as_secs_f64() * 1000.0;
        }
        return Ok(out);
    }
    let started = Instant::now();
    let (tx, rx) = std::sync::mpsc::channel::<(usize, std::result::Result<String, String>)>();
    let chunk_size = (questions.len() + parallel - 1) / parallel.max(1);
    std::thread::scope(|scope| {
        for (chunk_idx, chunk) in questions.chunks(chunk_size.max(1)).enumerate() {
            let tx = tx.clone();
            let groups_slice = &all_hop_groups[chunk_idx * chunk_size..];
            scope.spawn(move || {
                for (offset, (question, hops)) in chunk.iter().zip(groups_slice.iter()).enumerate()
                {
                    let mapped = llm
                        .answer_multi_hop(&question.question, hops)
                        .map_err(|e| e.to_string());
                    let _ = tx.send((chunk_idx * chunk_size + offset, mapped));
                }
            });
        }
        drop(tx);
    });
    let mut out: Vec<Option<String>> = vec![None; questions.len()];
    let mut first_err: Option<String> = None;
    for (idx, result) in rx {
        match result {
            Ok(text) => out[idx] = Some(text),
            Err(e) => {
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
        }
    }
    *latency_sum += started.elapsed().as_secs_f64() * 1000.0;
    if let Some(e) = first_err {
        return Err(e.into());
    }
    Ok(out.into_iter().map(|o| o.unwrap_or_default()).collect())
}

/// Parse one-fact-per-line extractor output into turns inheriting the
/// source turn's speaker, time and tags (plus a `fact` marker).
fn parse_facts(text: &str, source: &Turn) -> Vec<Turn> {
    let mut tags = source.tags.clone();
    if !tags.iter().any(|t| t == "fact") {
        tags.push("fact".to_string());
    }
    text.lines()
        .map(|line| {
            let mut line = line.trim().to_string();
            for prefix in ["- ", "• ", "* "] {
                if let Some(rest) = line.strip_prefix(prefix) {
                    line = rest.trim().to_string();
                }
            }
            // "1. ..." / "2) ..." enumeration
            let mut digits = 0;
            for ch in line.chars() {
                if ch.is_ascii_digit() {
                    digits += 1;
                } else {
                    break;
                }
            }
            if digits > 0 && digits < line.len() {
                let rest = &line[digits..];
                if let Some(after) = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")) {
                    line = after.trim().to_string();
                }
            }
            line
        })
        .filter(|line| !line.is_empty())
        .map(|content| Turn {
            speaker: source.speaker.clone(),
            content,
            occurred_at: source.occurred_at,
            tags: tags.clone(),
        })
        .collect()
}

/// Replace each turn with LLM-extracted atomic facts, in parallel chunks.
/// Any turn whose extraction fails or comes back empty is kept verbatim,
/// so bench never loses evidence to extractor errors.
fn extract_turn_facts(reader: &dyn reader::Reader, turns: &[Turn], parallel: usize) -> Vec<Turn> {
    let header = "Extract atomic facts from this conversation turn. \
                  One fact per line, each line exactly the fact, self-contained \
                  (include who it is about and any dates or numbers). \
                  If there is no factual content, output nothing.";
    let extract_one = |turn: &Turn| -> Vec<Turn> {
        let prompt = format!("{header}\nTurn by {}: {}", turn.speaker, turn.content);
        match reader.answer(&prompt, &[]) {
            Ok(text) => {
                let facts = parse_facts(&text, turn);
                if facts.is_empty() {
                    vec![turn.clone()]
                } else {
                    facts
                }
            }
            Err(e) => {
                eprintln!("fact extraction failed for a turn ({e}); keeping raw turn");
                vec![turn.clone()]
            }
        }
    };

    if parallel <= 1 {
        return turns.iter().flat_map(extract_one).collect();
    }
    let chunk_size = (turns.len() + parallel - 1) / parallel.max(1);
    let (tx, rx) = std::sync::mpsc::channel::<(usize, Vec<Turn>)>();
    std::thread::scope(|scope| {
        for (chunk_idx, chunk) in turns.chunks(chunk_size.max(1)).enumerate() {
            let tx = tx.clone();
            scope.spawn(move || {
                let facts: Vec<Turn> = chunk.iter().flat_map(extract_one).collect();
                let _ = tx.send((chunk_idx, facts));
            });
        }
        drop(tx);
    });
    let mut chunks: Vec<Option<Vec<Turn>>> = vec![None; turns.chunks(chunk_size.max(1)).count()];
    for (idx, facts) in rx {
        if idx < chunks.len() {
            chunks[idx] = Some(facts);
        }
    }
    chunks.into_iter().flatten().flatten().collect()
}

/// Parse a judge reply: the first word decides.
fn parse_judge_answer(text: &str) -> std::result::Result<bool, String> {
    let lowered = text.to_lowercase();
    let first = lowered
        .split(|c: char| !c.is_alphabetic())
        .find(|t| !t.is_empty())
        .unwrap_or("");
    match first {
        "yes" => Ok(true),
        "no" => Ok(false),
        _ => Err("judge did not return YES or NO".into()),
    }
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct CategoryJudge {
    pub n: usize,
    pub correct: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct JudgeReport {
    pub total: usize,
    pub correct: usize,
    pub accuracy: f64,
    pub per_category: BTreeMap<String, CategoryJudge>,
}

/// Score saved predictions with an LLM judge (the protocol published
/// LoCoMo QA numbers use). Empty gold = abstention question: correct iff
/// the prediction abstains.
pub fn judge_predictions(
    reader: &dyn reader::Reader,
    records: &[PredictionRecord],
    parallel: usize,
) -> Result<JudgeReport> {
    if records.is_empty() {
        return Err("no predictions to judge".into());
    }
    let mut ids = HashSet::new();
    let identified = records
        .first()
        .is_some_and(|record| record.question_id.is_some());
    for record in records {
        if record.question_id.is_some() != identified {
            return Err("cannot judge mixed legacy and identified prediction rows".into());
        }
        if let Some(id) = &record.question_id {
            if !ids.insert(id) {
                return Err(format!("duplicate prediction id '{id}'").into());
            }
        }
    }
    let prompts: Vec<String> = records
        .iter()
        .map(|r| {
            let gold = if r.gold.trim().is_empty() {
                "(no answer exists in the conversation)"
            } else {
                r.gold.as_str()
            };
            format!(
                "Question: {}\nGold answer: {}\nPredicted answer: {}\n\
                 Judge whether the predicted answer is correct in meaning; exact wording is not required. \
                 If the gold answer says no answer exists, correct means the prediction abstains \
                 (says the information is not mentioned or unknown). \
                 Reply with exactly YES or NO.",
                r.question, gold, r.predicted
            )
        })
        .collect();

    let mut verdicts: Vec<Option<bool>> = vec![None; records.len()];
    let judge_one = |idx: usize, prompt: &str| -> (usize, std::result::Result<bool, String>) {
        match reader.answer(prompt, &[]) {
            Ok(text) => (idx, parse_judge_answer(&text)),
            Err(e) => (idx, Err(e.to_string())),
        }
    };
    if parallel <= 1 {
        for (idx, prompt) in prompts.iter().enumerate() {
            let (_, result) = judge_one(idx, prompt);
            verdicts[idx] = Some(result?);
        }
    } else {
        let (tx, rx) = std::sync::mpsc::channel();
        let chunk_size = (prompts.len() + parallel - 1) / parallel.max(1);
        std::thread::scope(|scope| {
            for (chunk_idx, chunk) in prompts.chunks(chunk_size.max(1)).enumerate() {
                let tx = tx.clone();
                scope.spawn(move || {
                    for (offset, prompt) in chunk.iter().enumerate() {
                        let _ = tx.send(judge_one(chunk_idx * chunk_size + offset, prompt));
                    }
                });
            }
            drop(tx);
        });
        let mut first_err: Option<String> = None;
        for (idx, result) in rx {
            match result {
                Ok(verdict) => verdicts[idx] = Some(verdict),
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
        if let Some(e) = first_err {
            return Err(e.into());
        }
    }

    let mut report = JudgeReport {
        total: records.len(),
        correct: 0,
        accuracy: 0.0,
        per_category: BTreeMap::new(),
    };
    for (record, verdict) in records.iter().zip(verdicts.iter()) {
        let ok = verdict.unwrap_or(false);
        if ok {
            report.correct += 1;
        }
        let cat = report
            .per_category
            .entry(record.category.clone())
            .or_default();
        cat.n += 1;
        if ok {
            cat.correct += 1;
        }
    }
    if report.total > 0 {
        report.accuracy = report.correct as f64 / report.total as f64;
    }
    Ok(report)
}

impl JudgeReport {
    pub fn print_summary(&self) {
        println!(
            "judged: {}/{} correct = {:.3}",
            self.correct, self.total, self.accuracy
        );
        for (category, s) in &self.per_category {
            let acc = if s.n > 0 {
                s.correct as f64 / s.n as f64
            } else {
                0.0
            };
            println!(
                "  {category}: n={}, correct={}, accuracy={acc:.3}",
                s.n, s.correct
            );
        }
    }
}

pub fn run_bench(
    items: &[BenchItem],
    reader: &dyn reader::Reader,
    options: &BenchOptions,
    format: &DatasetFormat,
) -> Result<BenchReport> {
    let mut report = BenchReport {
        format: format.as_str().to_string(),
        reader: reader.name().to_string(),
        embedding: options
            .embedder
            .as_ref()
            .map(|e| e.name().to_string())
            .unwrap_or_else(|| "hash".to_string()),
        config: describe(options),
        items: 0,
        questions: 0,
        topk: options.topk,
        retrieval_recall_at_k: None,
        retrieval_strict_recall_at_k: None,
        evidence_coverage_at_k: None,
        session_any_at_5: None,
        session_any_at_10: None,
        session_strict_at_5: None,
        session_strict_at_10: None,
        session_coverage_at_5: None,
        session_coverage_at_10: None,
        qa_f1: 0.0,
        qa_containment: 0.0,
        avg_latency_ms: 0.0,
        per_category: BTreeMap::new(),
    };
    let mut retrieval_hits = 0usize;
    let mut retrieval_strict = 0usize;
    let mut evidence_coverage_sum = 0.0;
    let mut retrieval_scored = 0usize;
    let mut f1_sum = 0.0;
    let mut containment_sum = 0.0;
    let mut latency_sum = 0.0;
    let mut predictions = options
        .predictions_out
        .as_ref()
        .map(|path| {
            let mut partial = path.as_os_str().to_os_string();
            partial.push(".partial");
            let partial = std::path::PathBuf::from(partial);
            let file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&partial)
                .map_err(|e| {
                    format!(
                        "cannot create fresh predictions at {}: {e}",
                        partial.display()
                    )
                })?;
            Ok::<_, Box<dyn std::error::Error>>((partial, path, file))
        })
        .transpose()?;

    for (item_idx, item) in items
        .iter()
        .enumerate()
        .skip(options.skip_items)
        .take(options.limit_items.unwrap_or(usize::MAX))
    {
        report.items += 1;
        let mut store = MemoryStore::in_memory("bench");
        store.freeze_recall_access();
        if let Some(embedder) = &options.embedder {
            store.set_embedder(embedder.clone());
        }
        let effective_turns = if options.ingest.extract_facts {
            extract_turn_facts(reader, &item.turns, options.parallel.max(1))
        } else {
            item.turns.clone()
        };
        store.ingest_turns_with(&effective_turns, &options.ingest)?;

        let questions: Vec<&BenchQuestion> = item
            .questions
            .iter()
            .take(options.limit_questions.unwrap_or(usize::MAX))
            .collect();

        // Phase 1: recall for every question without changing ranking metadata,
        // keeping per-question hop groups so the two-pass reader can walk
        // them when `--reader-mode multi` is active.
        let mut all_hits: Vec<Vec<ScoredEntry>> = Vec::with_capacity(questions.len());
        let mut all_hop_groups: Vec<Vec<(String, Vec<ScoredEntry>)>> =
            Vec::with_capacity(questions.len());
        for question in &questions {
            let (hits, hops) = if options.multi_hop {
                let hops = crate::memory::decompose_query(&question.question)
                    .into_iter()
                    .map(|sub| {
                        let hits = store.recall_with(
                            &sub,
                            None,
                            (options.topk * 3).max(12),
                            &options.retrieval,
                        );
                        (sub, hits)
                    })
                    .collect::<Vec<_>>();
                // Merge the hop groups into one ranked list, same merge as
                // recall_multi_hop, so the plain path stays comparable.
                let mut merged: std::collections::HashMap<String, (ScoredEntry, usize)> =
                    std::collections::HashMap::new();
                for (_, group) in &hops {
                    for hit in group {
                        merged
                            .entry(hit.entry.id.clone())
                            .and_modify(|(existing, count)| {
                                if hit.score > existing.score {
                                    existing.score = hit.score;
                                }
                                *count += 1;
                            })
                            .or_insert((hit.clone(), 1));
                    }
                }
                let mut ranked: Vec<ScoredEntry> = merged
                    .into_values()
                    .map(|(mut hit, count)| {
                        if count > 1 {
                            hit.score += 1.0 * (count - 1) as f64;
                        }
                        hit
                    })
                    .collect();
                ranked.sort_by(|a, b| {
                    b.score
                        .partial_cmp(&a.score)
                        .unwrap_or(std::cmp::Ordering::Equal)
                        .then(b.entry.updated_at.cmp(&a.entry.updated_at))
                });
                ranked.truncate(options.topk.max(1));
                (ranked, hops)
            } else {
                let hits =
                    store.recall_with(&question.question, None, options.topk, &options.retrieval);
                // Single group: the whole question against its hits.
                (hits.clone(), vec![(question.question.clone(), hits)])
            };
            all_hits.push(hits);
            all_hop_groups.push(hops);
        }
        if store.used_hashing_fallback() {
            return Err(format!(
                "embedding fallback on benchmark item '{}'; run stopped before scoring",
                item.id
            )
            .into());
        }
        // Phase 2 (optionally parallel): reader answers. `--reader-mode
        // multi` drives the two-pass plan-then-answer reader over the hop
        // groups; every other mode uses the single-shot Reader surface.
        #[cfg(feature = "llm")]
        let multi_hops = &all_hop_groups;
        #[cfg(feature = "llm")]
        let answers = if options.reader_mode == "multi" {
            fetch_multi_hop_answers(
                reader,
                &questions,
                multi_hops,
                options.parallel.max(1),
                &mut latency_sum,
            )?
        } else {
            fetch_answers(
                reader,
                &questions,
                &all_hits,
                options.parallel.max(1),
                &mut latency_sum,
            )?
        };
        #[cfg(not(feature = "llm"))]
        let answers = if options.reader_mode == "multi" {
            eprintln!(
                "reader-mode multi needs --features llm; falling back to single-shot answers"
            );
            fetch_answers(
                reader,
                &questions,
                &all_hits,
                options.parallel.max(1),
                &mut latency_sum,
            )?
        } else {
            fetch_answers(
                reader,
                &questions,
                &all_hits,
                options.parallel.max(1),
                &mut latency_sum,
            )?
        };

        // Phase 3: scoring, in original question order.
        for (idx, question) in questions.iter().enumerate() {
            let hits = &all_hits[idx];
            let predicted = &answers[idx];
            if let Some((_, _, file)) = predictions.as_mut() {
                serde_json::to_writer(
                    &mut *file,
                    &PredictionRecord {
                        question_id: Some(format!(
                            "{}:{item_idx}:{}:{idx}",
                            format.as_str(),
                            item.id
                        )),
                        category: question.category.clone(),
                        question: question.question.clone(),
                        gold: question.answer.clone(),
                        predicted: predicted.clone(),
                    },
                )?;
                file.write_all(b"\n")?;
            }
            report.questions += 1;

            let (f1, contained) = if question.answer.trim().is_empty() {
                let abstained = is_abstention(predicted);
                (abstained as u8 as f64, abstained as u8 as f64)
            } else {
                (
                    token_f1(predicted, &question.answer),
                    containment(predicted, &question.answer),
                )
            };
            f1_sum += f1;
            containment_sum += contained;

            let mut hit = None;
            let mut covered_fraction = 0.0;
            // Session-level metrics (LongMemEval protocol): collapse the
            // ranked entries to sessions in first-appearance order, then
            // score any/strict/coverage at 5 and 10 sessions.
            let mut sess: Option<(bool, bool, bool, bool, f64, f64)> = None;
            if !question.evidence_tags.is_empty()
                && question
                    .evidence_tags
                    .iter()
                    .all(|t| t.starts_with("session:"))
            {
                let gold: HashSet<&str> =
                    question.evidence_tags.iter().map(String::as_str).collect();
                let mut ranking: Vec<&str> = Vec::new();
                for entry_hit in hits.iter() {
                    for tag in &entry_hit.entry.tags {
                        if tag.starts_with("session:") && !ranking.contains(&tag.as_str()) {
                            ranking.push(tag.as_str());
                        }
                    }
                }
                let frac = |k: usize| {
                    let found = ranking[..k.min(ranking.len())]
                        .iter()
                        .filter(|s| gold.contains(**s))
                        .count();
                    (
                        found > 0,
                        found == gold.len(),
                        found as f64 / gold.len() as f64,
                    )
                };
                let (any5, strict5, cov5) = frac(5);
                let (any10, strict10, cov10) = frac(10);
                sess = Some((any5, any10, strict5, strict10, cov5, cov10));
            }
            if !question.evidence_tags.is_empty() {
                let gold: HashSet<String> = question.evidence_tags.iter().cloned().collect();
                let retrieved_tags: HashSet<String> = hits
                    .iter()
                    .flat_map(|h| h.entry.tags.iter().map(|t| t.to_lowercase()))
                    .collect();
                let found_count = gold
                    .iter()
                    .filter(|tag| retrieved_tags.contains(*tag))
                    .count();
                covered_fraction = found_count as f64 / gold.len() as f64;
                let found = found_count > 0;
                hit = Some(found);
                retrieval_scored += 1;
                evidence_coverage_sum += covered_fraction;
                if found {
                    retrieval_hits += 1;
                }
                if found_count == gold.len() {
                    retrieval_strict += 1;
                }
            }

            let stats = report
                .per_category
                .entry(question.category.clone())
                .or_default();
            stats.questions += 1;
            stats.f1_sum += f1;
            stats.containment_sum += contained;
            if let Some(found) = hit {
                stats.retrieval_scored += 1;
                stats.evidence_coverage_sum += covered_fraction;
                if found {
                    stats.retrieval_hits += 1;
                }
                if covered_fraction >= 1.0 {
                    stats.strict_hits += 1;
                }
            }
            if let Some((any5, any10, strict5, strict10, cov5, cov10)) = sess {
                stats.sess_scored += 1;
                if any5 {
                    stats.sess_any5_hits += 1;
                }
                if any10 {
                    stats.sess_any10_hits += 1;
                }
                if strict5 {
                    stats.sess_strict5_hits += 1;
                }
                if strict10 {
                    stats.sess_strict10_hits += 1;
                }
                stats.sess_cov5_sum += cov5;
                stats.sess_cov10_sum += cov10;
            }

            // Progress + checkpoint on stderr, so long LLM-reader runs are
            // observable and a failed run still leaves usable numbers.
            if report.questions.is_multiple_of(50) {
                eprintln!(
                    "progress: item={}/{}, questions={}, running F1={:.3}, containment={:.3}, {:.0} ms/q",
                    report.items,
                    items.len(),
                    report.questions,
                    f1_sum / report.questions as f64,
                    containment_sum / report.questions as f64,
                    latency_sum / report.questions as f64,
                );
                if let Some(path) = &options.checkpoint {
                    let snap = snapshot(
                        &report,
                        retrieval_hits,
                        retrieval_strict,
                        retrieval_scored,
                        evidence_coverage_sum,
                        f1_sum,
                        containment_sum,
                        latency_sum,
                    );
                    crate::memory::atomic_write(path, snap.to_json()?.as_bytes())?;
                }
            }
        }
    }

    if let Some((partial, path, file)) = predictions {
        file.sync_all()?;
        drop(file);
        std::fs::rename(partial, path)?;
    }

    Ok(snapshot(
        &report,
        retrieval_hits,
        retrieval_strict,
        retrieval_scored,
        evidence_coverage_sum,
        f1_sum,
        containment_sum,
        latency_sum,
    ))
}

impl BenchReport {
    pub fn print_summary(&self) {
        println!("format: {}", self.format);
        println!("reader: {}", self.reader);
        println!("embedding: {}", self.embedding);
        println!("config: {}", self.config);
        println!("items: {}, questions: {}", self.items, self.questions);
        println!("topk: {}", self.topk);
        match self.retrieval_recall_at_k {
            Some(v) => println!("retrieval Recall@{:.0}: {:.3}", self.topk, v),
            None => println!("retrieval Recall@{:.0}: n/a (no gold evidence)", self.topk),
        }
        if let Some(v) = self.retrieval_strict_recall_at_k {
            println!("retrieval all-gold Recall@{:.0}: {:.3}", self.topk, v);
        }
        if let Some(v) = self.evidence_coverage_at_k {
            println!("evidence coverage@{:.0}: {:.3}", self.topk, v);
        }
        if let Some(any5) = self.session_any_at_5 {
            println!(
                "session-level: any@5={:.3} strict@5={:.3} cov@5={:.3} | any@10={:.3} strict@10={:.3} cov@10={:.3}",
                any5,
                self.session_strict_at_5.unwrap_or(0.0),
                self.session_coverage_at_5.unwrap_or(0.0),
                self.session_any_at_10.unwrap_or(0.0),
                self.session_strict_at_10.unwrap_or(0.0),
                self.session_coverage_at_10.unwrap_or(0.0),
            );
        }
        println!("QA token-F1: {:.3}", self.qa_f1);
        println!("QA containment: {:.3}", self.qa_containment);
        println!("avg latency/question: {:.1} ms", self.avg_latency_ms);
        if !self.per_category.is_empty() {
            println!("\nper category:");
            for (category, s) in &self.per_category {
                let retrieval = if s.retrieval_scored > 0 {
                    format!("{:.3}", s.retrieval_hits as f64 / s.retrieval_scored as f64)
                } else {
                    "n/a".to_string()
                };
                let f1 = if s.questions > 0 {
                    s.f1_sum / s.questions as f64
                } else {
                    0.0
                };
                let contained = if s.questions > 0 {
                    s.containment_sum / s.questions as f64
                } else {
                    0.0
                };
                println!(
                    "  {category}: n={}, Recall@{}={}, F1={f1:.3}, containment={contained:.3}",
                    s.questions, self.topk, retrieval
                );
            }
        }
    }

    pub fn to_json(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(self)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_facts_strips_enumeration_and_bullets() {
        let source = Turn {
            speaker: "Alice".into(),
            content: "raw".into(),
            occurred_at: Some(1_700_000_000),
            tags: vec!["d1:1".into()],
        };
        let facts = parse_facts(
            "- Alice moved to Berlin\n2. Alice started her job on May 1st\n\n• Alice joined a running club",
            &source,
        );
        assert_eq!(facts.len(), 3);
        assert!(facts[0].content.contains("Berlin"));
        assert!(facts[1].content.starts_with("Alice started"));
        assert_eq!(facts[2].speaker, "Alice");
        assert_eq!(facts[2].occurred_at, Some(1_700_000_000));
        assert!(facts[0].tags.contains(&"fact".to_string()));
        assert!(facts[0].tags.contains(&"d1:1".to_string()));
        assert!(parse_facts("  \n ", &source).is_empty());
    }

    #[test]
    fn judge_answer_parsing() {
        assert_eq!(parse_judge_answer("YES"), Ok(true));
        assert_eq!(
            parse_judge_answer("Yes, the predicted answer matches."),
            Ok(true)
        );
        assert_eq!(parse_judge_answer("NO"), Ok(false));
        assert_eq!(parse_judge_answer("No, it does not match."), Ok(false));
        assert_eq!(parse_judge_answer("  yes\nCorrect."), Ok(true));
        assert!(parse_judge_answer("").is_err());
        assert!(parse_judge_answer("Unavailable").is_err());
    }

    #[test]
    fn judge_rejects_empty_or_duplicate_predictions() {
        let reader = reader::ExtractiveReader;
        assert!(judge_predictions(&reader, &[], 4).is_err());
        let record = PredictionRecord {
            question_id: Some("locomo:0:fixture:0".into()),
            category: "single-hop".into(),
            question: "Who grows basil?".into(),
            gold: "Alice".into(),
            predicted: "Alice".into(),
        };
        let result = judge_predictions(&reader, &[record.clone(), record], 4);
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("duplicate prediction"));
    }

    #[test]
    fn abstention_detection() {
        assert!(is_abstention("I don't know"));
        assert!(is_abstention("That was not mentioned in the conversation."));
        assert!(is_abstention("No information is available about that."));
        assert!(!is_abstention("Caroline researched adoption agencies."));
        assert!(!is_abstention(""));
    }

    #[test]
    fn empty_gold_is_scored_by_abstention_not_overlap() {
        // The exact branch run_bench uses for adversarial questions.
        let refused = if "".trim().is_empty() {
            is_abstention("I don't know based on the memories given.")
        } else {
            false
        };
        assert!(refused);
        assert_eq!(containment("anything", ""), 0.0);
        assert_eq!(token_f1("anything", ""), 0.0);
    }
}
