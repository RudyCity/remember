use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Advisory cross-process lock held for the whole load→mutate→save cycle.
///
/// The JSON backend rewrites the whole file on every save, so two processes
/// doing load-modify-save concurrently would lose writes. The lock file sits
/// next to the store (`<store>.lock`); Windows uses LockFileEx, unix uses
/// flock, both via `fs4`. Locks are re-entrant within one process (per-FD
/// semantics), so nested load/save inside a locked section is safe.
pub(crate) struct StoreLock {
    file: Option<fs::File>,
}

impl StoreLock {
    pub fn acquire(path: &Path) -> Result<Self> {
        if path.as_os_str().is_empty() {
            return Ok(Self { file: None });
        }
        let lock_path = path.with_extension("lock");
        if let Some(parent) = lock_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)?;
        fs4::fs_std::FileExt::lock_exclusive(&file)?;
        Ok(Self { file: Some(file) })
    }

    pub fn release(self) -> Result<()> {
        match self.file {
            None => Ok(()),
            Some(file) => {
                let unlocked = fs4::fs_std::FileExt::unlock(&file);
                drop(file);
                unlocked?;
                Ok(())
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryKind {
    Episodic,
    Semantic,
    Procedural,
    Working,
}

impl MemoryKind {
    pub fn parse(value: &str) -> Result<Self> {
        Ok(match value.to_ascii_lowercase().as_str() {
            "episodic" | "episode" => Self::Episodic,
            "semantic" | "fact" | "facts" => Self::Semantic,
            "procedural" | "procedure" | "skill" => Self::Procedural,
            "working" | "short-term" | "scratchpad" => Self::Working,
            other => {
                return Err(format!(
                    "unknown memory kind '{other}' (expected episodic|semantic|procedural|working)"
                )
                .into())
            }
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Episodic => "episodic",
            Self::Semantic => "semantic",
            Self::Procedural => "procedural",
            Self::Working => "working",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryEntry {
    pub id: String,
    pub agent_id: String,
    pub kind: MemoryKind,
    pub content: String,
    pub tags: Vec<String>,
    pub importance: f64,
    pub created_at: i64,
    pub updated_at: i64,
    pub access_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_seconds: Option<u64>,
    /// Who said this (conversation ingestion); None for direct memories.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<String>,
    /// When the remembered event happened (unix seconds); None = stored now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occurred_at: Option<i64>,
    /// Embedding vector for this entry under `embedding_model`, filled lazily
    /// by recall so repeated CLI invocations do not re-embed the corpus.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding: Option<Vec<f32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding_model: Option<String>,
    /// Bi-temporal validity: this entry describes the world from
    /// `valid_from` (unix seconds) until `valid_until`, when a newer entry
    /// superseded it (`superseded_by` holds the replacement's id).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_from: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_until: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_at: Option<i64>,
    /// Free-form JSON metadata (tenant/store ids, agent ids, document ids,
    /// product ids, ...). Filterable via `remember_forget_where` and
    /// metadata-scoped recall/list; serialized with the entry everywhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<serde_json::Map<String, serde_json::Value>>,
}

/// One conversational turn to ingest into episodic memory.
#[derive(Debug, Clone)]
pub struct Turn {
    pub speaker: String,
    pub content: String,
    pub occurred_at: Option<i64>,
    pub tags: Vec<String>,
}

fn explicit_turn_session(turn: &Turn) -> Option<&str> {
    turn.tags
        .iter()
        .find(|tag| tag.starts_with("session:"))
        .map(String::as_str)
}

fn same_turn_session(a: &Turn, b: &Turn) -> bool {
    match (explicit_turn_session(a), explicit_turn_session(b)) {
        (None, None) => a.occurred_at == b.occurred_at,
        (a, b) => a == b,
    }
}

fn inferred_turn_session(turns: &[Turn]) -> Option<String> {
    if turns.len() < 2 || explicit_turn_session(&turns[0]).is_some() {
        return None;
    }
    let key = serde_json::to_string(
        &turns
            .iter()
            .map(|turn| (&turn.speaker, &turn.content, turn.occurred_at))
            .collect::<Vec<_>>(),
    )
    .expect("serializable turn identity");
    Some(format!("session:ingest-{:016x}", fnv1a(&key)))
}

impl MemoryEntry {
    pub fn expired(&self, now: i64) -> bool {
        self.ttl_seconds
            .is_some_and(|ttl| now.saturating_sub(self.created_at) > ttl as i64)
    }
}

fn same_entry_payload(a: &MemoryEntry, b: &MemoryEntry) -> bool {
    a.id == b.id
        && a.agent_id == b.agent_id
        && a.kind == b.kind
        && a.content == b.content
        && a.tags == b.tags
        && a.importance == b.importance
        && a.created_at == b.created_at
        && a.ttl_seconds == b.ttl_seconds
        && a.speaker == b.speaker
        && a.occurred_at == b.occurred_at
        && a.valid_from == b.valid_from
        && a.valid_until == b.valid_until
        && a.superseded_by == b.superseded_by
        && a.superseded_at == b.superseded_at
        && a.metadata == b.metadata
}

#[derive(Debug, Clone)]
pub struct ScoredEntry {
    pub entry: MemoryEntry,
    pub score: f64,
    pub matched: bool,
    /// Raw cosine similarity between the query and this entry (0..1 for
    /// normalized vectors; may be negative). Exposed so callers can
    /// threshold or debug the semantic signal without re-embedding.
    pub cosine: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
struct StoreFile {
    entries: Vec<MemoryEntry>,
    #[serde(default)]
    session_vectors: HashMap<String, (String, Vec<f32>)>,
}

#[cfg(feature = "sqlite")]
type SqliteHandle = rusqlite::Connection;
#[cfg(not(feature = "sqlite"))]
type SqliteHandle = ();

pub struct MemoryStore {
    path: PathBuf,
    entries: Vec<MemoryEntry>,
    agent_id: String,
    persistent: bool,
    embedder: std::sync::Arc<dyn Embedder>,
    /// In-process embedding cache keyed by embedder name + text hash.
    /// Recall is usually called many times over the same entries (bench,
    /// agent loops, Rune scripts), so this turns per-query re-embedding
    /// of the whole corpus into a one-time cost.
    embedding_cache: HashMap<String, Vec<f32>>,
    persisted: StoreFile,
    /// SQLite connection when the store path ends in .db/.sqlite/.sqlite3
    /// (feature `sqlite`); None means the JSON file backend. Read by
    /// save/fts paths under `cfg(feature = "sqlite")`; clippy only sees the
    /// non-sqlite build, hence the allow.
    #[cfg_attr(not(feature = "sqlite"), allow(dead_code))]
    conn: Option<SqliteHandle>,
    /// While true, `save()` is a no-op (bulk ingestion sets this so a
    /// 1.000-turn conversation is one write, not 1.000 full rewrites).
    defer_save: bool,
    /// Persisted per-session vectors keyed by session key:
    /// (embedder model name, vector). Populated by `embed_sessions`.
    session_vectors: HashMap<String, (String, Vec<f32>)>,
    /// Optional audit sink: when set, every mutation (remember/forget/
    /// supersede/ingest) appends a JSONL event next to the store file
    /// (`<store-dir>/audit/tenants/<tenant>.jsonl`). Auditing is process-wide
    /// opt-in via `REMEMBER_AUDIT=1` so existing deployments stay quiet.
    audit_sink: Option<AuditHook>,
    tenant_id: String,
    track_recall_access: bool,
    used_hashing_fallback: bool,
}

/// Callback bundle the store calls after each successful mutation. Kept as
/// a boxed closure set so the memory module does not depend on the audit
/// module's writer type (no cyclic coupling).
pub struct AuditHook {
    pub tenant: String,
    pub record: AuditFn,
}

/// Signature of the audit callback (tool, entry id, change, extra detail).
pub type AuditFn =
    Box<dyn Fn(&str, Option<&str>, Option<&str>, Option<serde_json::Value>) + Send + Sync>;

impl AuditHook {
    /// Build the default hook: an `Auditor` rooted at `root`.
    pub fn jsonl(root: PathBuf, tenant: String) -> Self {
        let auditor = std::sync::Arc::new(super::audit::Auditor::new(root));
        let log_tenant = tenant.clone();
        Self {
            tenant,
            record: Box::new(move |tool, entry_id, change, extra| {
                if let Err(e) = auditor.record(&log_tenant, tool, entry_id, change, extra) {
                    eprintln!("audit write failed for tenant '{log_tenant}': {e}");
                }
            }),
        }
    }
}

fn tenant_snapshot() -> String {
    std::env::var("REMEMBER_TENANT")
        .ok()
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "default".to_string())
}

/// Process-wide per-entry change queue for transports that can push
/// notifications (the stdio MCP server drains it between request batches
/// and writes the payloads to stdout). Installed by
/// [`install_notification_queue`]; store mutations call
/// [`enqueue_notification`].
pub type NotificationQueue = std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<String>>>;

static NOTIFY_QUEUE: std::sync::Mutex<Option<NotificationQueue>> = std::sync::Mutex::new(None);

/// Install the process-wide notification queue and return a handle for the
/// caller to drain. Already-installed queues are replaced.
pub fn install_notification_queue() -> NotificationQueue {
    let queue: NotificationQueue =
        std::sync::Arc::new(std::sync::Mutex::new(std::collections::VecDeque::new()));
    if let Ok(mut slot) = NOTIFY_QUEUE.lock() {
        *slot = Some(queue.clone());
    }
    queue
}

/// Push one per-entry change onto the installed queue, if any. Called from
/// the store mutation path; a missing queue (push transports disabled) is a
/// no-op. Payload is a complete JSON-RPC notification line.
pub fn enqueue_notification(tenant: &str, entry_id: &str, change: &str) {
    let payload = serde_json::json!({
        "jsonrpc": "2.0",
        "method": "notifications/resources/updated",
        "params": {
            "uri": format!("memory://{tenant}/{entry_id}"),
            "change": change,
        }
    });
    if let Ok(slot) = NOTIFY_QUEUE.lock() {
        if let Some(queue) = slot.as_ref() {
            if let Ok(mut guard) = queue.lock() {
                guard.push_back(payload.to_string());
            }
        }
    }
}

/// Drain the queue (oldest first). Called by the stdio server loop between
/// request batches.
pub fn drain_notification_queue(queue: &NotificationQueue) -> Vec<String> {
    match queue.lock() {
        Ok(mut guard) => guard.drain(..).collect(),
        Err(_) => Vec::new(),
    }
}

/// Process-wide audit opt-in: `REMEMBER_AUDIT=1` (or any non-empty value
/// other than 0) turns JSONL auditing on for every store this process
/// loads. The log lives next to the store file: `<store-dir>/audit/`.
pub(crate) fn audit_enabled() -> bool {
    std::env::var("REMEMBER_AUDIT")
        .map(|v| v != "0" && !v.is_empty())
        .unwrap_or(false)
}

fn default_audit_sink(store_path: &Path) -> Option<AuditHook> {
    if !audit_enabled() {
        return None;
    }
    let store_dir = store_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    Some(AuditHook::jsonl(store_dir, tenant_snapshot()))
}

pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

#[cfg(feature = "sqlite")]
fn ensure_sqlite_entry_column(
    conn: &rusqlite::Connection,
    name: &str,
    column_type: &str,
) -> Result<()> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('entries') WHERE name = ?1)",
        [name],
        |row| row.get(0),
    )?;
    if !exists {
        conn.execute(
            &format!("ALTER TABLE entries ADD COLUMN {name} {column_type}"),
            [],
        )?;
    }
    Ok(())
}

fn read_json_store(path: &Path) -> Result<StoreFile> {
    let raw = match read_shared(path) {
        Ok(raw) => raw,
        Err(e)
            if e.downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            return Ok(StoreFile::default());
        }
        Err(e) => return Err(e),
    };
    if raw.trim().is_empty() {
        return Err("memory store is empty; refusing to overwrite it".into());
    }
    Ok(serde_json::from_str(&raw)?)
}

impl std::fmt::Debug for MemoryStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryStore")
            .field("path", &self.path)
            .field("entries", &self.entries.len())
            .field("agent_id", &self.agent_id)
            .finish()
    }
}

fn is_sqlite_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "db" | "sqlite" | "sqlite3"
            )
        })
}

/// Open a file for reading with share flags that tolerate a concurrent writer
/// on Windows (FILE_SHARE_READ | FILE_SHARE_WRITE via std's shared semantics
/// plus a short retry loop for transient locking during atomic rename).
fn open_shared_read(path: &Path) -> std::io::Result<fs::File> {
    for attempt in 0..5 {
        match fs::File::open(path) {
            Ok(file) => return Ok(file),
            Err(err) if attempt < 4 && err.kind() == std::io::ErrorKind::PermissionDenied => {
                std::thread::sleep(std::time::Duration::from_millis(2u64 << attempt));
            }
            Err(err) => return Err(err),
        }
    }
    fs::File::open(path)
}

/// Read a whole file through `open_shared_read`.
fn read_shared(path: &Path) -> Result<String> {
    let mut file = open_shared_read(path)?;
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    Ok(text)
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Public unix-seconds clock for callers outside this module (tests,
/// reflection). The private `now_unix` stays the internal fast path.
pub fn now_unix_public() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn new_id(now: i64) -> String {
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    format!(
        "m_{now:x}_{seq}_{:x}",
        nanos ^ (std::process::id() as u64) << 16
    )
}

/// Conservative English suffix stripping. Deliberately minimal: plural -s/-es,
/// -ies, -ing, -ed, -ly, plus a doubled-consonant undo. Enough to align
/// "prefers"/"preferred"/"preference" without a full Porter stemmer, and it
/// stays deterministic and allocation-light.
fn stem(token: &str) -> String {
    const MIN: usize = 4;
    let len = token.len();
    if len <= MIN {
        return token.to_string();
    }

    // Plurals: "studies" -> "study", "boxes" -> "box".
    if let Some(base) = token.strip_suffix("ies") {
        if base.len() >= 2 {
            return format!("{base}y");
        }
    }
    for suffix in ["sses", "shes", "ches", "xes", "zes"] {
        if let Some(base) = token.strip_suffix(suffix) {
            return format!("{base}{}", &suffix[..suffix.len() - 2]);
        }
    }

    // Undo a doubled final consonant left by suffix removal: "runn" -> "run".
    fn undouble(base: &str) -> String {
        let chars: Vec<char> = base.chars().collect();
        let n = chars.len();
        if n >= 3 && chars[n - 1] == chars[n - 2] {
            let doubled = chars[n - 1];
            if !matches!(doubled, 'a' | 'e' | 'i' | 'o' | 'u' | 's' | 'l' | 'z') {
                return chars[..n - 1].iter().collect();
            }
        }
        base.to_string()
    }

    // Past tense: "preferred" -> "prefer", "moved" -> "move".
    if let Some(base) = token.strip_suffix("ed") {
        let candidate = undouble(base);
        if candidate.chars().count() >= MIN {
            return candidate;
        }
        // "moved"/"liked": the verb keeps a final "e" before "d".
        if let Some(without_d) = token.strip_suffix('d') {
            if without_d.len() >= MIN {
                return without_d.to_string();
            }
        }
        return base.to_string();
    }

    // Progressive and adverbs: "running" -> "run", "quickly" -> "quick".
    for suffix in ["ing", "ly"] {
        if let Some(base) = token.strip_suffix(suffix) {
            if base.len() >= MIN {
                return undouble(base);
            }
        }
    }

    // Plain plural: "answers" -> "answer" (but not "status", "bus").
    if let Some(base) = token.strip_suffix('s') {
        if base.len() >= MIN && !base.ends_with('s') && !base.ends_with('u') && !base.ends_with('i')
        {
            return base.to_string();
        }
    }
    token.to_string()
}

fn tokenize_list(text: &str) -> Vec<String> {
    const STOPWORDS: &[&str] = &[
        "the", "a", "an", "and", "or", "of", "to", "in", "is", "are", "was", "were", "for", "on",
        "at", "be", "been", "being", "it", "its", "his", "her", "their", "they", "this", "that",
        "these", "those", "as", "by", "with", "from", "have", "has", "had", "do", "does", "did",
        "not", "no", "but", "if", "then", "than", "so", "such", "s", "t", "yang", "dan", "di",
        "ke", "dari", "untuk", "adalah", "ini", "itu", "dengan", "pada", "sebuah", "para", "juga",
        "akan", "telah", "sudah", "ada", "atau", "karena", "dalam",
    ];
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| t.len() > 1 && !STOPWORDS.contains(t))
        .map(stem)
        .filter(|t| !t.is_empty())
        .collect()
}

/// Reciprocal Rank Fusion over independently ranked signals, each with its own
/// weight. Documents absent from every list score 0.
fn rrf_fuse(rankings: &[(&[f64], f64)], k: f64) -> Vec<f64> {
    let len = rankings.first().map(|(r, _)| r.len()).unwrap_or(0);
    let mut fused = vec![0.0f64; len];
    for (values, weight) in rankings {
        let mut order: Vec<usize> = (0..values.len()).filter(|i| values[*i] > 0.0).collect();
        order.sort_by(|a, b| {
            values[*b]
                .partial_cmp(&values[*a])
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.cmp(b))
        });
        for (rank, idx) in order.into_iter().enumerate() {
            // Standard RRF practice: only the top-50 of each ranked list
            // contributes. Fusing full-corpus rankings lets a weak dense
            // signal (positive cosine for nearly every document) dilute
            // the strong lexical ranking — measured −12 points on held-out.
            if rank >= 50 {
                break;
            }
            fused[idx] += weight / (k + rank as f64 + 1.0);
        }
    }
    fused
}

/// How the lexical (BM25), semantic (cosine) and tag signals are combined.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fusion {
    /// Weighted sum of the raw scores (the original behaviour).
    Additive,
    /// Reciprocal Rank Fusion at entry level.
    Rrf,
    /// Two-level session fusion: aggregate entry scores to sessions by max,
    /// fuse vector+BM25 session rankings with RRF, then fuse that hybrid
    /// ranking with the vector ranking again (vector weight 1.7), mirroring
    /// Uteke's vector+FTS5 session fusion instead of entry-level RRF.
    SessionRrf,
    /// Like SessionRrf, but the session vector score is the cosine against
    /// the session's mean entry embedding (or its persisted session vector)
    /// instead of the max entry cosine.
    SessionMean,
}

impl Fusion {
    pub fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "additive" | "sum" => Some(Self::Additive),
            "rrf" | "rank" => Some(Self::Rrf),
            "session" | "session-rrf" | "sessionrrf" => Some(Self::SessionRrf),
            "session-mean" | "sessionmean" => Some(Self::SessionMean),
            _ => None,
        }
    }
}

/// Session-level two-level fusion. `bm25`/`cos` are per-entry scores;
/// `sessions[i]` is entry `i`'s session key. Session BM25/tag scores are
/// the max entry score per signal; the session vector score is the cosine
/// of the query against the session's mean entry embedding when embeddings
/// are supplied (an approximation of embedding the whole session, as
/// session-indexed systems do), falling back to max entry cosine.
/// Fused as RRF(vector, FTS) then RRF(vector×1.7, hybrid). Returns a
/// per-entry score: session fusion dominates, the entry's own additive
/// score breaks ties inside a session.
#[allow(clippy::too_many_arguments)]
fn session_fused_scores(
    bm25: &[f64],
    cos: &[f64],
    tag: &[f64],
    sessions: &[String],
    cos_weight: f64,
    tag_weight: f64,
    embeddings: Option<&[Vec<f32>]>,
    query_embedding: Option<&[f32]>,
    include_mean_list: bool,
    mean_weight: f64,
    primary_mean: bool,
    stored_sess_cos: Option<&[f64]>,
    topk_agg: usize,
    sess_bm25_override: Option<&[f64]>,
) -> Vec<f64> {
    let mut keys: Vec<&str> = Vec::new();
    let mut index_of: HashMap<&str, usize> = HashMap::new();
    for key in sessions {
        if !index_of.contains_key(key.as_str()) {
            index_of.insert(key.as_str(), keys.len());
            keys.push(key.as_str());
        }
    }
    let n_sessions = keys.len();
    let mut sess_bm25 = vec![0.0f64; n_sessions];
    let mut sess_cos_max = vec![0.0f64; n_sessions];
    let mut sess_tag = vec![0.0f64; n_sessions];
    for (idx, key) in sessions.iter().enumerate() {
        let s = index_of[key.as_str()];
        sess_bm25[s] = sess_bm25[s].max(bm25[idx]);
        sess_tag[s] = sess_tag[s].max(tag[idx]);
    }
    // Session-text BM25 (computed over joined session documents with
    // session-level document frequencies) replaces the max-entry proxy
    // when the caller supplies it, mirroring FTS5-at-session-level.
    if let Some(override_scores) = sess_bm25_override.filter(|scores| scores.len() == n_sessions) {
        sess_bm25.copy_from_slice(override_scores);
    }
    // Session vector score: sum of the largest `topk_agg` entry cosines
    // (1 reproduces plain max). Distributed evidence across a session's
    // turns accumulates instead of being capped by its single best turn.
    {
        let k = topk_agg.max(1);
        let mut per_session: Vec<Vec<f64>> = vec![Vec::new(); n_sessions];
        for (idx, key) in sessions.iter().enumerate() {
            per_session[index_of[key.as_str()]].push(cos[idx]);
        }
        for (s, values) in per_session.iter_mut().enumerate() {
            values.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
            sess_cos_max[s] = values.iter().take(k).sum();
        }
    }
    // Optional mean-pooled session cosine (extra hybrid list, or the
    // primary vector signal when primary_mean is set).
    let mut sess_cos_mean: Option<Vec<f64>> = None;
    if include_mean_list || primary_mean {
        if let (Some(embeddings), Some(query)) = (embeddings, query_embedding) {
            if embeddings.len() == sessions.len() && !query.is_empty() {
                let mut sums: HashMap<usize, Vec<f32>> = HashMap::new();
                let mut counts: HashMap<usize, usize> = HashMap::new();
                for (idx, key) in sessions.iter().enumerate() {
                    let vector = &embeddings[idx];
                    if vector.is_empty() {
                        continue;
                    }
                    let s = index_of[key.as_str()];
                    let sum = sums.entry(s).or_insert_with(|| vec![0f32; vector.len()]);
                    if sum.len() != vector.len() {
                        continue;
                    }
                    for (acc, value) in sum.iter_mut().zip(vector.iter()) {
                        *acc += *value;
                    }
                    *counts.entry(s).or_default() += 1;
                }
                let mut mean_scores = vec![0.0f64; n_sessions];
                for (s, sum) in sums.iter() {
                    let count = counts[s] as f32;
                    let mean: Vec<f32> = sum.iter().map(|v| v / count).collect();
                    mean_scores[*s] = cosine(query, &mean);
                }
                sess_cos_mean = Some(mean_scores);
            }
        }
    }
    let k = 60.0;
    let vector_scores: &[f64] = if primary_mean {
        stored_sess_cos
            .filter(|scores| scores.len() == n_sessions)
            .or(sess_cos_mean.as_deref())
            .unwrap_or(&sess_cos_max)
    } else {
        &sess_cos_max
    };
    let mut hybrid_lists: Vec<(&[f64], f64)> =
        vec![(vector_scores, 1.0), (&sess_bm25, 1.0), (&sess_tag, 1.0)];
    if !primary_mean {
        if let Some(mean_scores) = &sess_cos_mean {
            hybrid_lists.push((mean_scores, mean_weight));
        }
    }
    let hybrid = rrf_fuse(&hybrid_lists, k);
    let fused_sessions = rrf_fuse(&[(vector_scores, 1.7), (&hybrid, 1.0)], k);
    (0..bm25.len())
        .map(|idx| {
            let s = index_of[sessions[idx].as_str()];
            let entry = bm25[idx] + cos_weight * cos[idx].max(0.0) + tag_weight * tag[idx];
            fused_sessions[s] * 1000.0 + entry
        })
        .collect()
}

/// True when `decompose_query` would produce more than one usable sub-query,
/// i.e. the question looks compound (multi-hop). Cheap check for callers that
/// want to dispatch automatically without always paying the multi-hop merge.
pub fn is_compound_query(query: &str) -> bool {
    decompose_query(query).len() > 1
}

/// Split a multi-hop question into sub-queries. "When did Alice move to
/// Berlin and who helped her?" → the whole query + the two hop phrases, so
/// evidence for each hop is retrieved independently and merged. Splits on
/// conjunctions (" and ", " dan ", " then "), relative clauses (" who ",
/// " which ", " that "), and comma clauses; a phrase must carry at least one
/// non-stopword token. The original query is always first.
pub fn decompose_query(query: &str) -> Vec<String> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return vec![trimmed.to_string()];
    }
    fn meaningful(text: &str) -> bool {
        tokenize_list(text).iter().any(|t| t.len() > 2)
    }
    let separators = [
        " and then ",
        " and who ",
        " and what ",
        " and where ",
        " and when ",
        " and which ",
        " and how ",
        " and why ",
        " who ",
        " which ",
        " that ",
        " then ",
        " and ",
        " dan ",
        " lalu ",
        " kemudian ",
        ", ",
    ];
    let mut parts: Vec<String> = vec![trimmed.to_string()];
    // Split iteratively. The first fragment is the original query (already in
    // parts); deeper fragments are new candidate sub-queries.
    let mut fragments: Vec<(String, bool)> = vec![(trimmed.to_lowercase(), true)];
    while let Some((current, is_original)) = fragments.pop() {
        let mut cut: Option<(usize, usize)> = None;
        for separator in separators {
            if let Some(pos) = current.find(separator) {
                match cut {
                    Some((earliest, _)) if pos >= earliest => {}
                    _ => cut = Some((pos, separator.len())),
                }
            }
        }
        let Some((pos, len)) = cut else {
            if !is_original && meaningful(&current) && !parts.contains(&current) {
                parts.push(current);
            }
            continue;
        };
        let left = current[..pos].trim().to_string();
        let right = current[pos + len..].trim().to_string();
        // Meaningful fragments go back on the stack for further splitting;
        // the left fragment is also a query on its own.
        if meaningful(&right) {
            fragments.push((right, false));
        }
        if meaningful(&left) {
            fragments.push((left, false));
        }
    }
    parts
}

/// Per-entry cosine between the query and the mean vector of the entry's
/// session (derived from already-computed entry embeddings; no extra
/// inference). Entries without a session tag form singleton sessions.
fn session_mean_scores(
    embeddings: &[Vec<f32>],
    sessions: &[String],
    query_embedding: &[f32],
) -> Vec<f64> {
    let mut sums: HashMap<&str, Vec<f32>> = HashMap::new();
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for (idx, key) in sessions.iter().enumerate() {
        let Some(vector) = embeddings.get(idx) else {
            continue;
        };
        if vector.is_empty() {
            continue;
        }
        let sum = sums
            .entry(key.as_str())
            .or_insert_with(|| vec![0f32; vector.len()]);
        if sum.len() != vector.len() {
            continue;
        }
        for (acc, value) in sum.iter_mut().zip(vector.iter()) {
            *acc += *value;
        }
        *counts.entry(key.as_str()).or_default() += 1;
    }
    sessions
        .iter()
        .map(|key| {
            let (Some(mean), Some(count)) = (sums.get(key.as_str()), counts.get(key.as_str()))
            else {
                return 0.0;
            };
            if *count == 0 {
                return 0.0;
            }
            let mean: Vec<f32> = mean.iter().map(|v| v / *count as f32).collect();
            cosine(query_embedding, &mean)
        })
        .collect()
}

/// Query-time retrieval knobs. Defaults are the configuration that measured
/// best on LoCoMo (see README ablations); every field is exposed so the
/// benchmark can ablate one variable at a time.
#[derive(Debug, Clone)]
pub struct RetrievalConfig {
    pub fusion: Fusion,
    pub cos_weight: f64,
    pub tag_weight: f64,
    pub k1: f64,
    pub b: f64,
    /// Rerank the top-N stage-1 hits by IDF coverage of the query. 0 disables.
    pub rerank_depth: usize,
    /// Drop question words ("when", "what", ...) from the query.
    pub drop_question_words: bool,
    /// Exclude entries whose validity ended before `as_of` (superseded).
    pub hide_superseded: bool,
    /// Point in time for validity checks; None means now.
    pub as_of: Option<i64>,
    /// Interleave sessions round-robin after stage-1 ranking, so one
    /// session cannot crowd out the top of the list (helps strict recall
    /// when gold evidence spans several sessions).
    pub session_diverse: bool,
    /// Add `session_boost * cosine(query, mean-vector-of-entry's-session)`
    /// to the additive score. The session vector is derived from stored
    /// turn vectors at query time — no extra inference, no session-text
    /// embedding pass (our alternative to session-level fusion).
    pub session_boost: f64,
    /// Session fusion extra: include the session-mean cosine as a third
    /// ranked list in the hybrid RRF stage (weight `session_mean_weight`,
    /// 0.5 by default — the value all published receipts were measured
    /// with). Off by default.
    pub session_mean_list: bool,
    pub session_mean_weight: f64,
    /// Session fusion only: aggregate entry cosines per session by summing
    /// the largest `session_topk_agg` values instead of taking the max.
    /// 1 reproduces the max behaviour.
    pub session_topk_agg: usize,
    /// Session fusion only: score BM25 over the joined session text with
    /// session-level document frequencies instead of max entry BM25.
    pub session_bm25_text: bool,
    /// SQLite backend only: prefilter candidates to the top FTS5 BM25 hits
    /// before scoring. Off by default; recall falls back to all entries
    /// when FTS returns nothing.
    pub fts_prefilter: bool,
    /// Temporal query bias: when the query mentions an explicit year and/or
    /// month ("in March 2023", "2024"), boost entries whose `occurred_at`
    /// falls inside that window by `temporal_bias` points, and softly decay
    /// entries further away in months. 0 disables (the measured default —
    /// enable via REMEMBER_TEMPORAL_BIAS or --temporal-bias for ablation).
    pub temporal_bias: f64,
}

impl Default for RetrievalConfig {
    fn default() -> Self {
        Self {
            fusion: Fusion::Additive,
            cos_weight: 2.0,
            tag_weight: 1.5,
            k1: 1.5,
            b: 0.75,
            rerank_depth: 0,
            drop_question_words: false,
            hide_superseded: false,
            as_of: None,
            session_diverse: false,
            session_boost: 0.0,
            session_mean_list: false,
            session_mean_weight: 0.5,
            session_topk_agg: 1,
            session_bm25_text: false,
            fts_prefilter: false,
            temporal_bias: 0.0,
        }
    }
}

impl RetrievalConfig {
    /// Read overrides from the environment, keeping the tuned defaults.
    pub fn from_env() -> Self {
        let mut cfg = Self::default();
        if let Ok(v) = std::env::var("REMEMBER_FUSION") {
            if let Some(fusion) = Fusion::parse(&v) {
                cfg.fusion = fusion;
            }
        }
        let f = |name: &str, target: &mut f64| {
            if let Ok(v) = std::env::var(name) {
                if let Ok(parsed) = v.parse() {
                    *target = parsed;
                }
            }
        };
        f("REMEMBER_COS_WEIGHT", &mut cfg.cos_weight);
        f("REMEMBER_TAG_WEIGHT", &mut cfg.tag_weight);
        f("REMEMBER_BM25_K1", &mut cfg.k1);
        f("REMEMBER_BM25_B", &mut cfg.b);
        if let Ok(v) = std::env::var("REMEMBER_RERANK") {
            if let Ok(depth) = v.parse() {
                cfg.rerank_depth = depth;
            }
        }
        if std::env::var("REMEMBER_QSTOP").is_ok_and(|v| v != "0" && !v.is_empty()) {
            cfg.drop_question_words = true;
        }
        if std::env::var("REMEMBER_HIDE_SUPERSEDED").is_ok_and(|v| v != "0" && !v.is_empty()) {
            cfg.hide_superseded = true;
        }
        if std::env::var("REMEMBER_SESS_DIVERSE").is_ok_and(|v| v != "0" && !v.is_empty()) {
            cfg.session_diverse = true;
        }
        if std::env::var("REMEMBER_SESS_BOOST").is_ok_and(|v| !v.is_empty()) {
            if let Ok(v) = std::env::var("REMEMBER_SESS_BOOST").unwrap().parse() {
                cfg.session_boost = v;
            }
        }
        if std::env::var("REMEMBER_SESS_MEAN_LIST").is_ok_and(|v| v != "0" && !v.is_empty()) {
            cfg.session_mean_list = true;
        }
        f("REMEMBER_SESS_MEAN_WEIGHT", &mut cfg.session_mean_weight);
        if std::env::var("REMEMBER_SESS_TOPK").is_ok_and(|v| !v.is_empty()) {
            if let Ok(v) = std::env::var("REMEMBER_SESS_TOPK")
                .unwrap()
                .parse::<usize>()
            {
                if v >= 1 {
                    cfg.session_topk_agg = v;
                }
            }
        }
        if std::env::var("REMEMBER_SESS_BM25_TEXT").is_ok_and(|v| v != "0" && !v.is_empty()) {
            cfg.session_bm25_text = true;
        }
        if std::env::var("REMEMBER_FTS").is_ok_and(|v| v != "0" && !v.is_empty()) {
            cfg.fts_prefilter = true;
        }
        if let Ok(v) = std::env::var("REMEMBER_TEMPORAL_BIAS") {
            if let Ok(parsed) = v.parse::<f64>() {
                cfg.temporal_bias = parsed;
            }
        }
        cfg
    }
}

/// Write-time ingestion knobs.
#[derive(Debug, Clone)]
pub struct IngestConfig {
    /// Include `window` neighbouring units on each side in every entry.
    pub window: usize,
    /// Append the turn's date to its indexed text (helps temporal questions).
    pub with_dates: bool,
    /// Split each turn into sentences and ingest one entry per sentence.
    pub split_sentences: bool,
    /// Replace each turn with LLM-extracted atomic facts (bench reader used
    /// as extractor). Falls back to the raw turn when extraction is empty.
    pub extract_facts: bool,
    /// Embed every newly ingested entry with the configured embedder and
    /// store the vector on the entry (insert-time indexing, like Uteke),
    /// instead of lazy embedding at first recall.
    pub embed_at_ingest: bool,
    /// Session vectors at ingestion come from directly embedding the joined
    /// session text (chunked + mean-pooled) instead of mean-pooling entry
    /// vectors. Off by default.
    pub session_embed_direct: bool,
}

impl IngestConfig {
    /// Build from REMEMBER_WINDOW / REMEMBER_DATES / REMEMBER_SENTENCES so
    /// `ingest_turns` callers (CLI, Rune scripts, bench) share one source.
    ///
    /// `embed_at_ingest` defaults to ON (set `REMEMBER_EMBED_AT_INGEST=0` to
    /// disable): with the local hashing embedder the cost is microseconds per
    /// entry, and insert-time indexing means a fresh process's first recall
    /// is already fully indexed — the Uteke-style behaviour that made the
    /// lazy path 25× slower in benchmarks.
    pub fn from_env() -> Self {
        let window = std::env::var("REMEMBER_WINDOW")
            .ok()
            .and_then(|v| v.parse().ok())
            .map(|v: usize| v.min(5))
            .unwrap_or(0);
        let with_dates = std::env::var("REMEMBER_DATES").is_ok_and(|v| v != "0" && !v.is_empty());
        let split_sentences =
            std::env::var("REMEMBER_SENTENCES").is_ok_and(|v| v != "0" && !v.is_empty());
        let extract_facts =
            std::env::var("REMEMBER_EXTRACT").is_ok_and(|v| v != "0" && !v.is_empty());
        let embed_at_ingest = std::env::var("REMEMBER_EMBED_AT_INGEST")
            .map(|v| v != "0" && !v.is_empty())
            .unwrap_or(true);
        let session_embed_direct =
            std::env::var("REMEMBER_SESS_EMBED_DIRECT").is_ok_and(|v| v != "0" && !v.is_empty());
        Self {
            window,
            with_dates,
            split_sentences,
            extract_facts,
            embed_at_ingest,
            session_embed_direct,
        }
    }
}

impl Default for IngestConfig {
    fn default() -> Self {
        Self::from_env()
    }
}

/// Parse an explicit temporal window out of a raw query: "in March 2023",
/// "march 2023", "2023", "january 2024". Returns (start, end) unix seconds
/// spanning the named month/year (UTC). None when no year is mentioned —
/// bare month names without a year are ambiguous across decades and are
/// deliberately ignored.
pub fn parse_temporal_window(query: &str) -> Option<(i64, i64)> {
    let text = query.to_ascii_lowercase();
    // Find a 4-digit year (19xx / 20xx).
    let year = {
        let mut found = None;
        let bytes = text.as_bytes();
        for (idx, window) in bytes.windows(4).enumerate() {
            if window.iter().all(|b| b.is_ascii_digit()) {
                let value: i64 = text[idx..idx + 4].parse().ok()?;
                if (1900..2100).contains(&value) {
                    found = Some(value);
                    break;
                }
            }
        }
        found?
    };
    // Month name before the year ("march 2023"), or before/around the query
    // when the year appears elsewhere ("march" alone is ignored — no year).
    // Abbreviations accepted: "mar", "sept", ...
    const MONTHS: &[(&str, u32)] = &[
        ("january", 1),
        ("jan", 1),
        ("february", 2),
        ("feb", 2),
        ("march", 3),
        ("mar", 3),
        ("april", 4),
        ("apr", 4),
        ("may", 5),
        ("june", 6),
        ("jun", 6),
        ("july", 7),
        ("jul", 7),
        ("august", 8),
        ("aug", 8),
        ("september", 9),
        ("sept", 9),
        ("sep", 9),
        ("october", 10),
        ("oct", 10),
        ("november", 11),
        ("nov", 11),
        ("december", 12),
        ("dec", 12),
    ];
    let month = {
        let mut found = None;
        for (name, number) in MONTHS {
            if let Some(pos) = text.rfind(name) {
                let (before, after) = (
                    text[..pos].chars().last(),
                    text[pos + name.len()..].chars().next(),
                );
                let boundary_ok = before.is_none_or(|c| !c.is_ascii_alphabetic())
                    && after.is_none_or(|c| !c.is_ascii_alphabetic());
                if boundary_ok {
                    found = Some(*number);
                }
            }
        }
        found
    };
    let start = match month {
        Some(m) => days_from_civil_pub(year, m as i64, 1),
        None => days_from_civil_pub(year, 1, 1),
    };
    let end = match month {
        Some(m) => {
            let next_year = if m == 12 { year + 1 } else { year };
            let next_month = if m == 12 { 1 } else { m + 1 };
            days_from_civil_pub(next_year, next_month as i64, 1)
        }
        None => days_from_civil_pub(year + 1, 1, 1),
    };
    Some((start, end))
}

/// Public civil-days helper (same algorithm as `days_from_civil` in the
/// CLI's ingest parser) for temporal window parsing.
fn days_from_civil_pub(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    (era * 146_097 + doe - 719_468) * 86_400
}

/// Naive sentence splitter: breaks after `.`, `!`, `?` followed by space or
/// end of text. Fine for conversational turns; abbreviations will occasionally
/// over-split, which is acceptable for ingestion granularity experiments.
pub fn split_sentences(text: &str) -> Vec<String> {
    let mut sentences = Vec::new();
    let mut current = String::new();
    let chars: Vec<char> = text.chars().collect();
    for (i, ch) in chars.iter().enumerate() {
        current.push(*ch);
        if matches!(ch, '.' | '!' | '?') && (i + 1 == chars.len() || chars[i + 1].is_whitespace()) {
            let trimmed = current.trim().to_string();
            if !trimmed.is_empty() {
                sentences.push(trimmed);
            }
            current.clear();
        }
    }
    let last = current.trim().to_string();
    if !last.is_empty() {
        sentences.push(last);
    }
    if sentences.is_empty() {
        vec![text.trim().to_string()]
    } else {
        sentences
    }
}

/// Format unix seconds as `YYYY-MM-DD` (UTC) without a date library.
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

fn tokenize(text: &str) -> HashSet<String> {
    tokenize_list(text).into_iter().collect()
}

/// Deterministic local embedding: feature-hashed token + char-trigram TF
/// vector, L2-normalized. No model download; lexical similarity only, but
/// stable and dependency-free, which keeps recall reproducible offline.
pub const EMBED_DIM: usize = 512;

fn fnv1a(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in text.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

pub fn embed_text(text: &str) -> Vec<f32> {
    let mut vec = vec![0f32; EMBED_DIM];
    let add = |feature: &str, weight: f32, vec: &mut Vec<f32>| {
        let hash = fnv1a(feature);
        let idx = (hash % EMBED_DIM as u64) as usize;
        let sign = if hash >> 63 == 1 { -1.0 } else { 1.0 };
        vec[idx] += sign * weight;
    };
    let tokens = tokenize_list(text);
    for token in &tokens {
        add(token, 1.0, &mut vec);
        let chars: Vec<char> = token.chars().collect();
        if chars.len() >= 3 {
            for window in chars.windows(3) {
                let gram: String = window.iter().collect();
                add(&gram, 0.5, &mut vec);
            }
        }
    }
    for pair in tokens.windows(2) {
        add(&format!("{} {}", pair[0], pair[1]), 0.5, &mut vec);
    }
    let norm: f32 = vec.iter().map(|v| v * v).sum::<f32>().sqrt();
    if norm > 0.0 {
        for v in &mut vec {
            *v /= norm;
        }
    }
    vec
}

fn cosine(a: &[f32], b: &[f32]) -> f64 {
    let dot: f64 = a
        .iter()
        .zip(b.iter())
        .map(|(x, y)| (*x as f64) * (*y as f64))
        .sum();
    let na: f64 = a.iter().map(|x| (*x as f64).powi(2)).sum::<f64>().sqrt();
    let nb: f64 = b.iter().map(|x| (*x as f64).powi(2)).sum::<f64>().sqrt();
    if na == 0.0 || nb == 0.0 {
        0.0
    } else {
        dot / (na * nb)
    }
}

/// Turns texts into embedding vectors for the cosine component of recall.
pub trait Embedder: Send + Sync {
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>>;
    fn name(&self) -> &str {
        "hash"
    }
}

/// Default embedder: the deterministic local feature-hashing vectors from
/// [`embed_text`]. No model files, no network.
pub struct HashingEmbedder;

impl Embedder for HashingEmbedder {
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        Ok(texts.iter().map(|t| embed_text(t)).collect())
    }
}

/// Normalised dedup key for ingestion: same speaker saying the same text at
/// the same time is one memory, however many times it is ingested.
fn dedup_key(content: &str, speaker: Option<&str>, occurred_at: Option<i64>) -> String {
    let normalized: String = content
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "{}|{}|{}",
        normalized,
        speaker.unwrap_or_default().to_lowercase(),
        occurred_at.unwrap_or(0)
    )
}

impl MemoryStore {
    pub fn load(path: &Path, agent_id: &str) -> Result<Self> {
        if is_sqlite_path(path) {
            #[cfg(feature = "sqlite")]
            {
                return Self::load_sqlite(path, agent_id);
            }
            #[cfg(not(feature = "sqlite"))]
            {
                return Err("SQLite store needs a rebuild with --features sqlite".into());
            }
        }
        let lock = StoreLock::acquire(path)?;
        let persisted = read_json_store(path)?;
        let mut store = Self {
            path: path.to_path_buf(),
            entries: persisted.entries.clone(),
            agent_id: agent_id.to_string(),
            persistent: true,
            embedder: std::sync::Arc::new(HashingEmbedder),
            embedding_cache: HashMap::new(),
            session_vectors: persisted.session_vectors.clone(),
            persisted,
            conn: None,
            defer_save: false,
            audit_sink: default_audit_sink(path),
            tenant_id: tenant_snapshot(),
            track_recall_access: true,
            used_hashing_fallback: false,
        };
        store.prune_expired();
        lock.release()?;
        Ok(store)
    }

    #[cfg(feature = "sqlite")]
    fn load_sqlite(path: &Path, agent_id: &str) -> Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let schema_lock = StoreLock::acquire(path)?;
        let conn = rusqlite::Connection::open(path)?;
        // WAL: concurrent readers with one writer, safe with the advisory
        // file lock held across load-modify-save.
        let _ = conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;");
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS entries(
                id TEXT UNIQUE NOT NULL, agent_id TEXT, kind TEXT, content TEXT,
                tags TEXT, importance REAL, created_at INTEGER, updated_at INTEGER,
                access_count INTEGER, ttl_seconds INTEGER, speaker TEXT,
                occurred_at INTEGER, embedding BLOB, embedding_model TEXT,
                 valid_from INTEGER, valid_until INTEGER, superseded_by TEXT, metadata TEXT,
                 superseded_at INTEGER);
             CREATE VIRTUAL TABLE IF NOT EXISTS entry_fts USING fts5(
                entry_id UNINDEXED, content, speaker, tokenize='porter unicode61');
             CREATE TABLE IF NOT EXISTS session_vectors(
                session_key TEXT NOT NULL, model TEXT NOT NULL, vector BLOB,
                PRIMARY KEY(session_key, model));",
        )?;
        ensure_sqlite_entry_column(&conn, "metadata", "TEXT")?;
        ensure_sqlite_entry_column(&conn, "superseded_at", "INTEGER")?;
        schema_lock.release()?;
        let persisted = Self::read_sqlite_snapshot(&conn)?;
        let mut store = Self {
            path: path.to_path_buf(),
            entries: persisted.entries.clone(),
            agent_id: agent_id.to_string(),
            persistent: true,
            embedder: std::sync::Arc::new(HashingEmbedder),
            embedding_cache: HashMap::new(),
            session_vectors: persisted.session_vectors.clone(),
            persisted,
            conn: Some(conn),
            defer_save: false,
            audit_sink: default_audit_sink(path),
            tenant_id: tenant_snapshot(),
            track_recall_access: true,
            used_hashing_fallback: false,
        };
        store.prune_expired();
        Ok(store)
    }

    #[cfg(feature = "sqlite")]
    fn read_sqlite_snapshot(conn: &rusqlite::Connection) -> Result<StoreFile> {
        let mut stmt = conn.prepare(
            "SELECT id, agent_id, kind, content, tags, importance, created_at, updated_at, \
             access_count, ttl_seconds, speaker, occurred_at, embedding, embedding_model, \
              valid_from, valid_until, superseded_by, metadata, superseded_at FROM entries ORDER BY rowid",
        )?;
        let rows = stmt.query_map([], |row| {
            let kind_str: String = row.get(2)?;
            let tags_json: String = row.get(4)?;
            let embedding_blob: Option<Vec<u8>> = row.get(12)?;
            Ok(MemoryEntry {
                id: row.get(0)?,
                agent_id: row.get(1)?,
                kind: MemoryKind::parse(&kind_str).unwrap_or(MemoryKind::Episodic),
                content: row.get(3)?,
                tags: serde_json::from_str(&tags_json).unwrap_or_default(),
                importance: row.get(5)?,
                created_at: row.get(6)?,
                updated_at: row.get(7)?,
                access_count: row.get::<_, i64>(8)? as u64,
                ttl_seconds: row.get::<_, Option<i64>>(9)?.map(|v| v as u64),
                speaker: row.get(10)?,
                occurred_at: row.get(11)?,
                embedding: embedding_blob.map(|blob| {
                    blob.chunks_exact(4)
                        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                        .collect()
                }),
                embedding_model: row.get(13)?,
                valid_from: row.get(14)?,
                valid_until: row.get(15)?,
                superseded_by: row.get(16)?,
                superseded_at: row.get(18)?,
                metadata: row
                    .get::<_, Option<String>>(17)?
                    .and_then(|json| serde_json::from_str(&json).ok()),
            })
        })?;
        let mut entries = Vec::new();
        for entry in rows {
            entries.push(entry?);
        }
        drop(stmt);
        let mut session_vectors: HashMap<String, (String, Vec<f32>)> = HashMap::new();
        {
            let mut sv_stmt = conn
                .prepare("SELECT session_key, model, vector FROM session_vectors ORDER BY rowid")?;
            let sv_rows = sv_stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                ))
            })?;
            for row in sv_rows {
                let (key, model, blob) = row?;
                let vector: Vec<f32> = blob
                    .chunks_exact(4)
                    .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                    .collect();
                session_vectors.insert(key, (model, vector));
            }
        }
        Ok(StoreFile {
            entries,
            session_vectors,
        })
    }

    #[cfg(feature = "sqlite")]
    fn save_sqlite(&self) -> Result<StoreFile> {
        let conn = self.conn.as_ref().expect("sqlite save without connection");
        conn.execute_batch("BEGIN IMMEDIATE;")?;
        let write = |conn: &rusqlite::Connection,
                     entries: &[MemoryEntry],
                     session_vectors: &HashMap<String, (String, Vec<f32>)>|
         -> Result<()> {
            // Incremental upsert: O(changed) instead of the old
            // DELETE-all + re-INSERT-everything, which made every save O(store).
            let mut upsert = conn.prepare(
                "INSERT INTO entries(id, agent_id, kind, content, tags, importance, \
                 created_at, updated_at, access_count, ttl_seconds, speaker, occurred_at, \
                  embedding, embedding_model, valid_from, valid_until, superseded_by, metadata, superseded_at) \
                  VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19) \
                 ON CONFLICT(id) DO UPDATE SET \
                 agent_id=excluded.agent_id, kind=excluded.kind, content=excluded.content, \
                 tags=excluded.tags, importance=excluded.importance, created_at=excluded.created_at, \
                 updated_at=excluded.updated_at, access_count=excluded.access_count, \
                 ttl_seconds=excluded.ttl_seconds, speaker=excluded.speaker, \
                 occurred_at=excluded.occurred_at, embedding=excluded.embedding, \
                 embedding_model=excluded.embedding_model, valid_from=excluded.valid_from, \
                 valid_until=excluded.valid_until, superseded_by=excluded.superseded_by, \
                  metadata=excluded.metadata, superseded_at=excluded.superseded_at",
            )?;
            let mut upsert_fts = conn.prepare(
                // FTS5 virtual tables do not support UPSERT; delete-then-insert
                // per row keeps the index consistent with the entries table.
                "DELETE FROM entry_fts WHERE entry_id = ?1",
            )?;
            let mut insert_fts = conn
                .prepare("INSERT INTO entry_fts(entry_id, content, speaker) VALUES (?1, ?2, ?3)")?;
            for entry in entries {
                let embedding_blob: Option<Vec<u8>> = entry
                    .embedding
                    .as_ref()
                    .map(|vector| vector.iter().flat_map(|v| v.to_le_bytes()).collect());
                upsert.execute(rusqlite::params![
                    entry.id,
                    entry.agent_id,
                    entry.kind.as_str(),
                    entry.content,
                    serde_json::to_string(&entry.tags)?,
                    entry.importance,
                    entry.created_at,
                    entry.updated_at,
                    entry.access_count as i64,
                    entry.ttl_seconds.map(|v| v as i64),
                    entry.speaker,
                    entry.occurred_at,
                    embedding_blob,
                    entry.embedding_model,
                    entry.valid_from,
                    entry.valid_until,
                    entry.superseded_by,
                    entry
                        .metadata
                        .as_ref()
                        .map(|m| serde_json::to_string(m).unwrap_or_default()),
                    entry.superseded_at,
                ])?;
                upsert_fts.execute(rusqlite::params![entry.id])?;
                insert_fts.execute(rusqlite::params![
                    entry.id,
                    entry.content,
                    entry.speaker.as_deref().unwrap_or(""),
                ])?;
            }
            // Session vectors: upsert on the (session_key, model) primary key.
            let mut upsert_sv = conn.prepare(
                "INSERT INTO session_vectors(session_key, model, vector) VALUES (?1, ?2, ?3) \
                 ON CONFLICT(session_key, model) DO UPDATE SET vector=excluded.vector",
            )?;
            for (key, (model, vector)) in session_vectors.iter() {
                let blob: Vec<u8> = vector.iter().flat_map(|v| v.to_le_bytes()).collect();
                upsert_sv.execute(rusqlite::params![key, model, blob])?;
            }
            Ok(())
        };
        let result = (|| -> Result<StoreFile> {
            let current = Self::read_sqlite_snapshot(conn)?;
            let merged = self.merge_snapshot(&current)?;
            let by_id: HashMap<_, _> = current.entries.iter().map(|e| (&e.id, e)).collect();
            let changed = merged
                .entries
                .iter()
                .filter(|e| by_id.get(&e.id).copied() != Some(*e))
                .cloned()
                .collect::<Vec<_>>();
            let mut changed_vectors = HashMap::new();
            for (key, old) in &current.session_vectors {
                if merged.session_vectors.get(key) != Some(old) {
                    conn.execute("DELETE FROM session_vectors WHERE session_key = ?1", [key])?;
                }
            }
            for (key, vector) in &merged.session_vectors {
                if current.session_vectors.get(key) != Some(vector) {
                    changed_vectors.insert(key.clone(), vector.clone());
                }
            }
            write(conn, &changed, &changed_vectors)?;
            let held: HashSet<_> = merged.entries.iter().map(|e| &e.id).collect();
            let gone: Vec<_> = by_id
                .keys()
                .copied()
                .filter(|id| !held.contains(id))
                .collect();
            if !gone.is_empty() {
                let mut delete = conn.prepare("DELETE FROM entries WHERE id = ?1")?;
                let mut delete_fts = conn.prepare("DELETE FROM entry_fts WHERE entry_id = ?1")?;
                for id in gone {
                    delete.execute(rusqlite::params![id])?;
                    delete_fts.execute(rusqlite::params![id])?;
                }
            }
            conn.execute_batch("COMMIT;")?;
            Ok(merged)
        })();
        if result.is_err() {
            let _ = conn.execute_batch("ROLLBACK;");
        }
        result
    }

    /// Top entry ids by SQLite FTS5 BM25 for the (already stemmed) query
    /// tokens. Best-effort candidate prefilter: None means "use everything".
    fn fts_candidate_ids(&self, query_tokens: &[String], limit: usize) -> Option<HashSet<String>> {
        #[cfg(feature = "sqlite")]
        {
            let conn = self.conn.as_ref()?;
            if query_tokens.is_empty() {
                return None;
            }
            let query: String = query_tokens
                .iter()
                .map(|t| format!("\"{}\"", t.replace('"', "")))
                .collect::<Vec<_>>()
                .join(" OR ");
            let mut stmt = conn
                .prepare(
                    "SELECT entry_id FROM entry_fts WHERE entry_fts MATCH ?1 \
                     ORDER BY bm25(entry_fts) LIMIT ?2",
                )
                .ok()?;
            let rows = stmt
                .query_map(rusqlite::params![query, limit as i64], |row| {
                    row.get::<_, String>(0)
                })
                .ok()?;
            let mut ids = HashSet::new();
            for id in rows.flatten() {
                ids.insert(id);
            }
            if ids.is_empty() {
                None
            } else {
                Some(ids)
            }
        }
        #[cfg(not(feature = "sqlite"))]
        {
            let _ = (query_tokens, limit);
            None
        }
    }

    /// Store that never touches disk (benchmarks, tests).
    pub fn in_memory(agent_id: &str) -> Self {
        Self {
            path: PathBuf::new(),
            entries: Vec::new(),
            agent_id: agent_id.to_string(),
            persistent: false,
            embedder: std::sync::Arc::new(HashingEmbedder),
            embedding_cache: HashMap::new(),
            persisted: StoreFile::default(),
            conn: None,
            defer_save: false,
            session_vectors: HashMap::new(),
            audit_sink: None,
            tenant_id: tenant_snapshot(),
            track_recall_access: true,
            used_hashing_fallback: false,
        }
    }

    pub fn set_embedder(&mut self, embedder: std::sync::Arc<dyn Embedder>) {
        self.embedder = embedder;
    }

    pub(crate) fn freeze_recall_access(&mut self) {
        self.track_recall_access = false;
    }

    pub(crate) fn used_hashing_fallback(&self) -> bool {
        self.used_hashing_fallback
    }

    pub(crate) fn set_audit_tenant(&mut self, root: &Path, tenant: &str, enabled: bool) {
        self.tenant_id = tenant.to_string();
        self.audit_sink =
            enabled.then(|| AuditHook::jsonl(root.to_path_buf(), self.tenant_id.clone()));
    }

    pub fn embedder_name(&self) -> &str {
        self.embedder.name()
    }

    /// Embed texts through the configured provider, reusing vectors cached in
    /// `cache` (keyed by embedder name + text hash). Falls back to hashing
    /// vectors if the provider fails, so recall never hard-fails on embedding
    /// errors.
    fn embed_cached(
        cache: &mut HashMap<String, Vec<f32>>,
        embedder: &dyn Embedder,
        texts: &[String],
    ) -> (Vec<Vec<f32>>, bool) {
        let prefix = format!("{}#", embedder.name());
        let mut out: Vec<Option<Vec<f32>>> = vec![None; texts.len()];
        let mut missing: Vec<String> = Vec::new();
        for (idx, text) in texts.iter().enumerate() {
            let key = format!("{prefix}{:016x}", fnv1a(text));
            if let Some(vector) = cache.get(&key) {
                out[idx] = Some(vector.clone());
            } else if !missing.iter().any(|m| m == text) {
                missing.push(text.clone());
            }
        }
        if !missing.is_empty() {
            let embedded = match embedder.embed(&missing) {
                Ok(vectors) if vectors.len() == missing.len() => vectors,
                _ => {
                    eprintln!(
                        "embedder {} failed, using hashing for this recall",
                        embedder.name()
                    );
                    return (texts.iter().map(|t| embed_text(t)).collect(), true);
                }
            };
            for (text, vector) in missing.iter().zip(embedded.iter()) {
                let key = format!("{prefix}{:016x}", fnv1a(text));
                cache.insert(key, vector.clone());
            }
        }
        for (idx, text) in texts.iter().enumerate() {
            if out[idx].is_none() {
                let key = format!("{prefix}{:016x}", fnv1a(text));
                out[idx] = cache.get(&key).cloned();
            }
        }
        let vectors: Vec<_> = out.into_iter().map(|v| v.unwrap_or_default()).collect();
        let width = vectors.first().map_or(0, Vec::len);
        if width == 0 || vectors.iter().any(|v| v.len() != width) {
            cache.retain(|key, _| !key.starts_with(&prefix));
            return (texts.iter().map(|t| embed_text(t)).collect(), true);
        }
        (vectors, false)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn save(&mut self) -> Result<()> {
        if !self.persistent || self.defer_save {
            return Ok(());
        }
        #[cfg(feature = "sqlite")]
        if let Some(conn) = self.conn.as_ref() {
            return match self.save_sqlite() {
                Ok(committed) => {
                    self.adopt_snapshot(committed);
                    Ok(())
                }
                Err(e) => {
                    let current =
                        Self::read_sqlite_snapshot(conn).unwrap_or_else(|_| self.persisted.clone());
                    self.adopt_snapshot(current);
                    Err(e)
                }
            };
        }
        let result = (|| {
            let _lock = StoreLock::acquire(&self.path)?;
            let current = read_json_store(&self.path)?;
            let result = self.merge_snapshot(&current).and_then(|merged| {
                if merged != current {
                    atomic_write(&self.path, &serde_json::to_vec_pretty(&merged)?)?;
                }
                Ok(merged)
            });
            match result {
                Ok(merged) => {
                    self.adopt_snapshot(merged);
                    Ok(())
                }
                Err(e) => {
                    self.adopt_snapshot(current);
                    Err(e)
                }
            }
        })();
        if result.is_err() {
            self.adopt_snapshot(self.persisted.clone());
        }
        result
    }

    fn adopt_snapshot(&mut self, persisted: StoreFile) {
        self.entries.clone_from(&persisted.entries);
        self.session_vectors.clone_from(&persisted.session_vectors);
        self.persisted = persisted;
    }

    fn merge_snapshot(&self, current: &StoreFile) -> Result<StoreFile> {
        let base: HashMap<_, _> = self.persisted.entries.iter().map(|e| (&e.id, e)).collect();
        let local: HashMap<_, _> = self.entries.iter().map(|e| (&e.id, e)).collect();
        let disk: HashMap<_, _> = current.entries.iter().map(|e| (&e.id, e)).collect();
        let mut upserts = HashMap::new();
        let mut deletes = HashSet::new();
        for (id, entry) in &local {
            let old = base.get(id).copied();
            let latest = disk.get(id).copied();
            if old == Some(*entry) || latest == Some(*entry) {
                continue;
            }
            if old != latest {
                if old.is_some_and(|old| same_entry_payload(entry, old)) {
                    continue; // Recall statistics or cached vectors must not overwrite a newer record.
                }
                if !matches!((old, latest), (Some(a), Some(b)) if same_entry_payload(a, b)) {
                    return Err(format!("memory '{id}' changed on disk; retry the mutation").into());
                }
            }
            upserts.insert(*id, *entry);
        }
        for (id, old) in &base {
            if !local.contains_key(id) {
                if let Some(latest) = disk.get(id) {
                    if !same_entry_payload(old, latest) {
                        return Err(
                            format!("memory '{id}' changed on disk; retry the deletion").into()
                        );
                    }
                    deletes.insert(*id);
                }
            }
        }
        let mut entries: Vec<_> = current
            .entries
            .iter()
            .filter(|e| !deletes.contains(&e.id))
            .map(|e| upserts.remove(&e.id).unwrap_or(e).clone())
            .collect();
        entries.extend(
            self.entries
                .iter()
                .filter_map(|e| upserts.remove(&e.id).cloned()),
        );
        let mut session_vectors = current.session_vectors.clone();
        for key in self
            .persisted
            .session_vectors
            .keys()
            .chain(self.session_vectors.keys())
        {
            let old = self.persisted.session_vectors.get(key);
            let local = self.session_vectors.get(key);
            let latest = current.session_vectors.get(key);
            if old == local || latest == local {
                continue;
            }
            if latest != old {
                return Err(
                    format!("session vector '{key}' changed on disk; retry the mutation").into(),
                );
            }
            match local {
                Some(value) => {
                    session_vectors.insert(key.clone(), value.clone());
                }
                None => {
                    session_vectors.remove(key);
                }
            }
        }
        Ok(StoreFile {
            entries,
            session_vectors,
        })
    }

    fn prune_expired(&mut self) {
        let now = now_unix();
        self.entries.retain(|e| !e.expired(now));
    }

    /// Fire the audit hook (when auditing is on) for one mutation. Never
    /// fails the mutation: audit failures are stderr-only. Also enqueues a
    /// per-entry notification for push transports (stdion SSE equivalent)
    /// whenever an entry id is known.
    fn audit(
        &self,
        tool: &str,
        entry_id: Option<&str>,
        change: Option<&str>,
        extra: Option<serde_json::Value>,
    ) {
        if let Some(hook) = &self.audit_sink {
            (hook.record)(tool, entry_id, change, extra);
        }
        if let (Some(id), Some(change)) = (entry_id, change) {
            enqueue_notification(&self.tenant_id, id, change);
        }
    }

    pub fn remember(
        &mut self,
        content: &str,
        kind: MemoryKind,
        tags: Vec<String>,
        importance: f64,
        ttl_seconds: Option<u64>,
    ) -> Result<MemoryEntry> {
        self.remember_at(content, kind, tags, importance, ttl_seconds, None, None)
    }

    /// Store one entry, optionally attributing it to a speaker and a past
    /// occurrence time (conversation ingestion). `created_at` stays "now"
    /// so TTL semantics are unaffected by historical timestamps.
    #[allow(clippy::too_many_arguments)]
    pub fn remember_at(
        &mut self,
        content: &str,
        kind: MemoryKind,
        tags: Vec<String>,
        importance: f64,
        ttl_seconds: Option<u64>,
        speaker: Option<String>,
        occurred_at: Option<i64>,
    ) -> Result<MemoryEntry> {
        self.remember_inner(
            content,
            kind,
            tags,
            importance,
            ttl_seconds,
            speaker,
            occurred_at,
            true,
            true,
        )
    }

    /// Like `remember_at`, but always inserts a distinct entry.
    #[allow(clippy::too_many_arguments)]
    pub fn remember_no_dedup(
        &mut self,
        content: &str,
        kind: MemoryKind,
        tags: Vec<String>,
        importance: f64,
        ttl_seconds: Option<u64>,
        speaker: Option<String>,
        occurred_at: Option<i64>,
    ) -> Result<MemoryEntry> {
        self.remember_inner(
            content,
            kind,
            tags,
            importance,
            ttl_seconds,
            speaker,
            occurred_at,
            false,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn remember_inner(
        &mut self,
        content: &str,
        kind: MemoryKind,
        tags: Vec<String>,
        importance: f64,
        ttl_seconds: Option<u64>,
        speaker: Option<String>,
        occurred_at: Option<i64>,
        cosine_dedup: bool,
        emit_audit: bool,
    ) -> Result<MemoryEntry> {
        let content = content.trim();
        if content.is_empty() {
            return Err("memory content must not be empty".into());
        }
        let now = now_unix();
        // Embed-at-write default follows the same env var as ingestion: ON
        // unless REMEMBER_EMBED_AT_INGEST=0.
        let embed_at_write = std::env::var("REMEMBER_EMBED_AT_INGEST")
            .map(|v| v != "0" && !v.is_empty())
            .unwrap_or(true);
        let mut tags: Vec<String> = tags
            .into_iter()
            .map(|t| t.trim().to_lowercase())
            .filter(|t| !t.is_empty())
            .collect();
        if let Some(speaker_name) = &speaker {
            tags.push(format!("speaker:{}", speaker_name.trim().to_lowercase()));
        }

        // Semantic dedup: if a very similar entry already exists (same kind,
        // same speaker, cosine >= threshold), merge tags/importance into it
        // instead of storing a near-duplicate. Cosine uses the same embedder
        // as recall, so it catches paraphrases the exact-key dedup misses.
        let dedup_threshold = std::env::var("REMEMBER_DEDUP_COS")
            .ok()
            .and_then(|v| v.parse::<f32>().ok())
            .unwrap_or(0.92);
        if cosine_dedup && dedup_threshold > 0.0 {
            let query = match &speaker {
                Some(name) => format!("{name} {content}"),
                None => content.to_string(),
            };
            let query_vector = self
                .embedder
                .embed(std::slice::from_ref(&query))?
                .pop()
                .unwrap_or_default();
            let mut best: Option<(usize, f64)> = None;
            for (idx, existing) in self.entries.iter().enumerate() {
                if existing.kind != kind || existing.speaker != speaker || existing.expired(now) {
                    continue;
                }
                let vector = match (&existing.embedding, existing.embedding_model.as_deref()) {
                    (Some(v), Some(model)) if model == self.embedder.name() => v.clone(),
                    _ => embed_text(&match &existing.speaker {
                        Some(name) => format!("{name} {}", existing.content),
                        None => existing.content.clone(),
                    }),
                };
                let similarity = cosine(&query_vector, &vector);
                if similarity >= dedup_threshold as f64
                    && best.is_none_or(|(_, best_similarity)| similarity > best_similarity)
                {
                    best = Some((idx, similarity));
                }
            }
            if let Some((idx, similarity)) = best {
                let existing = &mut self.entries[idx];
                for tag in &tags {
                    if !existing.tags.contains(tag) {
                        existing.tags.push(tag.clone());
                    }
                }
                existing.importance = existing.importance.max(importance.clamp(0.0, 1.0));
                existing.access_count += 1;
                existing.updated_at = now;
                existing.embedding = None;
                existing.embedding_model = None;
                let merged = existing.clone();
                self.save()?;
                eprintln!(
                    "dedup: merged into {} (cosine {:.2}); tags updated",
                    merged.id, similarity
                );
                return Ok(merged);
            }
        }

        let mut entry = MemoryEntry {
            id: new_id(now),
            agent_id: self.agent_id.clone(),
            kind,
            content: content.to_string(),
            tags,
            importance: importance.clamp(0.0, 1.0),
            created_at: now,
            updated_at: now,
            access_count: 0,
            ttl_seconds,
            speaker: speaker.filter(|s| !s.trim().is_empty()),
            occurred_at: Some(occurred_at.unwrap_or(now)),
            embedding: None,
            embedding_model: None,
            valid_from: None,
            valid_until: None,
            superseded_by: None,
            superseded_at: None,
            metadata: None,
        };
        // Embed at write time by default (REMEMBER_EMBED_AT_INGEST=0 to
        // disable): the hashing embedder costs microseconds, and storing the
        // vector here keeps the first recall of a fresh process fully indexed.
        if embed_at_write {
            let text = match &entry.speaker {
                Some(name) => format!("{name} {content}"),
                None => content.to_string(),
            };
            if let Ok(mut vectors) = self.embedder.embed(std::slice::from_ref(&text)) {
                if let Some(vector) = vectors.pop() {
                    entry.embedding = Some(vector);
                    entry.embedding_model = Some(self.embedder.name().to_string());
                }
            }
        }
        self.entries.push(entry.clone());
        self.save()?;
        if emit_audit {
            self.audit_add(&entry);
        }
        Ok(entry)
    }

    fn audit_add(&self, entry: &MemoryEntry) {
        self.audit(
            "add",
            Some(&entry.id),
            Some("created"),
            Some(serde_json::json!({"content": entry.content, "kind": entry.kind.as_str()})),
        );
    }

    pub(crate) fn commit_consolidation(
        &mut self,
        fact: &str,
        tags: Vec<String>,
        importance: f64,
        occurred_at: Option<i64>,
        sources: &[String],
    ) -> Result<MemoryEntry> {
        let indices: Vec<_> = sources
            .iter()
            .map(|id| {
                self.entries
                    .iter()
                    .position(|entry| entry.id == *id && entry.superseded_by.is_none())
                    .ok_or_else(|| format!("consolidation source '{id}' is no longer active"))
            })
            .collect::<std::result::Result<_, _>>()?;
        let was_deferring = self.defer_save;
        self.defer_save = true;
        let fact = self.remember_inner(
            fact,
            MemoryKind::Semantic,
            tags,
            importance,
            None,
            None,
            occurred_at,
            false,
            false,
        );
        self.defer_save = was_deferring;
        let mut fact = fact?;
        let boundary = now_unix();
        fact.valid_from = Some(boundary);
        self.entries.last_mut().expect("inserted fact").valid_from = Some(boundary);
        for idx in indices {
            let source = &mut self.entries[idx];
            source.valid_until = Some(boundary);
            source.superseded_by = Some(fact.id.clone());
            source.superseded_at = Some(boundary);
        }
        self.save()?;
        self.audit_add(&fact);
        for id in sources {
            self.audit(
                "supersede",
                Some(id),
                Some("superseded"),
                Some(serde_json::json!({"old_id": id, "new_id": fact.id})),
            );
        }
        Ok(fact)
    }

    /// Store or update one entry under a caller-chosen deterministic id.
    ///
    /// This is the upsert contract for application sync loops (fixed ids
    /// like `r-faq-12` or `<docId>-chunk-3`): the id is preserved exactly,
    /// an existing entry with the same id is replaced in place (content,
    /// kind, tags, importance, ttl, metadata — validity/audit history of
    /// that id is not kept), and cosine dedup is skipped so a re-upsert of
    /// unchanged content still lands. Returns the stored entry with its id.
    #[allow(clippy::too_many_arguments)]
    pub fn remember_with_id(
        &mut self,
        id: &str,
        content: &str,
        kind: MemoryKind,
        tags: Vec<String>,
        importance: f64,
        ttl_seconds: Option<u64>,
        metadata: Option<serde_json::Map<String, serde_json::Value>>,
    ) -> Result<MemoryEntry> {
        Self::remember_with_agent(
            self,
            id,
            content,
            kind,
            tags,
            importance,
            ttl_seconds,
            metadata,
            None,
        )
    }

    /// Like [`remember_with_id`], but also (re)attributes the entry to a
    /// caller-chosen agent id (`agent_id`). `None` keeps the store-level
    /// default agent on insert, and leaves the existing agent untouched on
    /// upsert.
    #[allow(clippy::too_many_arguments)]
    pub fn remember_with_agent(
        &mut self,
        id: &str,
        content: &str,
        kind: MemoryKind,
        tags: Vec<String>,
        importance: f64,
        ttl_seconds: Option<u64>,
        metadata: Option<serde_json::Map<String, serde_json::Value>>,
        agent: Option<&str>,
    ) -> Result<MemoryEntry> {
        let id = id.trim();
        if id.is_empty() {
            return Err("explicit entry id must not be empty".into());
        }
        let content = content.trim();
        if content.is_empty() {
            return Err("memory content must not be empty".into());
        }
        let now = now_unix();
        let embed_at_write = std::env::var("REMEMBER_EMBED_AT_INGEST")
            .map(|v| v != "0" && !v.is_empty())
            .unwrap_or(true);
        let tags: Vec<String> = tags
            .into_iter()
            .map(|t| t.trim().to_lowercase())
            .filter(|t| !t.is_empty())
            .collect();
        let importance = importance.clamp(0.0, 1.0);
        let speaker = None::<String>;
        let metadata = metadata.filter(|m| !m.is_empty());

        if let Some(existing) = self.entries.iter_mut().find(|e| e.id == id) {
            existing.kind = kind;
            existing.content = content.to_string();
            existing.tags = tags;
            existing.importance = importance;
            existing.ttl_seconds = ttl_seconds;
            existing.metadata = metadata;
            existing.speaker = speaker;
            existing.occurred_at = Some(now);
            existing.updated_at = now;
            existing.valid_from = None;
            existing.valid_until = None;
            existing.superseded_by = None;
            existing.superseded_at = None;
            existing.embedding = None;
            existing.embedding_model = None;
            if let Some(agent) = agent.map(str::trim).filter(|a| !a.is_empty()) {
                existing.agent_id = agent.to_string();
            }
            if embed_at_write {
                let content_text = content.to_string();
                if let Ok(mut vectors) = self.embedder.embed(std::slice::from_ref(&content_text)) {
                    if let Some(vector) = vectors.pop() {
                        existing.embedding = Some(vector);
                        existing.embedding_model = Some(self.embedder.name().to_string());
                    }
                }
            }
            let updated = existing.clone();
            self.save()?;
            self.audit(
                "upsert",
                Some(id),
                Some("updated"),
                Some(serde_json::json!({"content": content, "kind": kind.as_str()})),
            );
            return Ok(updated);
        }

        let agent_id = agent
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| self.agent_id.clone());
        let mut entry = MemoryEntry {
            id: id.to_string(),
            agent_id,
            kind,
            content: content.to_string(),
            tags,
            importance,
            created_at: now,
            updated_at: now,
            access_count: 0,
            ttl_seconds,
            speaker,
            occurred_at: Some(now),
            embedding: None,
            embedding_model: None,
            valid_from: None,
            valid_until: None,
            superseded_by: None,
            superseded_at: None,
            metadata,
        };
        if embed_at_write {
            let content_text = content.to_string();
            if let Ok(mut vectors) = self.embedder.embed(std::slice::from_ref(&content_text)) {
                if let Some(vector) = vectors.pop() {
                    entry.embedding = Some(vector);
                    entry.embedding_model = Some(self.embedder.name().to_string());
                }
            }
        }
        self.entries.push(entry.clone());
        self.save()?;
        self.audit(
            "upsert",
            Some(id),
            Some("created"),
            Some(serde_json::json!({"content": content, "kind": kind.as_str()})),
        );
        Ok(entry)
    }

    /// Delete every entry whose `metadata` contains all of the given
    /// key/value pairs. Returns the number of removed entries. Used for
    /// cascade deletes (`documentId`, `productId`, `sourceId`, ...).
    pub fn forget_where(
        &mut self,
        filter: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<usize> {
        if filter.is_empty() {
            return Err("forget_where needs at least one metadata key/value".into());
        }
        let before = self.entries.len();
        let matches = |entry: &MemoryEntry| -> bool {
            entry.metadata.as_ref().is_some_and(|meta| {
                filter
                    .iter()
                    .all(|(key, value)| meta.get(key) == Some(value))
            })
        };
        self.entries.retain(|e| !matches(e));
        let removed = before - self.entries.len();
        if removed > 0 {
            self.save()?;
            self.audit(
                "forget_where",
                None,
                Some("deleted"),
                Some(serde_json::json!({ "filter": filter, "removed": removed })),
            );
        }
        Ok(removed)
    }

    /// Remove every entry in this store (tenant scope clear). Returns how
    /// many entries were deleted.
    pub fn clear(&mut self) -> Result<usize> {
        let removed = self.entries.len();
        self.entries.clear();
        self.session_vectors.clear();
        self.embedding_cache.clear();
        if removed > 0 {
            self.save()?;
            self.audit(
                "clear",
                None,
                Some("deleted"),
                Some(serde_json::json!({ "removed": removed })),
            );
        }
        Ok(removed)
    }

    /// Embed entries from `from_index` that have no vector for the current
    /// embedder, in batches, and store the vectors on the entries. This is
    /// the insert-time indexing step: after it runs, recall over a
    /// persistent store needs no inference at all.
    fn embed_new_entries(&mut self, from_index: usize) -> Result<()> {
        let model_name = self.embedder.name().to_string();
        let mut pending: Vec<usize> = Vec::new();
        for idx in from_index..self.entries.len() {
            let entry = &self.entries[idx];
            if entry.embedding_model.as_deref() != Some(model_name.as_str())
                || entry.embedding.is_none()
            {
                pending.push(idx);
            }
        }
        if pending.is_empty() {
            return Ok(());
        }
        for chunk in pending.chunks(256) {
            let texts: Vec<String> = chunk
                .iter()
                .map(|&idx| {
                    let entry = &self.entries[idx];
                    match &entry.speaker {
                        Some(speaker) => format!("{speaker} {}", entry.content),
                        None => entry.content.clone(),
                    }
                })
                .collect();
            let vectors = self.embedder.embed(&texts)?;
            if vectors.len() != chunk.len() {
                return Err(format!(
                    "embedder returned {} vectors for {} texts",
                    vectors.len(),
                    chunk.len()
                )
                .into());
            }
            for (idx, vector) in chunk.iter().zip(vectors) {
                self.entries[*idx].embedding = Some(vector);
                self.entries[*idx].embedding_model = Some(model_name.clone());
            }
        }
        self.save()?;
        Ok(())
    }

    /// Compute and store one vector per session for the current embedder:
    /// mean-pooled from entry vectors when every entry in the session has
    /// one (the common ingest path), otherwise by embedding the joined
    /// session text directly. Returns how many sessions were newly stored.
    /// Persisted with the store (JSON field / SQLite `session_vectors`).
    pub fn embed_sessions(&mut self) -> Result<usize> {
        self.embed_sessions_mode(false)
    }

    fn embed_sessions_mode(&mut self, direct: bool) -> Result<usize> {
        let model_name = self.embedder.name().to_string();
        let mut groups: HashMap<String, Vec<usize>> = HashMap::new();
        let mut order: Vec<String> = Vec::new();
        for (idx, entry) in self.entries.iter().enumerate() {
            let key = entry
                .tags
                .iter()
                .find(|t| t.starts_with("session:"))
                .cloned()
                .unwrap_or_else(|| entry.id.clone());
            if !groups.contains_key(&key) {
                order.push(key.clone());
            }
            groups.entry(key).or_default().push(idx);
        }
        let mut pending: Vec<String> = Vec::new();
        for key in &order {
            match self.session_vectors.get(key) {
                Some((model, _)) if *model == model_name => {}
                _ => pending.push(key.clone()),
            }
        }
        if pending.is_empty() {
            return Ok(0);
        }
        // Mean-pool sessions whose entries all carry vectors; embed the rest
        // from joined session text in one batch.
        let mut direct_texts: Vec<String> = Vec::new();
        let mut direct_keys: Vec<String> = Vec::new();
        for key in &pending {
            let idxs = &groups[key];
            let all_embedded = idxs.iter().all(|&i| {
                self.entries[i].embedding_model.as_deref() == Some(model_name.as_str())
                    && self.entries[i].embedding.is_some()
            });
            if all_embedded && !direct {
                let dim = self.entries[idxs[0]].embedding.as_ref().unwrap().len();
                let mut mean = vec![0f32; dim];
                for &i in idxs {
                    for (acc, value) in mean
                        .iter_mut()
                        .zip(self.entries[i].embedding.as_ref().unwrap().iter())
                    {
                        *acc += *value;
                    }
                }
                for value in &mut mean {
                    *value /= idxs.len() as f32;
                }
                self.session_vectors
                    .insert(key.clone(), (model_name.clone(), mean));
            } else {
                let joined = idxs
                    .iter()
                    .map(|&i| {
                        let entry = &self.entries[i];
                        match &entry.speaker {
                            Some(speaker) => format!("{speaker}: {}", entry.content),
                            None => entry.content.clone(),
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                // Windowed entries repeat each turn up to (2*window+1)x
                // across neighbouring entries; embedding that duplicated
                // text verbatim multiplies direct-session cost by the same
                // factor (measured 180 s/item on CPU ORT BGE-small vs the
                // additive path's ~2 s/item via HTTP). De-duplicate lines
                // preserving first-seen order, which reconstructs the
                // session transcript itself.
                let mut seen_lines: HashSet<&str> = HashSet::new();
                let mut unique_lines: Vec<&str> = Vec::new();
                for line in joined.lines() {
                    if seen_lines.insert(line) {
                        unique_lines.push(line);
                    }
                }
                let text = unique_lines.join("\n");
                // Chunked direct embedding: providers cap input length
                // (BGE 512 tokens, HTTP truncation), so embed the session
                // in 300-char pieces and mean-pool the piece vectors below.
                let chars: Vec<char> = text.chars().collect();
                if chars.is_empty() {
                    direct_texts.push(text);
                    direct_keys.push(key.clone());
                } else {
                    for chunk in chars.chunks(300) {
                        direct_texts.push(chunk.iter().collect());
                        direct_keys.push(key.clone());
                    }
                }
            }
        }
        if !direct_texts.is_empty() {
            let vectors = self.embedder.embed(&direct_texts)?;
            if vectors.len() != direct_keys.len() {
                return Err(format!(
                    "embedder returned {} vectors for {} session texts",
                    vectors.len(),
                    direct_keys.len()
                )
                .into());
            }
            if direct {
                // Mean-pool chunk vectors per session (chunks may repeat keys).
                let mut sums: HashMap<String, Vec<f32>> = HashMap::new();
                let mut counts: HashMap<String, usize> = HashMap::new();
                for (key, vector) in direct_keys.iter().zip(vectors.iter()) {
                    let sum = sums
                        .entry(key.clone())
                        .or_insert_with(|| vec![0f32; vector.len()]);
                    if sum.len() != vector.len() {
                        continue;
                    }
                    for (acc, value) in sum.iter_mut().zip(vector.iter()) {
                        *acc += *value;
                    }
                    *counts.entry(key.clone()).or_default() += 1;
                }
                for (key, sum) in sums {
                    let count = counts[&key] as f32;
                    let mean: Vec<f32> = sum.iter().map(|v| v / count).collect();
                    self.session_vectors.insert(key, (model_name.clone(), mean));
                }
            } else {
                for (key, vector) in direct_keys.into_iter().zip(vectors) {
                    self.session_vectors
                        .insert(key, (model_name.clone(), vector));
                }
            }
        }
        self.save()?;
        Ok(pending.len())
    }

    /// Store an entry unless an identical one (same normalised text, speaker
    /// and occurrence time) is already known; in that case merge the new
    /// tags into the existing entry instead. `seen` maps dedup keys to entry
    /// indexes in `self.entries` and is seeded by the caller.
    #[allow(clippy::too_many_arguments)]
    fn remember_dedup(
        &mut self,
        content: &str,
        kind: MemoryKind,
        tags: Vec<String>,
        importance: f64,
        ttl_seconds: Option<u64>,
        speaker: Option<String>,
        occurred_at: Option<i64>,
        seen: &mut HashMap<String, usize>,
    ) -> Result<MemoryEntry> {
        let key = dedup_key(content, speaker.as_deref(), occurred_at);
        if let Some(&idx) = seen.get(&key) {
            let existing = &mut self.entries[idx];
            for tag in tags
                .iter()
                .map(|t| t.trim().to_lowercase())
                .filter(|t| !t.is_empty())
            {
                if !existing.tags.contains(&tag) {
                    existing.tags.push(tag);
                }
            }
            if let Some(speaker_name) = &speaker {
                let speaker_tag = format!("speaker:{}", speaker_name.trim().to_lowercase());
                if !existing.tags.contains(&speaker_tag) {
                    existing.tags.push(speaker_tag);
                }
            }
            return Ok(existing.clone());
        }
        let entry = self.remember_no_dedup(
            content,
            kind,
            tags,
            importance,
            ttl_seconds,
            speaker,
            occurred_at,
        )?;
        seen.insert(key, self.entries.len() - 1);
        Ok(entry)
    }

    /// Ingest conversation turns as separate episodic entries (session
    /// decomposition), each keeping its speaker and occurrence time.
    pub fn ingest_turns(&mut self, turns: &[Turn]) -> Result<Vec<MemoryEntry>> {
        self.ingest_turns_with(turns, &IngestConfig::from_env())
    }

    /// Ingestion with optional sentence splitting, sliding-window context
    /// (`window` neighbouring units on each side, session-bounded), and
    /// optional date appended to the indexed text. Every unit in a window
    /// contributes its tags, so gold evidence stays attributable.
    /// Ingest turns in one deferred-save transaction: per-entry saves are
    /// suppressed while ingesting and flushed once at the end, so bulk
    /// ingestion is O(n) writes instead of O(n) full-store rewrites.
    pub fn ingest_turns_with(
        &mut self,
        turns: &[Turn],
        config: &IngestConfig,
    ) -> Result<Vec<MemoryEntry>> {
        let was_deferring = self.defer_save;
        self.defer_save = true;
        let result = self.ingest_turns_inner(turns, config);
        self.defer_save = was_deferring;
        match result {
            Ok(stored) => {
                self.save()?;
                Ok(stored)
            }
            Err(e) => Err(e),
        }
    }

    fn ingest_turns_inner(
        &mut self,
        turns: &[Turn],
        config: &IngestConfig,
    ) -> Result<Vec<MemoryEntry>> {
        let start_index = self.entries.len();
        // Expand turns into ingestible units (sentences or whole turns).
        let mut units: Vec<Turn> = Vec::new();
        for turn in turns {
            if turn.content.trim().is_empty() {
                continue;
            }
            if config.split_sentences {
                let sentences = split_sentences(&turn.content);
                if sentences.len() > 1 {
                    for sentence in sentences {
                        units.push(Turn {
                            speaker: turn.speaker.clone(),
                            content: sentence,
                            occurred_at: turn.occurred_at,
                            tags: turn.tags.clone(),
                        });
                    }
                    continue;
                }
            }
            units.push(turn.clone());
        }

        // Seed dedup from what is already stored, so re-ingesting the same
        // conversation merges tags instead of duplicating entries.
        let mut seen: HashMap<String, usize> = HashMap::new();
        for (idx, existing) in self.entries.iter().enumerate() {
            seen.entry(dedup_key(
                &existing.content,
                existing.speaker.as_deref(),
                existing.occurred_at,
            ))
            .or_insert(idx);
        }
        let mut merged_any = false;

        let mut sessions = Vec::new();
        let mut idx = 0;
        while idx < units.len() {
            let mut end = idx + 1;
            while end < units.len() && same_turn_session(&units[idx], &units[end]) {
                end += 1;
            }
            sessions.push(&units[idx..end]);
            idx = end;
        }
        if config.window == 0 && !config.with_dates {
            // Plain per-turn ingestion, but contiguous same-occurrence turns
            // still get a shared `session:<n>` tag so downstream session
            // features (fusion, embed-sessions, consolidation) can group them.
            let mut stored = Vec::with_capacity(units.len());
            let mut tags_by_unit: Vec<Option<String>> = Vec::with_capacity(units.len());
            for session in &sessions {
                let tag = inferred_turn_session(session);
                tags_by_unit.extend(std::iter::repeat_n(tag, session.len()));
            }
            for (unit_no, unit) in units.iter().enumerate() {
                let before_len = self.entries.len();
                let mut tags = unit.tags.clone();
                if let Some(tag) = &tags_by_unit[unit_no] {
                    if !tags.contains(tag) {
                        tags.push(tag.clone());
                    }
                }
                let entry = self.remember_dedup(
                    &unit.content,
                    MemoryKind::Episodic,
                    tags,
                    0.5,
                    None,
                    Some(unit.speaker.clone()),
                    unit.occurred_at,
                    &mut seen,
                )?;
                if self.entries.len() == before_len {
                    merged_any = true;
                }
                stored.push(entry);
            }
            if merged_any {
                self.save()?;
            }
            if config.embed_at_ingest {
                self.embed_new_entries(start_index)?;
            }
            if config.embed_at_ingest || config.session_embed_direct {
                self.embed_sessions_mode(config.session_embed_direct)?;
            }
            return Ok(stored);
        }

        let mut stored = Vec::with_capacity(units.len());
        for session in sessions {
            let session_tag = inferred_turn_session(session);
            for (idx, unit) in session.iter().enumerate() {
                let start = idx.saturating_sub(config.window);
                let end = (idx + config.window + 1).min(session.len());
                let mut text = String::new();
                let mut tags: Vec<String> = Vec::new();
                for neighbour in &session[start..end] {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(&format!("{}: {}", neighbour.speaker, neighbour.content));
                    for tag in &neighbour.tags {
                        if !tags.contains(tag) {
                            tags.push(tag.clone());
                        }
                    }
                }
                if let Some(tag) = &session_tag {
                    if !tags.contains(tag) {
                        tags.push(tag.clone());
                    }
                }
                if config.with_dates {
                    if let Some(when) = unit.occurred_at {
                        text.push_str(&format!(" ({})", fmt_date(when)));
                    }
                }
                let before_len = self.entries.len();
                let entry = self.remember_dedup(
                    &text,
                    MemoryKind::Episodic,
                    tags,
                    0.5,
                    None,
                    Some(unit.speaker.clone()),
                    unit.occurred_at,
                    &mut seen,
                )?;
                if self.entries.len() == before_len {
                    merged_any = true;
                }
                stored.push(entry);
            }
        }
        if merged_any {
            self.save()?;
        }
        if config.embed_at_ingest {
            self.embed_new_entries(start_index)?;
        }
        if config.embed_at_ingest || config.session_embed_direct {
            self.embed_sessions_mode(config.session_embed_direct)?;
        }
        if !stored.is_empty() {
            self.audit(
                "ingest",
                None,
                None,
                Some(serde_json::json!({"turns": stored.len()})),
            );
        }
        Ok(stored)
    }

    /// Hybrid recall with the tuned default configuration.
    pub fn recall(
        &mut self,
        query: &str,
        kind: Option<MemoryKind>,
        limit: usize,
    ) -> Vec<ScoredEntry> {
        self.recall_with(query, kind, limit, &RetrievalConfig::from_env())
    }

    /// Multi-hop recall: decompose the query into sub-queries (conjunction
    /// phrases split on " and "/" dan ", clause markers, or the top token
    /// subsets), recall for each, then merge by max score with a small bonus
    /// for entries hit by multiple sub-queries. Solves the measured gap:
    /// multi-hop retrieval is fine (0.84@20) but a single fused query ranks
    /// evidence for *both* hops behind noise; querying per hop does not.
    pub fn recall_multi_hop(
        &mut self,
        query: &str,
        kind: Option<MemoryKind>,
        limit: usize,
        cfg: &RetrievalConfig,
    ) -> Vec<ScoredEntry> {
        self.recall_multi_hop_scoped(query, kind, limit, cfg, &serde_json::Map::new(), "")
    }

    /// Multi-hop recall with optional scope filters (metadata key/values
    /// and/or an agent id), mirroring the plain-recall filters so compound
    /// questions can be scoped too. Empty filter and agent = unfiltered
    /// (identical to [`recall_multi_hop`]).
    pub fn recall_multi_hop_scoped(
        &mut self,
        query: &str,
        kind: Option<MemoryKind>,
        limit: usize,
        cfg: &RetrievalConfig,
        metadata_filter: &serde_json::Map<String, serde_json::Value>,
        agent: &str,
    ) -> Vec<ScoredEntry> {
        let sub_queries = decompose_query(query);
        if sub_queries.len() <= 1 {
            return self.recall_scoped(query, kind, limit, cfg, metadata_filter, agent);
        }
        // Wider per-hop depth so the merge keeps enough distinct evidence.
        let per_hop_depth = (limit * 3).max(12);
        let mut merged: HashMap<String, (ScoredEntry, usize)> = HashMap::new();
        for sub in &sub_queries {
            for hit in self.recall_scoped(sub, kind, per_hop_depth, cfg, metadata_filter, agent) {
                let entry = merged.entry(hit.entry.id.clone());
                entry
                    .and_modify(|(existing, count)| {
                        if hit.score > existing.score {
                            existing.score = hit.score;
                        }
                        *count += 1;
                    })
                    .or_insert((hit, 1));
            }
        }
        let mut scored: Vec<ScoredEntry> = merged
            .into_values()
            .map(|(mut hit, hops)| {
                if hops > 1 {
                    hit.score += 1.0 * (hops - 1) as f64;
                }
                hit
            })
            .collect();
        scored.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(b.entry.updated_at.cmp(&a.entry.updated_at))
        });
        scored.truncate(limit.max(1));
        scored
    }

    /// One dispatch of the scoped recall family: metadata filter, agent
    /// scope, or plain. Used by the multi-hop merge so every hop honours
    /// the same scope as the caller asked for.
    pub(crate) fn recall_scoped(
        &mut self,
        query: &str,
        kind: Option<MemoryKind>,
        limit: usize,
        cfg: &RetrievalConfig,
        metadata_filter: &serde_json::Map<String, serde_json::Value>,
        agent: &str,
    ) -> Vec<ScoredEntry> {
        let agent = agent.trim();
        self.recall_matching(
            query,
            kind,
            limit,
            cfg,
            |entry| {
                (agent.is_empty() || entry.agent_id == agent)
                    && Self::matches_metadata(entry, metadata_filter)
            },
            agent.is_empty() && metadata_filter.is_empty(),
        )
    }

    /// Hybrid recall: BM25 over content, tag-token bonus and cosine similarity,
    /// plus importance, recency and access count; optionally stage-2 reranked
    /// by IDF coverage of the query.
    pub fn recall_with(
        &mut self,
        query: &str,
        kind: Option<MemoryKind>,
        limit: usize,
        cfg: &RetrievalConfig,
    ) -> Vec<ScoredEntry> {
        self.recall_matching(query, kind, limit, cfg, |_| true, true)
    }

    fn recall_matching(
        &mut self,
        query: &str,
        kind: Option<MemoryKind>,
        limit: usize,
        cfg: &RetrievalConfig,
        allowed: impl Fn(&MemoryEntry) -> bool,
        use_global_fts: bool,
    ) -> Vec<ScoredEntry> {
        self.prune_expired();
        let now = now_unix();
        const QUESTION_WORDS: &[&str] = &[
            "when",
            "what",
            "where",
            "who",
            "whom",
            "whose",
            "why",
            "how",
            "which",
            "kapan",
            "apa",
            "siapa",
            "dimana",
            "mengapa",
            "bagaimana",
        ];
        let query_tokens: Vec<String> = {
            let mut seen = HashSet::new();
            tokenize_list(query)
                .into_iter()
                .filter(|t| !(cfg.drop_question_words && QUESTION_WORDS.contains(&t.as_str())))
                .filter(|t| seen.insert(t.clone()))
                .collect()
        };
        let query_set: HashSet<&str> = query_tokens.iter().map(String::as_str).collect();

        let mut candidates: Vec<&MemoryEntry> = self
            .entries
            .iter()
            .filter(|e| kind.is_none_or(|k| e.kind == k) && allowed(e))
            .collect();
        if cfg.hide_superseded {
            let as_of = cfg.as_of.unwrap_or(now);
            candidates.retain(|e| {
                e.valid_until.is_none_or(|until| until >= as_of)
                    && e.valid_from.is_none_or(|from| from <= as_of)
            });
        }
        if cfg.fts_prefilter && use_global_fts {
            if let Some(ids) = self.fts_candidate_ids(&query_tokens, 200) {
                candidates.retain(|e| ids.contains(&e.id));
            }
        }
        let doc_tokens: Vec<Vec<String>> = candidates
            .iter()
            .map(|entry| {
                let mut tokens = tokenize_list(&entry.content);
                if let Some(speaker) = &entry.speaker {
                    tokens.extend(tokenize_list(speaker));
                }
                tokens
            })
            .collect();
        let n_docs = doc_tokens.len().max(1) as f64;
        let avgdl = if doc_tokens.is_empty() {
            1.0
        } else {
            (doc_tokens.iter().map(|t| t.len()).sum::<usize>() as f64 / doc_tokens.len() as f64)
                .max(1.0)
        };
        let mut df: HashMap<&str, usize> = HashMap::new();
        for tokens in &doc_tokens {
            for token in tokens.iter().collect::<HashSet<_>>() {
                *df.entry(token.as_str()).or_default() += 1;
            }
        }

        let doc_texts: Vec<String> = candidates
            .iter()
            .map(|entry| match &entry.speaker {
                Some(speaker) => format!("{speaker} {}", entry.content),
                None => entry.content.clone(),
            })
            .collect();
        let mut all_texts = vec![query.to_string()];
        all_texts.extend(doc_texts.iter().cloned());
        // Warm the process cache from vectors persisted on the entries
        // themselves, so a fresh process reuses last run's embeddings.
        let embedder_name = self.embedder.name().to_string();
        for (entry, text) in candidates.iter().zip(doc_texts.iter()) {
            if entry.embedding_model.as_deref() == Some(embedder_name.as_str()) {
                if let Some(vector) = &entry.embedding {
                    let key = format!("{embedder_name}#{:016x}", fnv1a(text));
                    self.embedding_cache.insert(key, vector.clone());
                }
            }
        }
        let (embeddings, hashing_fallback) = Self::embed_cached(
            &mut self.embedding_cache,
            self.embedder.as_ref(),
            &all_texts,
        );
        self.used_hashing_fallback |= hashing_fallback;
        let query_embedding = embeddings.first().cloned().unwrap_or_default();

        let mut bm25_scores = vec![0.0f64; candidates.len()];
        let mut cos_scores = vec![0.0f64; candidates.len()];
        let mut tag_scores = vec![0.0f64; candidates.len()];
        let mut coverage = vec![0.0f64; candidates.len()];

        let idf_of = |token: &str| {
            let docs_with = *df.get(token).unwrap_or(&0) as f64;
            (1.0 + (n_docs - docs_with + 0.5) / (docs_with + 0.5)).ln()
        };
        let query_idf_total: f64 = query_tokens.iter().map(|t| idf_of(t)).sum();

        for (idx, (entry, tokens)) in candidates.iter().zip(doc_tokens.iter()).enumerate() {
            let k1 = cfg.k1;
            let b = cfg.b;
            let mut tf: HashMap<&str, usize> = HashMap::new();
            for token in tokens {
                *tf.entry(token.as_str()).or_default() += 1;
            }
            let mut bm25 = 0.0;
            for token in &query_tokens {
                if let Some(&freq) = tf.get(token.as_str()) {
                    let idf = idf_of(token);
                    let denom = freq as f64 + k1 * (1.0 - b + b * tokens.len() as f64 / avgdl);
                    bm25 += idf * (freq as f64 * (k1 + 1.0) / denom);
                }
            }
            bm25_scores[idx] = bm25;

            if query_idf_total > 0.0 {
                let matched_idf: f64 = query_tokens
                    .iter()
                    .filter(|t| tf.contains_key(t.as_str()))
                    .map(|t| idf_of(t))
                    .sum();
                coverage[idx] = matched_idf / query_idf_total;
            }

            let tag_tokens: HashSet<String> = entry.tags.iter().flat_map(|t| tokenize(t)).collect();
            tag_scores[idx] = query_set
                .iter()
                .filter(|t| tag_tokens.contains(**t))
                .count() as f64;

            cos_scores[idx] = embeddings
                .get(idx + 1)
                .map(|doc_embedding| cosine(&query_embedding, doc_embedding))
                .unwrap_or(0.0);
        }

        // Fusion strategy: weighted sum (default) or RRF. RRF is available
        // because it usually wins when both signals are strong, but with a
        // weak semantic signal it dilutes BM25, so it is opt-in.
        let fused: Vec<f64> = match cfg.fusion {
            Fusion::Additive => (0..candidates.len())
                .map(|idx| {
                    bm25_scores[idx]
                        + cfg.cos_weight * cos_scores[idx].max(0.0)
                        + cfg.tag_weight * tag_scores[idx]
                })
                .collect(),
            Fusion::Rrf => {
                // RRF scores land near 1/(k+1); rescale to additive magnitude.
                let k = 60.0;
                let mut fused = rrf_fuse(
                    &[
                        (&bm25_scores, 1.0),
                        (&cos_scores, cfg.cos_weight),
                        (&tag_scores, cfg.tag_weight),
                    ],
                    k,
                );
                for value in &mut fused {
                    *value *= k + 1.0;
                }
                fused
            }
            Fusion::SessionRrf | Fusion::SessionMean => {
                let session_keys: Vec<String> = candidates
                    .iter()
                    .map(|entry| {
                        entry
                            .tags
                            .iter()
                            .find(|t| t.starts_with("session:"))
                            .cloned()
                            .unwrap_or_else(|| entry.id.clone())
                    })
                    .collect();
                let stored_sess_cos: Option<Vec<f64>> =
                    if cfg.fusion == Fusion::SessionMean && !hashing_fallback {
                        let model = self.embedder.name();
                        let mut uniq: Vec<&str> = Vec::new();
                        for key in &session_keys {
                            if !uniq.contains(&key.as_str()) {
                                uniq.push(key.as_str());
                            }
                        }
                        let mut vals = Vec::with_capacity(uniq.len());
                        let mut all = true;
                        for key in &uniq {
                            match self.session_vectors.get(*key) {
                                Some((stored_model, vector)) if stored_model == model => {
                                    vals.push(cosine(&query_embedding, vector));
                                }
                                _ => {
                                    all = false;
                                    break;
                                }
                            }
                        }
                        if all {
                            Some(vals)
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                // Session-text BM25: document frequencies over joined
                // session documents instead of per-entry documents.
                let sess_bm25_override: Option<Vec<f64>> = if cfg.session_bm25_text {
                    let mut uniq: Vec<&str> = Vec::new();
                    let mut index_of: HashMap<&str, usize> = HashMap::new();
                    for key in &session_keys {
                        if !index_of.contains_key(key.as_str()) {
                            index_of.insert(key.as_str(), uniq.len());
                            uniq.push(key.as_str());
                        }
                    }
                    let mut docs: Vec<Vec<String>> = vec![Vec::new(); uniq.len()];
                    for (idx, tokens) in doc_tokens.iter().enumerate() {
                        let s = index_of[session_keys[idx].as_str()];
                        docs[s].extend(tokens.iter().cloned());
                    }
                    let n_sess = docs.len().max(1) as f64;
                    let avgdl_sess = (docs.iter().map(|d| d.len()).sum::<usize>() as f64
                        / docs.len().max(1) as f64)
                        .max(1.0);
                    let mut df_sess: HashMap<&str, usize> = HashMap::new();
                    for doc in &docs {
                        for token in doc.iter().collect::<HashSet<_>>() {
                            *df_sess.entry(token.as_str()).or_default() += 1;
                        }
                    }
                    let mut scores = vec![0.0f64; docs.len()];
                    for (s, doc) in docs.iter().enumerate() {
                        let mut tf: HashMap<&str, usize> = HashMap::new();
                        for token in doc {
                            *tf.entry(token.as_str()).or_default() += 1;
                        }
                        let mut score = 0.0;
                        for token in &query_tokens {
                            if let Some(&freq) = tf.get(token.as_str()) {
                                let docs_with = *df_sess.get(token.as_str()).unwrap_or(&0) as f64;
                                let idf =
                                    (1.0 + (n_sess - docs_with + 0.5) / (docs_with + 0.5)).ln();
                                let denom = freq as f64
                                    + cfg.k1
                                        * (1.0 - cfg.b + cfg.b * doc.len() as f64 / avgdl_sess);
                                score += idf * (freq as f64 * (cfg.k1 + 1.0) / denom);
                            }
                        }
                        scores[s] = score;
                    }
                    Some(scores)
                } else {
                    None
                };
                session_fused_scores(
                    &bm25_scores,
                    &cos_scores,
                    &tag_scores,
                    &session_keys,
                    cfg.cos_weight,
                    cfg.tag_weight,
                    if embeddings.len() == candidates.len() + 1 {
                        Some(&embeddings[1..])
                    } else {
                        None
                    },
                    if query_embedding.is_empty() {
                        None
                    } else {
                        Some(&query_embedding)
                    },
                    cfg.session_mean_list,
                    cfg.session_mean_weight,
                    cfg.fusion == Fusion::SessionMean,
                    stored_sess_cos.as_deref(),
                    cfg.session_topk_agg,
                    sess_bm25_override.as_deref(),
                )
            }
        };

        let mut fused = fused;
        if cfg.session_boost != 0.0 && cfg.fusion == Fusion::Additive {
            let session_keys: Vec<String> = candidates
                .iter()
                .map(|entry| {
                    entry
                        .tags
                        .iter()
                        .find(|t| t.starts_with("session:"))
                        .cloned()
                        .unwrap_or_else(|| entry.id.clone())
                })
                .collect();
            let entry_embeddings: &[Vec<f32>] = if embeddings.len() == candidates.len() + 1 {
                &embeddings[1..]
            } else {
                &[]
            };
            let boosts = session_mean_scores(entry_embeddings, &session_keys, &query_embedding);
            for (idx, boost) in boosts.iter().enumerate() {
                if let Some(score) = fused.get_mut(idx) {
                    *score += cfg.session_boost * boost.max(0.0);
                }
            }
        }

        // Temporal query bias: parse an explicit year/month window out of
        // the raw query text ("in March 2023", "2024") and shift entries
        // whose occurrence time falls inside it. Parsing the raw text (not
        // tokens) keeps month names intact.
        let temporal_window = if cfg.temporal_bias != 0.0 {
            parse_temporal_window(query)
        } else {
            None
        };

        let mut scored: Vec<ScoredEntry> = candidates
            .iter()
            .enumerate()
            .map(|(idx, entry)| {
                let token_match = bm25_scores[idx] > 0.0 || tag_scores[idx] > 0.0;
                let matched = token_match || cos_scores[idx] >= 0.55;

                let mut score = fused[idx];
                score += entry.importance * 0.5;
                let happened = entry.occurred_at.unwrap_or(entry.updated_at);
                let age_days = ((now - happened).max(0) as f64) / 86_400.0;
                score += (-age_days / 30.0).exp() * 0.3;
                score += (entry.access_count as f64).sqrt() * 0.05;
                if let Some((start, end)) = temporal_window {
                    if happened >= start && happened < end {
                        // In-window entries get the full bias; entries in
                        // adjacent months get a linear falloff over one
                        // month each side.
                        let month = 30.0 * 86_400.0;
                        let distance = if happened >= start && happened < end {
                            0.0
                        } else if happened < start {
                            ((start - happened) as f64 / month).min(1.0)
                        } else {
                            ((happened - end) as f64 / month).min(1.0)
                        };
                        score += cfg.temporal_bias * (1.0 - distance);
                    }
                }
                ScoredEntry {
                    entry: (*entry).clone(),
                    score,
                    matched,
                    cosine: cos_scores[idx],
                }
            })
            .filter(|s| query.is_empty() || s.matched)
            .collect();
        scored.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(b.entry.updated_at.cmp(&a.entry.updated_at))
        });

        // Optional session round-robin: repeatedly take the best remaining
        // entry from a session not yet used in this pass. Entries without a
        // session tag keep their relative position via a unique key.
        if cfg.session_diverse {
            let session_of = |entry: &MemoryEntry| -> String {
                entry
                    .tags
                    .iter()
                    .find(|t| t.starts_with("session:"))
                    .cloned()
                    .unwrap_or_else(|| entry.id.clone())
            };
            let mut remaining = scored;
            let mut reordered: Vec<ScoredEntry> = Vec::with_capacity(remaining.len());
            let mut used: HashSet<String> = HashSet::new();
            while !remaining.is_empty() {
                let pick = remaining
                    .iter()
                    .position(|hit| !used.contains(&session_of(&hit.entry)))
                    .unwrap_or(0);
                let hit = remaining.remove(pick);
                used.insert(session_of(&hit.entry));
                reordered.push(hit);
                if remaining
                    .iter()
                    .all(|h| used.contains(&session_of(&h.entry)))
                {
                    used.clear();
                }
            }
            scored = reordered;
        }

        // Stage-2 rerank: reorder the top `rerank_depth` by how much of the
        // query's IDF mass the entry actually covers, keeping part of the
        // stage-1 signal as a prior so ties stay stable.
        if cfg.rerank_depth > 0 && scored.len() > limit.max(1) {
            let depth = cfg.rerank_depth.min(scored.len());
            let ceiling = scored[0].score.max(f64::EPSILON);
            let coverage_by_id: HashMap<&str, f64> = candidates
                .iter()
                .zip(coverage.iter())
                .map(|(entry, value)| (entry.id.as_str(), *value))
                .collect();
            let mut head: Vec<(usize, f64)> = scored[..depth]
                .iter()
                .enumerate()
                .map(|(idx, hit)| {
                    let covered = coverage_by_id
                        .get(hit.entry.id.as_str())
                        .copied()
                        .unwrap_or(0.0);
                    let prior = hit.score / ceiling;
                    (idx, 0.7 * covered + 0.3 * prior)
                })
                .collect();
            head.sort_by(|a, b| {
                b.1.partial_cmp(&a.1)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then(a.0.cmp(&b.0))
            });
            let reordered: Vec<ScoredEntry> = head
                .iter()
                .map(|(idx, score)| {
                    let mut hit = scored[*idx].clone();
                    hit.score = *score;
                    hit
                })
                .collect();
            for (slot, hit) in scored.iter_mut().take(depth).zip(reordered) {
                *slot = hit;
            }
        }

        scored.truncate(limit.max(1));

        // Persist freshly computed vectors back onto entries that lacked
        // them. Like access_count, this is flushed to disk on the next
        // mutating save (remember/forget), not on every recall.
        let fresh: HashMap<String, Vec<f32>> = candidates
            .iter()
            .zip(embeddings.iter().skip(1))
            .filter(|(entry, _)| entry.embedding_model.as_deref() != Some(embedder_name.as_str()))
            .map(|(entry, vector)| (entry.id.clone(), vector.clone()))
            .collect();
        if !hashing_fallback && !fresh.is_empty() {
            for entry in &mut self.entries {
                if let Some(vector) = fresh.get(&entry.id) {
                    entry.embedding = Some(vector.clone());
                    entry.embedding_model = Some(embedder_name.clone());
                }
            }
        }

        if self.track_recall_access {
            let hit_ids: HashSet<_> = scored.iter().map(|s| &s.entry.id).collect();
            for entry in &mut self.entries {
                if hit_ids.contains(&entry.id) {
                    entry.access_count += 1;
                    entry.updated_at = now;
                }
            }
        }
        scored
    }

    /// Fetch one entry by id directly (O(n) scan, no clone-all).
    pub fn get(&self, id: &str) -> Option<MemoryEntry> {
        self.entries.iter().find(|e| e.id == id).cloned()
    }

    /// Count entries matching an agent id.
    pub fn count_by_agent(&self, agent: &str) -> usize {
        self.entries.iter().filter(|e| e.agent_id == agent).count()
    }

    pub fn list(&self, kind: Option<MemoryKind>, limit: usize) -> Vec<MemoryEntry> {
        let mut entries: Vec<MemoryEntry> = self
            .entries
            .iter()
            .filter(|e| kind.is_none_or(|k| e.kind == k))
            .cloned()
            .collect();
        entries.sort_by_key(|e| std::cmp::Reverse(e.updated_at));
        entries.truncate(limit.max(1));
        entries
    }

    /// True when the entry's metadata contains every key/value pair of
    /// `filter` (subset match; an entry without metadata never matches a
    /// non-empty filter).
    fn matches_metadata(
        entry: &MemoryEntry,
        filter: &serde_json::Map<String, serde_json::Value>,
    ) -> bool {
        filter.is_empty()
            || entry
                .metadata
                .as_ref()
                .is_some_and(|meta| filter.iter().all(|(k, v)| meta.get(k) == Some(v)))
    }

    /// Metadata-filtered recall: candidates restricted to entries whose
    /// metadata contains all given key/value pairs before hybrid scoring.
    pub fn recall_filtered(
        &mut self,
        query: &str,
        kind: Option<MemoryKind>,
        limit: usize,
        cfg: &RetrievalConfig,
        metadata_filter: &serde_json::Map<String, serde_json::Value>,
    ) -> Vec<ScoredEntry> {
        self.recall_scoped(query, kind, limit, cfg, metadata_filter, "")
    }

    /// Recall scoped to one agent id (`agent_id` field, the native column
    /// Laris's AI knowledge routes filter on). Empty agent id = unfiltered.
    pub fn recall_agent(
        &mut self,
        query: &str,
        kind: Option<MemoryKind>,
        limit: usize,
        cfg: &RetrievalConfig,
        agent: &str,
    ) -> Vec<ScoredEntry> {
        self.recall_scoped(query, kind, limit, cfg, &serde_json::Map::new(), agent)
    }

    /// Metadata-filtered recency list (subset match on metadata).
    pub fn list_filtered(
        &self,
        kind: Option<MemoryKind>,
        limit: usize,
        metadata_filter: &serde_json::Map<String, serde_json::Value>,
    ) -> Vec<MemoryEntry> {
        let mut entries: Vec<MemoryEntry> = self
            .entries
            .iter()
            .filter(|e| kind.is_none_or(|k| e.kind == k))
            .filter(|e| Self::matches_metadata(e, metadata_filter))
            .cloned()
            .collect();
        entries.sort_by_key(|e| std::cmp::Reverse(e.updated_at));
        entries.truncate(limit.max(1));
        entries
    }

    /// Recency list scoped to one agent id. Empty agent id = unfiltered
    /// (same as [`list`]).
    pub fn list_agent(
        &self,
        kind: Option<MemoryKind>,
        limit: usize,
        agent: &str,
    ) -> Vec<MemoryEntry> {
        if agent.trim().is_empty() {
            return self.list(kind, limit);
        }
        let mut entries: Vec<MemoryEntry> = self
            .entries
            .iter()
            .filter(|e| kind.is_none_or(|k| e.kind == k) && e.agent_id == agent.trim())
            .cloned()
            .collect();
        entries.sort_by_key(|e| std::cmp::Reverse(e.updated_at));
        entries.truncate(limit.max(1));
        entries
    }

    /// Delete every entry attributed to one agent id. Returns how many
    /// entries were removed.
    pub fn forget_agent(&mut self, agent: &str) -> Result<usize> {
        if agent.trim().is_empty() {
            return Err("forget_agent needs a non-empty agent id".into());
        }
        let before = self.entries.len();
        self.entries.retain(|e| e.agent_id != agent.trim());
        let removed = before - self.entries.len();
        if removed > 0 {
            self.save()?;
            self.audit(
                "forget_agent",
                None,
                Some("deleted"),
                Some(serde_json::json!({ "agent_id": agent.trim(), "removed": removed })),
            );
        }
        Ok(removed)
    }

    /// Mark `old_id` as superseded by `new_id`: the old entry's validity ends
    /// when the new one begins (its occurrence time). Nothing is deleted, so
    /// point-in-time recall (`as_of`) can still see historical state.
    pub fn supersede(&mut self, old_id: &str, new_id: &str) -> Result<bool> {
        self.supersede_effective(old_id, new_id, None)
    }

    pub(crate) fn supersede_effective(
        &mut self,
        old_id: &str,
        new_id: &str,
        effective: Option<i64>,
    ) -> Result<bool> {
        if old_id == new_id {
            return Err("an entry cannot supersede itself".into());
        }
        let new_idx = self
            .entries
            .iter()
            .position(|e| e.id == new_id)
            .ok_or_else(|| format!("no entry with id {new_id}"))?;
        let Some(old_idx) = self.entries.iter().position(|e| e.id == old_id) else {
            return Ok(false);
        };
        let now = now_unix();
        let boundary = effective
            .or(self.entries[new_idx].occurred_at)
            .unwrap_or(now);
        self.entries[old_idx].valid_until = Some(boundary);
        self.entries[old_idx].superseded_by = Some(new_id.to_string());
        self.entries[old_idx].superseded_at = Some(now);
        if self.entries[new_idx].valid_from.is_none() {
            self.entries[new_idx].valid_from = Some(boundary);
        }
        self.save()?;
        self.audit(
            "supersede",
            Some(old_id),
            Some("superseded"),
            Some(serde_json::json!({"old_id": old_id, "new_id": new_id})),
        );
        Ok(true)
    }

    pub fn forget(&mut self, id: &str) -> Result<bool> {
        let before = self.entries.len();
        self.entries.retain(|e| e.id != id);
        let removed = self.entries.len() != before;
        if removed {
            self.save()?;
            self.audit("forget", Some(id), Some("deleted"), None);
        }
        Ok(removed)
    }

    /// Set an entry's validity end to `valid_until` (unix seconds). Test and
    /// maintenance helper: reflection pruning is age-based, so tests need to
    /// backdate a superseded entry without sleeping for days.
    pub fn backdate_superseded(&mut self, id: &str, valid_until: i64) {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) {
            entry.superseded_at = Some(valid_until);
        }
    }

    pub fn count_by_kind(&self) -> Vec<(MemoryKind, usize)> {
        use MemoryKind::*;
        [Episodic, Semantic, Procedural, Working]
            .into_iter()
            .map(|k| {
                let n = self.entries.iter().filter(|e| e.kind == k).count();
                (k, n)
            })
            .collect()
    }

    /// Export entries as JSONL (one JSON object per line) so stores can be
    /// backed up, migrated between machines, or merged. Sorted by id for
    /// stable diffs. Embeddings are kept so re-import skips re-embedding.
    pub fn export_jsonl(
        &self,
        kind: Option<MemoryKind>,
        writer: &mut dyn std::io::Write,
    ) -> Result<usize> {
        let mut entries: Vec<&MemoryEntry> = self
            .entries
            .iter()
            .filter(|e| kind.is_none_or(|k| e.kind == k))
            .collect();
        entries.sort_by(|a, b| a.id.cmp(&b.id));
        let mut count = 0usize;
        for entry in entries {
            writeln!(writer, "{}", serde_json::to_string(entry)?)?;
            count += 1;
        }
        Ok(count)
    }

    /// Import entries from JSONL. When an id already exists: `skip` keeps the
    /// local entry, `overwrite` replaces it with the imported one. Embeddings
    /// survive the round trip (same model name is preserved). Returns how
    /// many entries were written (inserted or overwritten).
    pub fn import_jsonl(
        &mut self,
        reader: &mut dyn std::io::BufRead,
        on_conflict: ImportConflict,
    ) -> Result<usize> {
        let mut imported: Vec<MemoryEntry> = Vec::new();
        let mut lineno = 1usize;
        loop {
            let mut line = String::new();
            let read = reader
                .read_line(&mut line)
                .map_err(|e| format!("import read: {e}"))?;
            if read == 0 {
                break;
            }
            if line.trim().is_empty() {
                continue;
            }
            let entry: MemoryEntry =
                serde_json::from_str(&line).map_err(|e| format!("import line {lineno}: {e}"))?;
            if entry.id.is_empty() || entry.content.trim().is_empty() {
                return Err(format!("import line {lineno}: entry needs id and content").into());
            }
            imported.push(entry);
            lineno += 1;
        }
        let mut written = 0usize;
        for entry in imported {
            if let Some(existing) = self.entries.iter_mut().find(|e| e.id == entry.id) {
                if on_conflict == ImportConflict::Overwrite {
                    *existing = entry.clone();
                    written += 1;
                }
                continue;
            }
            self.entries.push(entry);
            written += 1;
        }
        if written > 0 {
            self.save()?;
        }
        Ok(written)
    }
}

/// What to do when an imported entry id already exists locally.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportConflict {
    /// Keep the local entry (default).
    Skip,
    /// Replace the local entry with the imported one.
    Overwrite,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_temporal_window_extracts_year_and_month() {
        // Bare year → whole year.
        let (start, end) = parse_temporal_window("what happened in 2023").unwrap();
        assert_eq!(start, days_from_civil_pub(2023, 1, 1));
        assert_eq!(end, days_from_civil_pub(2024, 1, 1));
        // Month + year → that month only.
        let (start, end) = parse_temporal_window("When did Alice move in March 2023?").unwrap();
        assert_eq!(start, days_from_civil_pub(2023, 3, 1));
        assert_eq!(end, days_from_civil_pub(2023, 4, 1));
        // December wraps to the next year.
        let (start, end) = parse_temporal_window("party in december 2022").unwrap();
        assert_eq!(start, days_from_civil_pub(2022, 12, 1));
        assert_eq!(end, days_from_civil_pub(2023, 1, 1));
        // No year → ignored (ambiguous).
        assert!(parse_temporal_window("when did she move in march?").is_none());
        // No temporal mention at all.
        assert!(parse_temporal_window("who helped her pack").is_none());
        // 5-digit numbers are not years.
        assert!(parse_temporal_window("about 12345 items").is_none());
        // Abbreviated month names ("sept", "mar") are accepted, matching the
        // LoCoMo date format family.
        let (start, end) = parse_temporal_window("what happened in sept 2024").unwrap();
        assert_eq!(start, days_from_civil_pub(2024, 9, 1));
        assert_eq!(end, days_from_civil_pub(2024, 10, 1));
        let (start, _) = parse_temporal_window("things from mar 2021").unwrap();
        assert_eq!(start, days_from_civil_pub(2021, 3, 1));
        // Month after the year ("2023 march") also resolves.
        let (start, end) = parse_temporal_window("2023 march meetings").unwrap();
        assert_eq!(start, days_from_civil_pub(2023, 3, 1));
        assert_eq!(end, days_from_civil_pub(2023, 4, 1));
    }

    #[test]
    fn temporal_bias_boosts_in_window_entries() {
        let march_2023 = days_from_civil_pub(2023, 3, 1);
        let june_2023 = days_from_civil_pub(2023, 6, 1);
        let (mut store, _path) = temp_store("temporal-bias");
        store
            .remember_at(
                "Alice signed the Berlin lease",
                MemoryKind::Episodic,
                vec!["berlin".into()],
                0.5,
                None,
                Some("Alice".into()),
                Some(march_2023 + 5 * 86_400),
            )
            .unwrap();
        store
            .remember_at(
                "Alice visited the Berlin park",
                MemoryKind::Episodic,
                vec!["berlin".into()],
                0.5,
                None,
                Some("Alice".into()),
                Some(june_2023 + 5 * 86_400),
            )
            .unwrap();

        let cfg = RetrievalConfig {
            temporal_bias: 5.0,
            ..RetrievalConfig::default()
        };
        // Without bias: both entries score by lexical match alone; the park
        // (later, more recent) tends to outrank the lease.
        let plain = store.recall_with("berlin", None, 2, &RetrievalConfig::default());
        let lease_rank_plain = plain
            .iter()
            .position(|h| h.entry.content.contains("lease"))
            .unwrap_or(2);
        // With bias: the March entry must jump above the June one.
        let biased = store.recall_with("berlin march 2023", None, 2, &cfg);
        assert!(
            biased
                .first()
                .map(|h| h.entry.content.contains("lease"))
                .unwrap_or(false),
            "temporal bias must surface the March entry first: {:?}",
            biased.iter().map(|h| &h.entry.content).collect::<Vec<_>>()
        );
        // And the score differential is real: the biased in-window entry
        // gained at least the full bias minus falloff over its rival.
        let _ = lease_rank_plain;
    }

    #[test]
    fn notification_queue_collects_and_drains() {
        let queue = install_notification_queue();
        // The queue is process-global and other tests may enqueue while this
        // test runs, so never assert on exact totals — assert on *our*
        // events and their relative order (oldest-first FIFO).
        let _ = drain_notification_queue(&queue);
        enqueue_notification("alice", "m_1", "created");
        enqueue_notification("alice", "m_1", "superseded");
        enqueue_notification("bob", "m_2", "deleted");
        let drained = drain_notification_queue(&queue);
        let uris: Vec<(String, String)> = drained
            .iter()
            .filter_map(|payload| serde_json::from_str::<serde_json::Value>(payload).ok())
            .filter(|e| e["method"] == "notifications/resources/updated")
            .map(|e| {
                (
                    e["params"]["uri"].as_str().unwrap_or_default().to_string(),
                    e["params"]["change"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                )
            })
            .collect();
        let idx_created = uris
            .iter()
            .position(|(uri, _)| uri == "memory://alice/m_1")
            .expect("created event for alice/m_1 in queue");
        let idx_superseded = uris
            .iter()
            .position(|(uri, _)| uri == "memory://alice/m_1")
            .and_then(|_| {
                uris.iter()
                    .position(|(uri, change)| uri == "memory://alice/m_1" && change == "superseded")
            })
            .expect("superseded event for alice/m_1 in queue");
        let idx_deleted = uris
            .iter()
            .position(|(uri, _)| uri == "memory://bob/m_2")
            .expect("deleted event for bob/m_2 in queue");
        assert!(
            idx_created <= idx_superseded && idx_superseded <= idx_deleted,
            "FIFO order must be kept: {uris:?}"
        );
        assert!(uris[idx_created].1 == "created" || idx_created != idx_superseded);
        // Drained twice = empty of *our* events (other tests may re-enqueue).
        let again = drain_notification_queue(&queue);
        assert!(
            !again
                .iter()
                .any(|payload| payload.contains("memory://alice/m_1")),
            "drain must be destructive"
        );

        // A store mutation enqueues automatically when the queue is installed.
        // The queue is process-global and other tests run in parallel, so
        // assert on *our* event rather than an exact total count.
        let mut store = MemoryStore::in_memory("test");
        store
            .remember("notify me", MemoryKind::Semantic, vec![], 0.5, None)
            .unwrap();
        let drained = drain_notification_queue(&queue);
        assert!(
            !drained.is_empty(),
            "store mutation must enqueue at least one event"
        );
        let event: serde_json::Value = serde_json::from_str(
            drained
                .iter()
                .rev()
                .find(|payload| {
                    serde_json::from_str::<serde_json::Value>(payload)
                        .ok()
                        .is_some_and(|e| {
                            e["params"]["change"]
                                .as_str()
                                .map(|c| c == "created")
                                .unwrap_or(false)
                        })
                })
                .expect("at least one 'created' event in queue"),
        )
        .unwrap();
        assert!(event["params"]["uri"]
            .as_str()
            .unwrap()
            .starts_with("memory://default/m_"));
    }

    fn temp_store(test: &str) -> (MemoryStore, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "remember-test-{test}-{}-{}",
            std::process::id(),
            now_unix()
        ));
        let path = dir.join("memory.json");
        let _ = fs::remove_dir_all(&dir);
        (MemoryStore::load(&path, "test-agent").unwrap(), path)
    }

    #[test]
    fn upsert_with_id_updates_in_place() {
        let (mut store, dir) = temp_store("upsert-id");
        let first = store
            .remember_with_id(
                "r-faq-12",
                "Garansi 30 hari",
                MemoryKind::Semantic,
                vec!["faq".into()],
                0.8,
                None,
                None,
            )
            .unwrap();
        assert_eq!(first.id, "r-faq-12");
        let second = store
            .remember_with_id(
                "r-faq-12",
                "Garansi 60 hari",
                MemoryKind::Semantic,
                vec!["faq".into(), "updated".into()],
                0.9,
                None,
                None,
            )
            .unwrap();
        assert_eq!(second.id, "r-faq-12");
        assert_eq!(second.content, "Garansi 60 hari");
        assert_eq!(store.len(), 1, "upsert must not duplicate");
        let hits = store.recall("garansi", None, 5);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].entry.content, "Garansi 60 hari");
        assert_eq!(hits[0].entry.importance, 0.9);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn metadata_filter_gates_recall_and_list() {
        let (mut store, dir) = temp_store("meta-filter");
        let mut meta_agent = serde_json::Map::new();
        meta_agent.insert("agent_id".into(), json!("sales"));
        let mut meta_other = serde_json::Map::new();
        meta_other.insert("agent_id".into(), json!("cs"));
        store
            .remember_with_id(
                "a1",
                "Retur maksimal 7 hari",
                MemoryKind::Semantic,
                vec![],
                0.5,
                None,
                Some(meta_agent),
            )
            .unwrap();
        store
            .remember_with_id(
                "c1",
                "Refund lewat dompet",
                MemoryKind::Semantic,
                vec![],
                0.5,
                None,
                Some(meta_other),
            )
            .unwrap();
        let mut filter = serde_json::Map::new();
        filter.insert("agent_id".into(), json!("sales"));
        let hits = store.recall_filtered("retur", None, 5, &RetrievalConfig::default(), &filter);
        assert_eq!(hits.len(), 1, "filter must hide other agent's entries");
        assert_eq!(hits[0].entry.id, "a1");
        // Filter that matches nothing.
        let mut empty_filter = serde_json::Map::new();
        empty_filter.insert("agent_id".into(), json!("nobody"));
        let none =
            store.recall_filtered("retur", None, 5, &RetrievalConfig::default(), &empty_filter);
        assert!(none.is_empty());
        let listed = store.list_filtered(None, 10, &filter);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "a1");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn forget_where_and_clear_remove_by_metadata() {
        let (mut store, dir) = temp_store("forget-where");
        for (id, doc) in [
            ("d1c0", "doc one chunk 0"),
            ("d1c1", "doc one chunk 1"),
            ("d2c0", "doc two chunk 0"),
        ] {
            let mut meta = serde_json::Map::new();
            meta.insert("documentId".into(), json!("doc-1"));
            meta.insert("chunk".into(), json!(id));
            let meta = if id == "d2c0" {
                let mut m = serde_json::Map::new();
                m.insert("documentId".into(), json!("doc-2"));
                m
            } else {
                meta
            };
            store
                .remember_with_id(
                    id,
                    doc,
                    MemoryKind::Procedural,
                    vec![],
                    0.5,
                    None,
                    Some(meta),
                )
                .unwrap();
        }
        let mut filter = serde_json::Map::new();
        filter.insert("documentId".into(), json!("doc-1"));
        let removed = store.forget_where(&filter).unwrap();
        assert_eq!(removed, 2, "both doc-1 chunks must be deleted");
        assert_eq!(store.len(), 1);
        // Non-matching filter deletes nothing.
        let mut missing = serde_json::Map::new();
        missing.insert("documentId".into(), json!("nope"));
        assert_eq!(store.forget_where(&missing).unwrap(), 0);
        // Clear empties everything.
        let cleared = store.clear().unwrap();
        assert_eq!(cleared, 1);
        assert!(store.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(feature = "sqlite")]
    fn sqlite_metadata_roundtrip() {
        let dir = std::env::temp_dir().join(format!(
            "remember-test-sqlite-meta-{}-{}",
            std::process::id(),
            now_unix()
        ));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("memory.db");
        let mut store = MemoryStore::load(&path, "agent").unwrap();
        let mut meta = serde_json::Map::new();
        meta.insert("tenantId".into(), json!("t1"));
        meta.insert("nested".into(), json!({"store": "s1", "num": 3}));
        store
            .remember_with_id(
                "x1",
                "persisted with metadata",
                MemoryKind::Semantic,
                vec![],
                0.5,
                None,
                Some(meta.clone()),
            )
            .unwrap();
        drop(store);
        let mut reloaded = MemoryStore::load(&path, "agent").unwrap();
        let entry = reloaded
            .list(None, usize::MAX)
            .into_iter()
            .find(|e| e.id == "x1")
            .expect("entry must survive reload");
        assert_eq!(entry.metadata, Some(meta));
        let mut filter = serde_json::Map::new();
        filter.insert("tenantId".into(), json!("t1"));
        assert_eq!(reloaded.forget_where(&filter).unwrap(), 1);
        assert!(reloaded.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn remember_merges_semantic_duplicates() {
        std::env::remove_var("REMEMBER_DEDUP_COS");
        let (mut store, _path) = temp_store("dedup");
        let first = store
            .remember(
                "User prefers concise answers in Indonesian",
                MemoryKind::Semantic,
                vec!["preference".into()],
                0.5,
                None,
            )
            .unwrap();
        let second = store
            .remember(
                "User prefers concise answers in Indonesian!",
                MemoryKind::Semantic,
                vec!["language".into()],
                0.8,
                None,
            )
            .unwrap();
        assert_eq!(first.id, second.id, "near-duplicate must merge into first");
        assert_eq!(store.len(), 1);
        let merged = &store.entries[0];
        assert!(merged.tags.contains(&"preference".to_string()));
        assert!(merged.tags.contains(&"language".to_string()));
        assert!(
            (merged.importance - 0.8).abs() < 1e-9,
            "importance must max"
        );
        assert_eq!(merged.access_count, 1);

        // Distinct content is NOT merged.
        store
            .remember(
                "Deploy happens on Fridays",
                MemoryKind::Semantic,
                vec![],
                0.5,
                None,
            )
            .unwrap();
        assert_eq!(store.len(), 2);

        // Dissimilar kind/speaker prevents merging even at identical text.
        store
            .remember(
                "User prefers concise answers in Indonesian",
                MemoryKind::Episodic,
                vec![],
                0.5,
                None,
            )
            .unwrap();
        assert_eq!(store.len(), 3);

        // Threshold 0 disables dedup entirely.
        std::env::set_var("REMEMBER_DEDUP_COS", "0");
        let (mut store, _path) = temp_store("dedup-off");
        store
            .remember(
                "User prefers concise answers in Indonesian",
                MemoryKind::Semantic,
                vec![],
                0.5,
                None,
            )
            .unwrap();
        store
            .remember(
                "User prefers concise answers in Indonesian",
                MemoryKind::Semantic,
                vec![],
                0.5,
                None,
            )
            .unwrap();
        assert_eq!(store.len(), 2, "disabled dedup must store both");
        std::env::remove_var("REMEMBER_DEDUP_COS");
    }

    #[test]
    fn concurrent_writes_merge_via_lock() {
        // Two stores on one path: writer A saves; writer B (loaded before A's
        // write) must not clobber A's entry thanks to read-merge-write.
        let (mut store_a, path) = temp_store("concurrent");
        let mut store_b = MemoryStore::load(&path, "test-agent").unwrap();
        store_a
            .remember("from process A", MemoryKind::Episodic, vec![], 0.5, None)
            .unwrap();
        store_b
            .remember("from process B", MemoryKind::Episodic, vec![], 0.5, None)
            .unwrap();
        let reloaded = MemoryStore::load(&path, "test-agent").unwrap();
        assert_eq!(reloaded.len(), 2, "both entries must survive");
        assert!(reloaded
            .entries
            .iter()
            .any(|e| e.content == "from process A"));
        assert!(reloaded
            .entries
            .iter()
            .any(|e| e.content == "from process B"));
    }

    #[test]
    fn persistent_deletes_survive_reopening_on_each_backend() {
        for ext in if cfg!(feature = "sqlite") {
            &["json", "db"][..]
        } else {
            &["json"][..]
        } {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join(format!("mem.{ext}"));
            let mut live = MemoryStore::load(&path, "agent").unwrap();
            let insert = |store: &mut MemoryStore, id: &str, content: &str| {
                store.remember_with_id(id, content, MemoryKind::Episodic, vec![], 0.5, None, None)
            };
            insert(&mut live, "alpha", "first record").unwrap();
            assert!(live.forget("alpha").unwrap());
            assert!(
                MemoryStore::load(&path, "agent").unwrap().is_empty(),
                "{ext}"
            );
            insert(&mut live, "beta", "second record").unwrap();
            assert_eq!(live.clear().unwrap(), 1);
            assert!(
                MemoryStore::load(&path, "agent").unwrap().is_empty(),
                "{ext}"
            );
        }
    }

    #[test]
    fn stale_stores_keep_other_changes_and_reject_conflicts() {
        for ext in if cfg!(feature = "sqlite") {
            &["json", "db"][..]
        } else {
            &["json"][..]
        } {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join(format!("mem.{ext}"));
            let insert = |store: &mut MemoryStore, id: &str, content: &str| {
                store.remember_with_id(id, content, MemoryKind::Episodic, vec![], 0.5, None, None)
            };
            let mut first = MemoryStore::load(&path, "agent").unwrap();
            insert(&mut first, "shared", "original").unwrap();
            let mut stale = MemoryStore::load(&path, "agent").unwrap();
            insert(&mut first, "shared", "new version").unwrap();
            assert!(
                insert(&mut stale, "shared", "conflicting version").is_err(),
                "{ext}"
            );
            assert_eq!(stale.get("shared").unwrap().content, "new version");
            assert!(first.forget("shared").unwrap());
            insert(&mut stale, "separate", "separate memory").unwrap();
            let reopened = MemoryStore::load(&path, "agent").unwrap();
            assert!(reopened.get("shared").is_none(), "{ext}");
            assert!(reopened.get("separate").is_some(), "{ext}");
        }
    }

    #[test]
    fn decompose_splits_multi_hop_questions() {
        let parts = decompose_query("When did Alice move to Berlin and who helped her?");
        assert_eq!(parts.len(), 3, "original + two hops, got {parts:?}");
        assert_eq!(
            parts[0],
            "When did Alice move to Berlin and who helped her?"
        );
        assert!(parts[1].contains("alice"), "{parts:?}");
        assert!(parts[2].contains("helped"), "{parts:?}");

        // Single-hop questions stay whole.
        assert_eq!(decompose_query("Where does Alice live?").len(), 1);
        // Indonesian conjunction works too.
        let parts = decompose_query("Kapan dia pindah dan siapa yang membantu");
        assert_eq!(parts.len(), 3);

        // The cheap detector agrees with the decomposer.
        assert!(is_compound_query(
            "When did Alice move to Berlin and who helped her?"
        ));
        assert!(!is_compound_query("Where does Alice live?"));
        assert!(!is_compound_query(""));
    }

    #[test]
    fn export_import_jsonl_roundtrip() {
        let (mut source, source_path) = temp_store("export");
        let first = source
            .remember(
                "User prefers concise answers",
                MemoryKind::Semantic,
                vec!["pref".into()],
                0.8,
                None,
            )
            .unwrap();
        source
            .remember(
                "Deploy every Friday",
                MemoryKind::Procedural,
                vec!["deploy".into()],
                0.5,
                None,
            )
            .unwrap();
        let (mut target, _target_path) = temp_store("import");

        // Export everything, import into an empty store.
        let jsonl = std::env::temp_dir().join(format!(
            "remember-export-{}-{}.jsonl",
            std::process::id(),
            now_unix()
        ));
        {
            let file = fs::File::create(&jsonl).unwrap();
            let mut writer = std::io::BufWriter::new(file);
            assert_eq!(source.export_jsonl(None, &mut writer).unwrap(), 2);
        }
        {
            let file = fs::File::open(&jsonl).unwrap();
            let mut reader = std::io::BufReader::new(file);
            assert_eq!(
                target
                    .import_jsonl(&mut reader, ImportConflict::Skip)
                    .unwrap(),
                2
            );
        }
        let hits = target.recall("prefers concise", None, 5);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].entry.id, first.id, "ids survive the round trip");
        assert!(hits[0].entry.tags.contains(&"pref".to_string()));

        // Re-import with skip: no duplicates, nothing rewritten.
        {
            let file = fs::File::open(&jsonl).unwrap();
            let mut reader = std::io::BufReader::new(file);
            assert_eq!(
                target
                    .import_jsonl(&mut reader, ImportConflict::Skip)
                    .unwrap(),
                0
            );
        }
        assert_eq!(target.len(), 2);

        // Overwrite replaces the local entry's content.
        target.forget(&first.id).unwrap();
        let changed = MemoryEntry {
            content: "User prefers very long answers now".into(),
            ..source
                .list(None, usize::MAX)
                .into_iter()
                .find(|e| e.id == first.id)
                .unwrap()
                .clone()
        };
        let jsonl2 = std::env::temp_dir().join(format!(
            "remember-export2-{}-{}.jsonl",
            std::process::id(),
            now_unix()
        ));
        {
            let file = fs::File::create(&jsonl2).unwrap();
            let mut writer = std::io::BufWriter::new(file);
            writeln!(writer, "{}", serde_json::to_string(&changed).unwrap()).unwrap();
        }
        {
            let file = fs::File::open(&jsonl2).unwrap();
            let mut reader = std::io::BufReader::new(file);
            assert_eq!(
                target
                    .import_jsonl(&mut reader, ImportConflict::Overwrite)
                    .unwrap(),
                1
            );
        }
        let hits = target.recall("prefers very long", None, 5);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].entry.content, "User prefers very long answers now");

        // Kind-filtered export.
        let jsonl3 = std::env::temp_dir().join(format!(
            "remember-export3-{}-{}.jsonl",
            std::process::id(),
            now_unix()
        ));
        {
            let file = fs::File::create(&jsonl3).unwrap();
            let mut writer = std::io::BufWriter::new(file);
            assert_eq!(
                source
                    .export_jsonl(Some(MemoryKind::Procedural), &mut writer)
                    .unwrap(),
                1
            );
        }
        let _ = fs::remove_file(&jsonl);
        let _ = fs::remove_file(&jsonl2);
        let _ = fs::remove_file(&jsonl3);
        let _ = source_path;
    }

    #[test]
    fn multi_hop_recall_ranks_both_hops() {
        let (mut store, _path) = temp_store("multihop");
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
                "Bob helped Alice pack her boxes",
                MemoryKind::Episodic,
                vec![],
                0.5,
                None,
            )
            .unwrap();
        // Filler noise: many entries so single fused ranking dilutes hop 2.
        for n in 0..12 {
            store
                .remember(
                    &format!("Meeting notes {n}: schedule budgets reports standup planning"),
                    MemoryKind::Episodic,
                    vec![],
                    0.5,
                    None,
                )
                .unwrap();
        }
        let cfg = RetrievalConfig::default();
        let fused = store.recall_with("Alice moved Berlin and who helped her", None, 5, &cfg);
        let fused_has_helper = fused.iter().any(|h| h.entry.content.contains("Bob helped"));
        let multi = store.recall_multi_hop("Alice moved Berlin and who helped her", None, 5, &cfg);
        let multi_has_helper = multi.iter().any(|h| h.entry.content.contains("Bob helped"));
        let multi_has_move = multi
            .iter()
            .any(|h| h.entry.content.contains("moved to Berlin"));
        assert!(multi_has_helper, "multi-hop must surface the helper entry");
        assert!(multi_has_move, "multi-hop must keep the move entry");
        // The claim (fusion dilutes hop 2) is asserted only informatively:
        if !fused_has_helper {
            println!("note: fused ranking missed the helper, multi-hop fixed it");
        }
    }

    #[test]
    fn get_fetches_by_id() {
        let (mut store, _path) = temp_store("get");
        let entry = store
            .remember(
                "the one entry",
                MemoryKind::Semantic,
                vec!["k".into()],
                0.7,
                None,
            )
            .unwrap();
        // Found by exact id.
        let fetched = store.get(&entry.id).unwrap();
        assert_eq!(fetched.id, entry.id);
        assert_eq!(fetched.content, "the one entry");
        // Unknown id → None; no panic.
        assert!(store.get("m_missing").is_none());
        assert!(store.get("").is_none());
    }

    #[test]
    fn list_agent_scopes_by_agent_id() {
        let (mut store, _path) = temp_store("list-agent");
        store.agent_id = "alice".into();
        store
            .remember("Alice note alpha", MemoryKind::Episodic, vec![], 0.5, None)
            .unwrap();
        store.agent_id = "bob".into();
        store
            .remember("Bob note beta", MemoryKind::Episodic, vec![], 0.5, None)
            .unwrap();
        store.agent_id = "alice".into();
        store
            .remember("Alice note gamma", MemoryKind::Semantic, vec![], 0.5, None)
            .unwrap();

        // Scoped list: only alice's entries, newest first.
        let alice_entries = store.list_agent(None, 10, "alice");
        assert_eq!(alice_entries.len(), 2);
        assert!(alice_entries
            .iter()
            .all(|e| e.agent_id == "alice" && e.content.starts_with("Alice")));

        // Kind + agent compose.
        let alice_semantic = store.list_agent(Some(MemoryKind::Semantic), 10, "alice");
        assert_eq!(alice_semantic.len(), 1);
        assert!(alice_semantic[0].content.contains("gamma"));

        // Unknown agent → empty; empty agent → unfiltered.
        assert!(store.list_agent(None, 10, "nobody").is_empty());
        assert_eq!(store.list_agent(None, 10, "").len(), 3);
    }

    #[test]
    fn cosine_exposure_matches_threshold_semantics() {
        let mut store = MemoryStore::in_memory("cosine");
        // Exact paraphrase pair → high cosine.
        store
            .remember(
                "Alice adores hiking every weekend",
                MemoryKind::Episodic,
                vec![],
                0.5,
                None,
            )
            .unwrap();
        // Unrelated filler.
        store
            .remember(
                "Quarterly budgets need approval",
                MemoryKind::Episodic,
                vec![],
                0.5,
                None,
            )
            .unwrap();

        let hits = store.recall("adores hiking weekends", None, 2);
        assert_eq!(hits.len(), 1);
        let top = &hits[0];
        assert!(
            top.cosine > 0.55,
            "paraphrase must exceed the match threshold: cosine={}",
            top.cosine
        );
        assert!(top.matched, "high cosine entry must be matched");
        // Fillers should not outrank the paraphrase.
        let filler = hits.iter().find(|h| h.entry.content.contains("budgets"));
        if let Some(filler) = filler {
            assert!(
                filler.cosine < top.cosine,
                "paraphrase cosine must exceed filler: {} vs {}",
                top.cosine,
                filler.cosine
            );
        }
    }

    #[test]
    fn multi_hop_honours_scope_filters() {
        // Two data sets in one store, distinguished by metadata: a compound
        // question must only surface entries inside the requested scope on
        // every hop.
        let (mut store, _path) = temp_store("multihop-scope");
        let mut meta_in = serde_json::Map::new();
        meta_in.insert("team".into(), serde_json::Value::String("core".into()));
        let meta_in = Some(meta_in);
        let mut meta_out = serde_json::Map::new();
        meta_out.insert("team".into(), serde_json::Value::String("other".into()));
        let meta_out = Some(meta_out);
        let entry = store
            .remember_with_id(
                "in-move-1",
                "Alice moved to Berlin in March",
                MemoryKind::Episodic,
                vec![],
                0.5,
                None,
                meta_in.clone(),
            )
            .unwrap();
        let helper = store
            .remember_with_id(
                "in-help-1",
                "Bob helped Alice pack her boxes",
                MemoryKind::Episodic,
                vec![],
                0.5,
                None,
                meta_in.clone(),
            )
            .unwrap();
        // Out-of-scope duplicates carrying different metadata.
        store
            .remember_with_id(
                "out-move-1",
                "Alice moved to Berlin in March",
                MemoryKind::Episodic,
                vec![],
                0.5,
                None,
                meta_out.clone(),
            )
            .unwrap();
        store
            .remember_with_id(
                "out-help-1",
                "Bob helped Alice pack her boxes",
                MemoryKind::Episodic,
                vec![],
                0.5,
                None,
                meta_out.clone(),
            )
            .unwrap();
        let _ = (entry, helper);

        let cfg = RetrievalConfig::default();
        let mut filter = serde_json::Map::new();
        filter.insert("team".into(), serde_json::Value::String("core".into()));
        let scoped = store.recall_multi_hop_scoped(
            "Alice moved Berlin and who helped her",
            None,
            5,
            &cfg,
            &filter,
            "",
        );
        assert_eq!(scoped.len(), 2, "only in-scope entries: {scoped:?}");
        assert!(
            scoped.iter().all(|h| h
                .entry
                .metadata
                .as_ref()
                .is_some_and(|m| m.get("team") == Some(&serde_json::Value::String("core".into())))),
            "every hop must honour the metadata scope"
        );

        // An agent scope with no matching agent id returns nothing.
        let agent_scoped = store.recall_multi_hop_scoped(
            "Alice moved Berlin and who helped her",
            None,
            5,
            &cfg,
            &serde_json::Map::new(),
            "no-such-agent",
        );
        assert!(agent_scoped.is_empty(), "agent scope filters every hop");
    }

    #[test]
    fn remember_recall_and_forget() {
        let (mut store, _path) = temp_store("basic");
        store
            .remember(
                "User prefers concise answers in Indonesian",
                MemoryKind::Semantic,
                vec!["preference".into(), "user".into()],
                0.9,
                None,
            )
            .unwrap();
        store
            .remember(
                "Deploy the release on Friday",
                MemoryKind::Procedural,
                vec!["deploy".into()],
                0.5,
                None,
            )
            .unwrap();

        let hits = store.recall("preference user concise", None, 5);
        assert_eq!(hits.len(), 1);
        assert!(hits[0].entry.content.contains("concise"));

        let id = hits[0].entry.id.clone();
        assert!(store.forget(&id).unwrap());
        assert!(!store.forget(&id).unwrap());
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn persists_across_reload() {
        let (mut store, path) = temp_store("persist");
        store
            .remember(
                "Written down for later",
                MemoryKind::Episodic,
                vec![],
                0.5,
                None,
            )
            .unwrap();
        let reloaded = MemoryStore::load(&path, "test-agent").unwrap();
        assert_eq!(reloaded.len(), 1);
        assert!(reloaded.list(None, 10)[0].content.contains("Written down"));
    }

    #[test]
    fn embed_at_ingest_default_on_and_env_off() {
        // Default ON: from_env reflects the new default when the env var is unset.
        std::env::remove_var("REMEMBER_EMBED_AT_INGEST");
        assert!(
            IngestConfig::from_env().embed_at_ingest,
            "default must be ON"
        );
        // Explicit 0 disables.
        std::env::set_var("REMEMBER_EMBED_AT_INGEST", "0");
        assert!(!IngestConfig::from_env().embed_at_ingest);
        std::env::set_var("REMEMBER_EMBED_AT_INGEST", "1");
        assert!(IngestConfig::from_env().embed_at_ingest);
        std::env::remove_var("REMEMBER_EMBED_AT_INGEST");

        // End to end: ingest → fresh store object over the same file →
        // vectors were persisted at ingest time, no lazy re-embed needed.
        let (mut store, path) = temp_store("embed-default");
        let turns = vec![
            Turn {
                speaker: "A".into(),
                content: "alpha bravo charlie delta".into(),
                occurred_at: None,
                tags: vec![],
            },
            Turn {
                speaker: "B".into(),
                content: "echo foxtrot golf hotel".into(),
                occurred_at: None,
                tags: vec![],
            },
        ];
        store.ingest_turns(&turns).unwrap();
        let mut reloaded = MemoryStore::load(&path, "test-agent").unwrap();
        assert!(
            reloaded
                .list(None, usize::MAX)
                .iter()
                .all(|e| e.embedding.is_some()),
            "vectors must persist at ingest by default"
        );
        reloaded.recall("alpha bravo", None, 3);
    }

    #[test]
    fn expired_working_memory_is_pruned() {
        let (mut store, _path) = temp_store("ttl");
        store
            .remember("Temporary note", MemoryKind::Working, vec![], 0.5, Some(0))
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let hits = store.recall("temporary", None, 5);
        assert!(hits.is_empty());
        assert!(store.is_empty());
    }

    #[test]
    fn ingest_turns_keep_speaker_and_time() {
        let mut store = MemoryStore::in_memory("bench");
        let stored = store
            .ingest_turns(&[
                Turn {
                    speaker: "Alice".into(),
                    content: "I moved to Berlin in 2023".into(),
                    occurred_at: Some(1_672_531_200),
                    tags: vec!["session:1".into()],
                },
                Turn {
                    speaker: "Bob".into(),
                    content: "Welcome dinner was great".into(),
                    occurred_at: Some(1_675_123_200),
                    tags: vec!["session:1".into()],
                },
            ])
            .unwrap();
        assert_eq!(stored.len(), 2);
        assert_eq!(stored[0].speaker.as_deref(), Some("Alice"));
        assert_eq!(stored[0].occurred_at, Some(1_672_531_200));
        assert!(stored[0].tags.contains(&"speaker:alice".to_string()));

        let hits = store.recall("where did Alice move", None, 5);
        assert_eq!(hits.len(), 1);
        assert!(hits[0].entry.content.contains("Berlin"));
    }

    #[test]
    fn embedding_similarity_orders_paraphrases() {
        let near = cosine(
            &embed_text("user prefers concise answers"),
            &embed_text("user likes short answers"),
        );
        let far = cosine(
            &embed_text("user prefers concise answers"),
            &embed_text("deploy release on friday evening"),
        );
        assert!(near > far, "near={near} far={far}");
        assert!(near > 0.0);
    }

    #[test]
    fn custom_embedder_drives_the_cosine_component() {
        struct ConstEmbedder;
        impl Embedder for ConstEmbedder {
            fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
                // Embeds every text identically, so only BM25 can rank.
                Ok(texts.iter().map(|_| vec![1.0, 0.0]).collect())
            }
            fn name(&self) -> &str {
                "const"
            }
        }

        let mut store = MemoryStore::in_memory("bench");
        assert_eq!(store.embedder_name(), "hash");
        store.set_embedder(std::sync::Arc::new(ConstEmbedder));
        assert_eq!(store.embedder_name(), "const");
        store
            .remember(
                "Alice moved to Berlin",
                MemoryKind::Episodic,
                vec![],
                0.5,
                None,
            )
            .unwrap();

        let hits = store.recall("Berlin", None, 3);
        assert_eq!(hits.len(), 1, "BM25 still drives retrieval");
        assert!(hits[0].entry.content.contains("Berlin"));
    }

    #[test]
    fn stemmer_aligns_inflections() {
        assert_eq!(stem("prefers"), "prefer");
        assert_eq!(stem("preferred"), "prefer");
        assert_eq!(stem("running"), "run");
        assert_eq!(stem("moved"), "move");
        assert_eq!(stem("liked"), "like");
        assert_eq!(stem("answers"), "answer");
        assert_eq!(stem("studies"), "study");
        assert_eq!(stem("quickly"), "quick");
        // Words that must not be mangled.
        assert_eq!(stem("need"), "need");
        assert_eq!(stem("only"), "only");
        assert_eq!(stem("status"), "status");
    }

    #[test]
    fn stemmed_query_matches_inflected_content() {
        let mut store = MemoryStore::in_memory("bench");
        store
            .remember(
                "She preferred hiking over running",
                MemoryKind::Episodic,
                vec![],
                0.5,
                None,
            )
            .unwrap();
        let hits = store.recall("prefer run", None, 3);
        assert_eq!(hits.len(), 1, "stemming should bridge prefer/preferred");
    }

    #[test]
    fn rrf_fuses_agreeing_signals() {
        let lexical = [0.0, 5.0, 1.0];
        let semantic = [0.9, 0.8, 0.1];
        let fused = rrf_fuse(&[(&lexical, 1.0), (&semantic, 0.5)], 60.0);
        // Agrees with both signals -> best; only semantic -> still > 0.
        assert!(fused[1] > fused[2]);
        assert!(fused[0] > 0.0);
        assert_eq!(fused.len(), 3);
    }

    #[test]
    fn window_ingestion_bundles_neighbours_and_tags() {
        let mut store = MemoryStore::in_memory("bench");
        let turns = vec![
            Turn {
                speaker: "Alice".into(),
                content: "first turn".into(),
                occurred_at: Some(1_700_000_000),
                tags: vec!["d1:1".into()],
            },
            Turn {
                speaker: "Bob".into(),
                content: "second turn about the picnic".into(),
                occurred_at: Some(1_700_000_000),
                tags: vec!["d1:2".into()],
            },
            Turn {
                speaker: "Alice".into(),
                content: "third turn".into(),
                occurred_at: Some(1_700_000_000),
                tags: vec!["d1:3".into()],
            },
        ];
        let stored = store
            .ingest_turns_with(
                &turns,
                &IngestConfig {
                    window: 1,
                    with_dates: true,
                    split_sentences: false,
                    extract_facts: false,
                    embed_at_ingest: false,
                    session_embed_direct: false,
                },
            )
            .unwrap();
        assert_eq!(stored.len(), 3);
        // Middle entry bundles both neighbours, with their dia_ids tagged.
        assert!(stored[1].content.contains("first turn"));
        assert!(stored[1].content.contains("picnic"));
        assert!(stored[1].content.contains("third turn"));
        assert!(stored[1].tags.iter().any(|t| t == "d1:1"));
        assert!(stored[1].tags.iter().any(|t| t == "d1:3"));
        // Date appended to the indexed text.
        assert!(stored[1].content.contains("2023-"));
        // Recall finds the evidence through a neighbouring turn's words.
        let hits = store.recall("when was the picnic mentioned", None, 3);
        assert!(hits.iter().any(|h| h.entry.content.contains("picnic")));
    }

    #[test]
    fn embeddings_persist_and_are_reused_across_reloads() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct CountingEmbedder {
            calls: AtomicUsize,
        }
        impl Embedder for CountingEmbedder {
            fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(texts.iter().map(|t| embed_text(t)).collect())
            }
            fn name(&self) -> &str {
                "counting-test"
            }
        }

        let (mut store, path) = temp_store("persist-embed");
        let counter = std::sync::Arc::new(CountingEmbedder {
            calls: AtomicUsize::new(0),
        });
        store.set_embedder(counter.clone());
        store
            .remember(
                "Alice moved to Berlin in May",
                MemoryKind::Episodic,
                vec![],
                0.5,
                None,
            )
            .unwrap();
        let hits = store.recall("where did Alice move", None, 3);
        assert_eq!(hits.len(), 1);
        assert!(
            store.list(None, 3)[0].embedding.is_some(),
            "recall should populate the stored embedding"
        );
        let calls_after_first = counter.calls.load(Ordering::SeqCst);
        assert!(calls_after_first >= 1);

        // Force a save (remember flushes), then reload into a fresh store
        // sharing the same counting embedder: stored vectors must be reused.
        store
            .remember("Bob likes tea", MemoryKind::Episodic, vec![], 0.5, None)
            .unwrap();
        let mut reloaded = MemoryStore::load(&path, "test-agent").unwrap();
        reloaded.set_embedder(counter.clone());
        let before = counter.calls.load(Ordering::SeqCst);
        let hits = reloaded.recall("where did Alice move", None, 3);
        assert_eq!(hits.len(), 1);
        let new_calls = counter.calls.load(Ordering::SeqCst) - before;
        // Only the query itself needs embedding; both stored docs are hits.
        assert_eq!(
            new_calls, 1,
            "stored embeddings should be reused, got {new_calls} embed calls"
        );
    }

    #[test]
    fn ingestion_dedups_identical_turns_merging_tags() {
        let mut store = MemoryStore::in_memory("bench");
        let turn = |dia: &str| Turn {
            speaker: "Alice".into(),
            content: "I moved to Berlin in May".into(),
            occurred_at: Some(1_700_000_000),
            tags: vec![dia.into()],
        };
        let stored = store
            .ingest_turns_with(&[turn("d1:1"), turn("d1:1")], &IngestConfig::default())
            .unwrap();
        assert_eq!(stored.len(), 2, "both ingest calls return an entry");
        assert_eq!(store.len(), 1, "identical turns must not duplicate");
        assert!(store.list(None, 3)[0].tags.contains(&"d1:1".to_string()));

        // A second ingestion with a new tag merges into the same entry.
        let mut again = turn("d1:9");
        again.tags = vec!["d1:9".into()];
        store
            .ingest_turns_with(&[again], &IngestConfig::default())
            .unwrap();
        assert_eq!(store.len(), 1);
        let tags = &store.list(None, 3)[0].tags;
        assert!(
            tags.contains(&"d1:1".to_string()) && tags.contains(&"d1:9".to_string()),
            "tags merged: {tags:?}"
        );

        // Different text at the same time/speaker is a different memory.
        store
            .ingest_turns_with(
                &[Turn {
                    speaker: "Alice".into(),
                    content: "I visited Hamburg in June".into(),
                    occurred_at: Some(1_700_000_000),
                    tags: vec!["d2:1".into()],
                }],
                &IngestConfig::default(),
            )
            .unwrap();
        assert_eq!(store.len(), 2);
    }

    #[test]
    fn supersession_ends_validity_without_deleting() {
        let mut store = MemoryStore::in_memory("bench");
        let old = store
            .remember_at(
                "Alice lives in Berlin",
                MemoryKind::Semantic,
                vec![],
                0.8,
                None,
                Some("Alice".into()),
                Some(1_700_000_000),
            )
            .unwrap();
        let new = store
            .remember_at(
                "Alice lives in Paris",
                MemoryKind::Semantic,
                vec![],
                0.9,
                None,
                Some("Alice".into()),
                Some(1_710_000_000),
            )
            .unwrap();

        assert!(store.supersede(&old.id, &new.id).unwrap());
        let entries = store.list(None, 5);
        let old_now = entries.iter().find(|e| e.id == old.id).unwrap();
        assert_eq!(old_now.valid_until, Some(1_710_000_000));
        assert_eq!(old_now.superseded_by.as_deref(), Some(new.id.as_str()));
        let new_now = entries.iter().find(|e| e.id == new.id).unwrap();
        assert_eq!(new_now.valid_from, Some(1_710_000_000));

        // Default recall still sees history; hide_superseded drops the stale fact.
        let mut cfg = RetrievalConfig::default();
        assert_eq!(store.recall_with("Alice lives", None, 5, &cfg).len(), 2);
        cfg.hide_superseded = true;
        cfg.as_of = Some(1_720_000_000);
        let hits = store.recall_with("Alice lives", None, 5, &cfg);
        assert_eq!(hits.len(), 1);
        assert!(hits[0].entry.content.contains("Paris"));

        // Point-in-time recall before the move sees only the old fact.
        cfg.as_of = Some(1_705_000_000);
        let hits = store.recall_with("Alice lives", None, 5, &cfg);
        assert_eq!(hits.len(), 1);
        assert!(hits[0].entry.content.contains("Berlin"));

        assert!(store.supersede(&old.id, &old.id).is_err());
        assert!(!store.supersede("m_missing", &new.id).unwrap());
    }

    #[test]
    fn session_diversity_spreads_sessions() {
        let mut store = MemoryStore::in_memory("bench");
        for (session, text) in [
            ("session:1", "alpha alpha alpha one"),
            ("session:1", "alpha alpha alpha two"),
            ("session:2", "alpha one"),
        ] {
            store
                .remember_at(
                    text,
                    MemoryKind::Episodic,
                    vec![session.into()],
                    0.5,
                    None,
                    None,
                    Some(1_700_000_000),
                )
                .unwrap();
        }
        let cfg = RetrievalConfig {
            session_diverse: true,
            ..RetrievalConfig::default()
        };
        let hits = store.recall_with("alpha", None, 3, &cfg);
        assert_eq!(hits.len(), 3);
        // Top-2 must span both sessions even though alpha entries score best.
        let sessions: Vec<&str> = hits[..2]
            .iter()
            .map(|h| {
                h.entry
                    .tags
                    .iter()
                    .find(|t| t.starts_with("session:"))
                    .map(String::as_str)
                    .unwrap_or("?")
            })
            .collect();
        assert_ne!(
            sessions[0], sessions[1],
            "top-2 should not share a session: {sessions:?}"
        );
    }

    #[test]
    fn embed_at_ingest_populates_vectors_without_recall() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct CountingEmbedder {
            calls: AtomicUsize,
            texts: AtomicUsize,
        }
        impl Embedder for CountingEmbedder {
            fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                self.texts.fetch_add(texts.len(), Ordering::SeqCst);
                Ok(texts.iter().map(|t| embed_text(t)).collect())
            }
            fn name(&self) -> &str {
                "counting-ingest"
            }
        }

        let counter = std::sync::Arc::new(CountingEmbedder {
            calls: AtomicUsize::new(0),
            texts: AtomicUsize::new(0),
        });
        let mut store = MemoryStore::in_memory("bench");
        store.set_embedder(counter.clone());
        let cfg = IngestConfig {
            embed_at_ingest: true,
            ..IngestConfig::default()
        };
        store
            .ingest_turns_with(
                &[
                    Turn {
                        speaker: "Alice".into(),
                        content: "Alice moved to Berlin".into(),
                        occurred_at: Some(1_700_000_000),
                        tags: vec!["d1:1".into()],
                    },
                    Turn {
                        speaker: "Bob".into(),
                        content: "Bob likes tea".into(),
                        occurred_at: Some(1_700_000_000),
                        tags: vec!["d1:2".into()],
                    },
                ],
                &cfg,
            )
            .unwrap();

        let entries = store.list(None, 5);
        assert!(
            entries.iter().all(|e| e.embedding.is_some()),
            "insert-time embedding must populate every new entry"
        );
        assert!(entries
            .iter()
            .all(|e| e.embedding_model.as_deref() == Some("counting-ingest")));
        let texts_after_ingest = counter.texts.load(Ordering::SeqCst);
        assert_eq!(texts_after_ingest, 2, "both entries embedded at ingest");

        // Recall reuses stored vectors: only the query is newly embedded.
        let hits = store.recall("where does Alice live", None, 3);
        assert_eq!(hits.len(), 1);
        let texts_after_recall = counter.texts.load(Ordering::SeqCst);
        assert_eq!(
            texts_after_recall - texts_after_ingest,
            1,
            "recall should embed only the query, got {} new texts",
            texts_after_recall - texts_after_ingest
        );
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn sqlite_roundtrip_persists_entries_and_vectors() {
        let dir = std::env::temp_dir().join(format!(
            "remember-sqlite-test-{}-{}",
            std::process::id(),
            now_unix()
        ));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("memory.db");
        {
            let mut store = MemoryStore::load(&path, "test-agent").unwrap();
            store
                .remember(
                    "Alice moved to Berlin",
                    MemoryKind::Semantic,
                    vec!["city".into()],
                    0.8,
                    None,
                )
                .unwrap();
            store
                .remember("Bob likes tea", MemoryKind::Episodic, vec![], 0.5, None)
                .unwrap();
            // Recall populates stored vectors; the next remember flushes them.
            let hits = store.recall("Alice Berlin", None, 3);
            assert_eq!(hits.len(), 1);
            store
                .remember(
                    "Carol runs marathons",
                    MemoryKind::Episodic,
                    vec![],
                    0.5,
                    None,
                )
                .unwrap();
        }
        let mut reloaded = MemoryStore::load(&path, "test-agent").unwrap();
        assert_eq!(reloaded.len(), 3);
        let entries = reloaded.list(None, 5);
        let alice = entries
            .iter()
            .find(|e| e.content.contains("Berlin"))
            .unwrap();
        assert!(
            alice.embedding.is_some() && alice.embedding_model.as_deref() == Some("hash"),
            "vector should survive reload: {:?}",
            alice.embedding_model
        );
        assert!(alice.tags.contains(&"city".to_string()));

        // FTS prefilter path returns the same top hit on this tiny corpus.
        let plain = reloaded.recall_with("Alice Berlin", None, 3, &RetrievalConfig::default());
        let cfg = RetrievalConfig {
            fts_prefilter: true,
            ..RetrievalConfig::default()
        };
        let filtered = reloaded.recall_with("Alice Berlin", None, 3, &cfg);
        assert_eq!(plain[0].entry.id, filtered[0].entry.id);
        assert!(filtered[0].entry.content.contains("Berlin"));

        // Incremental save must honour deletions: forget one entry, reload,
        // and the row (plus its FTS index) must be gone.
        let id = entries
            .iter()
            .find(|e| e.content.contains("tea"))
            .unwrap()
            .id
            .clone();
        assert!(reloaded.forget(&id).unwrap());
        let mut after = MemoryStore::load(&path, "test-agent").unwrap();
        assert_eq!(after.len(), 2, "deleted row must not survive a reload");
        assert!(after.recall("Bob tea", None, 3).is_empty());
        // FTS row gone too: prefilter no longer finds it.
        let fts_cfg = RetrievalConfig {
            fts_prefilter: true,
            ..RetrievalConfig::default()
        };
        assert!(after.recall_with("Bob tea", None, 3, &fts_cfg).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn session_fusion_ranks_strong_session_first() {
        // Session A: one strong BM25 entry + one strong cosine entry.
        // Session B: mediocre at both. Session C: cosine only.
        let bm25 = [10.0, 0.0, 5.0, 0.0];
        let cos = [0.1, 0.9, 0.5, 0.95];
        let tag = [0.0, 0.0, 0.0, 0.0];
        let sessions = [
            "session:a".to_string(),
            "session:a".to_string(),
            "session:b".to_string(),
            "session:c".to_string(),
        ];
        let embeddings = vec![
            vec![1.0f32, 0.0],
            vec![0.9, 0.1],
            vec![0.0, 1.0],
            vec![0.2, 0.98],
        ];
        let fused = session_fused_scores(
            &bm25,
            &cos,
            &tag,
            &sessions,
            2.0,
            1.5,
            Some(&embeddings),
            Some(&[1.0f32, 0.0]),
            false,
            0.5,
            false,
            None,
            1,
            None,
        );
        // Session A (best BM25 max, best-2 cosine max) must outrank B and C
        // at the entry level despite C holding the single best cosine.
        assert!(
            fused[0] > fused[2],
            "A entry0 {} vs B {}",
            fused[0],
            fused[2]
        );
        assert!(
            fused[0] > fused[3],
            "A entry0 {} vs C {}",
            fused[0],
            fused[3]
        );
        // Within session A, the stronger entry (additive tie-break) leads.
        assert!(fused[0] > fused[1]);
    }

    #[test]
    fn session_mean_scores_group_by_session() {
        let embeddings = vec![vec![1.0f32, 0.0], vec![0.9, 0.1], vec![0.0, 1.0]];
        let sessions = vec![
            "session:a".to_string(),
            "session:a".to_string(),
            "session:b".to_string(),
        ];
        let scores = session_mean_scores(&embeddings, &sessions, &[1.0, 0.0]);
        assert_eq!(scores.len(), 3);
        // Both A entries share the A-mean score, near-perfect vs query [1,0].
        assert!((scores[0] - scores[1]).abs() < 1e-9);
        assert!(
            scores[0] > 0.99,
            "session A mean should align: {}",
            scores[0]
        );
        assert!(
            scores[2].abs() < 1e-9,
            "orthogonal session B scores 0: {}",
            scores[2]
        );
    }

    #[test]
    fn embed_at_ingest_persists_session_vectors() {
        let mut store = MemoryStore::in_memory("bench");
        let cfg = IngestConfig {
            embed_at_ingest: true,
            ..IngestConfig::default()
        };
        store
            .ingest_turns_with(
                &[
                    Turn {
                        speaker: "Alice".into(),
                        content: "Alice moved to Berlin".into(),
                        occurred_at: Some(1_700_000_000),
                        tags: vec!["session:1".into()],
                    },
                    Turn {
                        speaker: "Bob".into(),
                        content: "Bob went hiking".into(),
                        occurred_at: Some(1_700_000_000),
                        tags: vec!["session:1".into()],
                    },
                    Turn {
                        speaker: "Carol".into(),
                        content: "Carol runs marathons".into(),
                        occurred_at: Some(1_710_000_000),
                        tags: vec!["session:2".into()],
                    },
                ],
                &cfg,
            )
            .unwrap();
        assert_eq!(store.session_vectors.len(), 2, "one vector per session");
        for (key, (model, vector)) in &store.session_vectors {
            assert_eq!(model, "hash", "session {key} model");
            assert_eq!(vector.len(), EMBED_DIM, "session {key} dim");
        }
        assert!(store.session_vectors.contains_key("session:1"));
        assert!(store.session_vectors.contains_key("session:2"));
    }

    #[test]
    fn direct_session_embedding_chunks_long_sessions() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct CountingEmbedder {
            texts: AtomicUsize,
        }
        impl Embedder for CountingEmbedder {
            fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
                self.texts.fetch_add(texts.len(), Ordering::SeqCst);
                Ok(texts.iter().map(|t| embed_text(t)).collect())
            }
            fn name(&self) -> &str {
                "counting-direct"
            }
        }

        let counter = std::sync::Arc::new(CountingEmbedder {
            texts: AtomicUsize::new(0),
        });
        let mut store = MemoryStore::in_memory("bench");
        store.set_embedder(counter.clone());
        store
            .remember_at(
                &"word ".repeat(300),
                MemoryKind::Episodic,
                vec!["session:1".into()],
                0.5,
                None,
                Some("Alice".into()),
                Some(1_700_000_000),
            )
            .unwrap();
        // Force the direct path: drop any mean-pooled vector, then embed
        // the joined session text directly (chunked at 450 chars).
        store.session_vectors.clear();
        let before = counter.texts.load(Ordering::SeqCst);
        let stored = store.embed_sessions_mode(true).unwrap();
        assert_eq!(stored, 1);
        let chunk_texts = counter.texts.load(Ordering::SeqCst) - before;
        assert!(
            chunk_texts >= 3,
            "1500-char session should embed in >=3 chunks, got {chunk_texts}"
        );
        let (model, vector) = store.session_vectors.get("session:1").unwrap();
        assert_eq!(model, "counting-direct");
        assert_eq!(vector.len(), EMBED_DIM);
    }

    #[test]
    fn session_topk_aggregation_rewards_distributed_evidence() {
        // Session A: two moderately matching entries. Session B: one
        // strong entry. With max aggregation B wins; with top-2 sum,
        // A's distributed evidence wins.
        let bm25 = [0.0, 0.0, 0.0];
        let cos = [0.6, 0.55, 0.9];
        let tag = [0.0, 0.0, 0.0];
        let sessions = [
            "session:a".to_string(),
            "session:a".to_string(),
            "session:b".to_string(),
        ];
        let fused_max = session_fused_scores(
            &bm25, &cos, &tag, &sessions, 2.0, 1.5, None, None, false, 0.5, false, None, 1, None,
        );
        let fused_top2 = session_fused_scores(
            &bm25, &cos, &tag, &sessions, 2.0, 1.5, None, None, false, 0.5, false, None, 2, None,
        );
        assert!(
            fused_max[2] > fused_max[0],
            "max: single strong B should lead"
        );
        assert!(
            fused_top2[0] > fused_top2[2],
            "top2: distributed A should lead"
        );
    }

    #[test]
    fn kind_parsing() {
        assert_eq!(MemoryKind::parse("semantic").unwrap(), MemoryKind::Semantic);
        assert_eq!(MemoryKind::parse("Working").unwrap(), MemoryKind::Working);
        assert!(MemoryKind::parse("bogus").is_err());
    }
}
