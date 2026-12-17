//! Memory consolidation: cluster related episodic/working entries, distill
//! each cluster into one semantic fact (via LLM when available, extractive
//! otherwise), store the fact, and supersede the originals — bi-temporally,
//! nothing deleted.
//!
//! Mirrors memory-consolidation in systems neuroscience: episodic traces are
//! replayed and re-encoded into semantic knowledge; the episodes remain in
//! the store (valid_until bounded) so point-in-time recall still works.

use crate::memory::{MemoryKind, MemoryStore};
use std::collections::HashSet;

pub type Result<T> = crate::memory::Result<T>;

/// Unix-seconds now, independent of the private helper in `memory`.
fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// One distilled fact and the entries it absorbed.
#[derive(Debug, Clone)]
pub struct Consolidation {
    pub fact: String,
    pub source_ids: Vec<String>,
    pub new_entry_id: Option<String>,
}

/// Pairwise cosine clustering over stored entry vectors (hashing fallback),
/// single-link chaining: A~B and B~C ⇒ {A,B,C}. Only non-superseded entries
/// of the given kinds participate; a session-scoped mode restricts clusters
/// to entries sharing a `session:` tag.
fn cluster_entries(
    store: &MemoryStore,
    kinds: &[MemoryKind],
    threshold: f32,
    session_scoped: bool,
) -> Vec<Vec<crate::memory::MemoryEntry>> {
    let now = now_unix();
    let pool: Vec<_> = store
        .list(None, usize::MAX)
        .into_iter()
        .filter(|e| kinds.contains(&e.kind) && !e.expired(now) && e.superseded_by.is_none())
        .filter_map(|entry| {
            let session = if session_scoped {
                let mut sessions = entry.tags.iter().filter(|tag| tag.starts_with("session:"));
                let first = sessions.next()?;
                if sessions.any(|other| other != first) {
                    return None;
                }
                Some(first.clone())
            } else {
                None
            };
            Some((entry, session))
        })
        .collect();
    if pool.is_empty() {
        return Vec::new();
    }

    // Vector per entry: stored vector when fresh, else hashing vector.
    let vectors: Vec<Vec<f32>> = pool
        .iter()
        .map(
            |(e, _)| match (&e.embedding, e.embedding_model.as_deref()) {
                (Some(v), Some(model)) if model == store.embedder_name() => v.clone(),
                _ => crate::memory::embed_text(&e.content),
            },
        )
        .collect();

    let n = pool.len();
    let mut parent: Vec<usize> = (0..n).collect();
    fn find(parent: &mut [usize], mut x: usize) -> usize {
        while parent[x] != x {
            parent[x] = parent[parent[x]];
            x = parent[x];
        }
        x
    }
    for i in 0..n {
        for j in (i + 1)..n {
            if pool[i].1 != pool[j].1 {
                continue;
            }
            let similarity = cosine(&vectors[i], &vectors[j]);
            if similarity >= threshold as f64 {
                let (a, b) = (find(&mut parent, i), find(&mut parent, j));
                if a != b {
                    parent[a] = b;
                }
            }
        }
    }
    let mut clusters: std::collections::HashMap<usize, Vec<usize>> =
        std::collections::HashMap::new();
    for idx in 0..n {
        clusters
            .entry(find(&mut parent, idx))
            .or_default()
            .push(idx);
    }
    let mut out: Vec<Vec<crate::memory::MemoryEntry>> = clusters
        .into_values()
        .filter(|members| members.len() >= 2)
        .map(|members| members.iter().map(|&i| pool[i].0.clone()).collect())
        .collect();
    out.sort_by_key(|members| std::cmp::Reverse(members.len()));
    out
}

fn cosine(a: &[f32], b: &[f32]) -> f64 {
    let dot: f64 = a
        .iter()
        .zip(b.iter())
        .map(|(x, y)| (*x as f64) * (*y as f64))
        .sum();
    let na = (a.iter().map(|x| (*x as f64).powi(2)).sum::<f64>()).sqrt();
    let nb = (b.iter().map(|x| (*x as f64).powi(2)).sum::<f64>()).sqrt();
    if na == 0.0 || nb == 0.0 {
        0.0
    } else {
        dot / (na * nb)
    }
}

#[cfg(test)]
#[test]
fn session_scoped_clusters_do_not_join_other_sessions() {
    let mut store = MemoryStore::in_memory("sessions");
    for tag in ["session:first", "session:second"] {
        for content in ["Gardening grows basil", "Gardening grows basil in pots"] {
            store
                .remember_no_dedup(
                    content,
                    MemoryKind::Episodic,
                    vec![tag.into()],
                    0.5,
                    None,
                    None,
                    None,
                )
                .unwrap();
        }
    }
    let clusters = cluster_entries(&store, &[MemoryKind::Episodic], 0.1, true);
    assert_eq!(clusters.len(), 2);
    assert!(clusters
        .iter()
        .all(|group| group.len() == 2 && group[0].tags == group[1].tags));
}

/// Extractive distillation: the longest member turns, compressed by keeping
/// sentences that carry the most distinctive tokens of the cluster. No LLM.
fn extractive_fact(members: &[crate::memory::MemoryEntry]) -> String {
    let mut sentences: Vec<String> = Vec::new();
    for member in members {
        for sentence in crate::memory::split_sentences(&member.content) {
            if !sentences.contains(&sentence) {
                sentences.push(sentence);
            }
        }
    }
    if sentences.len() <= 3 {
        return sentences.join(" ");
    }
    // Greedy MMR-ish selection: keep sentences most similar to the cluster
    // and least redundant with the ones already picked.
    let tokenized: Vec<HashSet<String>> = sentences
        .iter()
        .map(|s| {
            s.to_lowercase()
                .split(|c: char| !c.is_alphanumeric())
                .filter(|t| t.len() > 2)
                .map(str::to_string)
                .collect()
        })
        .collect();
    let mut picked: Vec<usize> = Vec::new();
    let mut covered: HashSet<String> = HashSet::new();
    while picked.len() < 4 && picked.len() < sentences.len() {
        let mut best: Option<(usize, f64)> = None;
        for (idx, tokens) in tokenized.iter().enumerate() {
            if picked.contains(&idx) {
                continue;
            }
            let novelty = tokens.iter().filter(|t| !covered.contains(*t)).count() as f64;
            let length_penalty = (tokens.len() as f64).max(1.0).sqrt();
            let score = novelty / length_penalty;
            if best.is_none_or(|(_, best_score)| score > best_score) {
                best = Some((idx, score));
            }
        }
        let Some((idx, _)) = best else { break };
        covered.extend(tokenized[idx].iter().cloned());
        picked.push(idx);
    }
    picked.sort();
    picked
        .into_iter()
        .map(|i| sentences[i].as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Consolidation options.
pub struct ConsolidateOptions {
    /// Cosine threshold for clustering over the lexical hashing vectors
    /// (0.62 measured: paraphrases of one sentence land ~0.6–0.75, unrelated
    /// sentences ~0.2–0.45). With neural embeddings a higher threshold is
    /// appropriate; tune via CLI flag before changing this default.
    pub threshold: f32,
    /// Restrict clusters to one `session:` tag (safer for conversations).
    pub session_scoped: bool,
    /// Maximum clusters to distill per run.
    pub max_clusters: usize,
    /// Distill with an LLM (`--features llm`); None = extractive.
    pub llm: Option<std::sync::Arc<dyn LlmSummarizer>>,
    /// Preview mode: cluster and distil, report what would happen, but do
    /// not store the fact or supersede the members.
    pub dry_run: bool,
}

/// Abstraction over the optional LLM so the module compiles without the
/// `llm` feature; the real implementation calls an OpenAI-compatible chat
/// endpoint. Tests inject closures.
pub trait LlmSummarizer: Send + Sync {
    fn complete(&self, prompt: &str) -> Result<String>;
}

#[cfg(feature = "llm")]
impl LlmSummarizer for crate::bench::reader::LlmReader {
    fn complete(&self, prompt: &str) -> Result<String> {
        crate::bench::reader::LlmReader::complete(self, prompt)
    }
}

impl Default for ConsolidateOptions {
    fn default() -> Self {
        Self {
            threshold: 0.62,
            session_scoped: false,
            max_clusters: 10,
            llm: None,
            dry_run: false,
        }
    }
}

/// Run one consolidation pass over `store`. Returns what it did.
pub fn consolidate(
    store: &mut MemoryStore,
    options: &ConsolidateOptions,
) -> Result<Vec<Consolidation>> {
    let kinds = [MemoryKind::Episodic, MemoryKind::Working];
    let clusters = cluster_entries(store, &kinds, options.threshold, options.session_scoped);
    let mut results = Vec::new();
    for members in clusters.iter().take(options.max_clusters) {
        let fact = match &options.llm {
            Some(llm) => match llm_fact(llm.as_ref(), members) {
                Ok(fact)
                    if !fact.trim().is_empty() && !fact.trim().eq_ignore_ascii_case("none") =>
                {
                    fact
                }
                Ok(_) => continue,
                Err(e) => {
                    eprintln!("consolidate: llm distillation failed ({e}); using extractive");
                    extractive_fact(members)
                }
            },
            None => extractive_fact(members),
        };
        let fact = fact.trim().to_string();
        if fact.is_empty() {
            continue;
        }
        // Merge member tags (session tags stay so session fusion still works),
        // pick the max importance, and keep the earliest occurred_at.
        let mut tags: Vec<String> = Vec::new();
        let mut importance = 0.0f64;
        let mut occurred_at: Option<i64> = None;
        for member in members {
            for tag in &member.tags {
                if !tags.contains(tag) {
                    tags.push(tag.clone());
                }
            }
            importance = importance.max(member.importance);
            occurred_at = match (occurred_at, member.occurred_at) {
                (None, when) => when,
                (Some(a), Some(b)) => Some(a.min(b)),
                (Some(a), None) => Some(a),
            };
        }
        tags.push("consolidated".to_string());
        if options.dry_run {
            // Preview: report the would-be fact without touching the store.
            results.push(Consolidation {
                fact,
                source_ids: members.iter().map(|m| m.id.clone()).collect(),
                new_entry_id: None,
            });
            continue;
        }
        let source_ids: Vec<_> = members.iter().map(|member| member.id.clone()).collect();
        let entry =
            store.commit_consolidation(&fact, tags, importance, occurred_at, &source_ids)?;
        results.push(Consolidation {
            fact,
            source_ids,
            new_entry_id: Some(entry.id),
        });
    }
    Ok(results)
}

fn llm_fact(llm: &dyn LlmSummarizer, members: &[crate::memory::MemoryEntry]) -> Result<String> {
    let mut context = String::new();
    for member in members {
        context.push_str("- ");
        context.push_str(member.content.trim());
        context.push('\n');
    }
    let prompt = format!(
        "The notes below describe related events or observations. \
         Write ONE short semantic fact (one sentence, general present tense) \
         that captures the durable knowledge in them. Do not list the events; \
         summarise what they establish. If they establish nothing durable, \
         reply exactly: None\n\nNotes:\n{context}\nFact:"
    );
    llm.complete(&prompt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::{MemoryStore, ScoredEntry};

    #[test]
    fn extractive_consolidation_creates_fact_and_supersedes() {
        let mut store = MemoryStore::in_memory("test");
        store
            .remember(
                "Alice moved to Berlin in March",
                MemoryKind::Episodic,
                vec![],
                0.5,
                None,
            )
            .unwrap();
        store
            .remember(
                "Alice relocated to Berlin in March",
                MemoryKind::Episodic,
                vec![],
                0.5,
                None,
            )
            .unwrap();
        // Unrelated entry must stay untouched.
        store
            .remember(
                "Deploy happens on Fridays",
                MemoryKind::Episodic,
                vec![],
                0.5,
                None,
            )
            .unwrap();

        let options = ConsolidateOptions::default();
        let results = consolidate(&mut store, &options).unwrap();
        assert_eq!(results.len(), 1, "one cluster expected");
        assert_eq!(results[0].source_ids.len(), 2);
        let fact_entry = store
            .list(None, usize::MAX)
            .into_iter()
            .find(|e| e.kind == MemoryKind::Semantic)
            .expect("semantic fact stored");
        assert!(fact_entry.tags.contains(&"consolidated".to_string()));

        // Superseded episodes remain in the store with bounded validity.
        for source_id in &results[0].source_ids {
            let entry = store
                .list(None, usize::MAX)
                .into_iter()
                .find(|e| &e.id == source_id)
                .expect("source entry kept");
            assert_eq!(entry.superseded_by.as_deref(), Some(fact_entry.id.as_str()));
            assert!(entry.valid_until.is_some());
        }

        // A second pass has nothing left to do.
        let again = consolidate(&mut store, &options).unwrap();
        assert!(again.is_empty(), "no duplicate consolidation");
    }

    #[test]
    fn score_similarity_in_consolidated_recall() {
        let mut store = MemoryStore::in_memory("test");
        store
            .remember(
                "Alice moved to Berlin in March",
                MemoryKind::Episodic,
                vec![],
                0.5,
                None,
            )
            .unwrap();
        store
            .remember(
                "Alice relocated to Berlin in March",
                MemoryKind::Episodic,
                vec![],
                0.5,
                None,
            )
            .unwrap();
        let options = ConsolidateOptions::default();
        consolidate(&mut store, &options).unwrap();
        let hits: Vec<ScoredEntry> = store.recall("where does alice live", None, 5);
        assert!(
            hits.iter().any(|h| h.entry.kind == MemoryKind::Semantic),
            "consolidated fact should surface in recall"
        );
    }
}
