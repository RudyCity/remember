//! Append-only audit log per tenant: every mutation dispatched through the
//! MCP server (or explicitly via the library) is recorded as one JSON line
//! under `<tenants-root>/audit/tenants/<tenant>.jsonl`:
//!
//! ```json
//! {"ts":1773600000,"seq":1,"tool":"remember_add","tenant":"alice","entry_id":"m_...","change":"created","args":{...}}
//! ```
//!
//! Design:
//! - **Append-only JSONL**: one `write_all` per event, file opened per
//!   append, so a crashed process leaves a complete prefix — no torn lines
//!   (a line is either fully written or absent).
//! - **Sequence numbers** continue across restarts by reading the last
//!   line's `seq` on first use per process.
//! - Replay: `replay` reconstructs a tenant store from a full audit log
//!   (used by tests and useful for disaster recovery: the log is a
//!   superset of every store mutation).

use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

pub type Result<T> = crate::memory::Result<T>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEvent {
    /// Unix seconds when the mutation happened.
    pub ts: i64,
    /// Monotonic per-tenant sequence number (continues across restarts).
    pub seq: u64,
    /// Tool name or "cli:<command>" for library-level calls.
    pub tool: String,
    pub tenant: String,
    /// Affected entry id when known (add: the new id; forget: the deleted
    /// id; supersede: the old id). Absent for operations that touch many
    /// entries (consolidate/reflect list their sources in `extra`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_id: Option<String>,
    /// created | superseded | deleted
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<String>,
    /// Free-form detail (e.g. consolidation sources, prune counts).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra: Option<serde_json::Value>,
}

pub(crate) fn audit_dir(root: &Path) -> PathBuf {
    // Legacy logs in audit/ may contain other tenants' data or credentials.
    root.join("audit").join("tenants")
}

pub(crate) fn tenant_log_path(root: &Path, tenant: &str) -> Result<PathBuf> {
    crate::tenant::validate_tenant_id(tenant)?;
    Ok(audit_dir(root).join(format!("{}.jsonl", tenant)))
}

/// Test-only lock so tests that toggle `REMEMBER_AUDIT` never run in
/// parallel with tests that read it (env vars are process-global).
#[cfg(test)]
pub(crate) static AUDIT_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Highest `seq` in an audit log, or 0 when the file is missing/empty.
fn last_seq(path: &Path) -> Result<u64> {
    let mut file = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e.into()),
    };
    let mut start = file.metadata()?.len();
    let mut chunks = Vec::new();
    let mut saw_content = false;
    while start != 0 {
        let len = start.min(4096);
        start -= len;
        file.seek(SeekFrom::Start(start))?;
        let mut chunk = vec![0; len as usize];
        file.read_exact(&mut chunk)?;
        let mut boundary = None;
        for (idx, &byte) in chunk.iter().enumerate().rev() {
            if saw_content && byte == b'\n' {
                boundary = Some(idx + 1);
                break;
            }
            saw_content |= !byte.is_ascii_whitespace();
        }
        if let Some(boundary) = boundary {
            chunk.drain(..boundary);
        }
        chunks.push(chunk);
        if boundary.is_some() {
            break;
        }
    }
    if !saw_content {
        return Ok(0);
    }
    let tail: Vec<u8> = chunks.into_iter().rev().flatten().collect();
    Ok(serde_json::from_slice::<AuditEvent>(&tail)?.seq)
}

/// Append-only audit writer. The file lock covers sequence assignment and append.
pub struct Auditor {
    root: PathBuf,
}

impl Auditor {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// Append one event; returns the sequence number assigned. The audit
    /// directory is created on demand. An audit failure is returned to the
    /// caller, which decides whether it is fatal (library default: not
    /// fatal for the mutation itself — the store save already succeeded).
    pub fn record(
        &self,
        tenant: &str,
        tool: &str,
        entry_id: Option<&str>,
        change: Option<&str>,
        extra: Option<serde_json::Value>,
    ) -> Result<u64> {
        let path = tenant_log_path(&self.root, tenant)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let _lock = crate::memory::StoreLock::acquire(&path)?;
        let seq = last_seq(&path)?
            .checked_add(1)
            .ok_or("audit sequence overflow")?;
        let event = AuditEvent {
            ts: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0),
            seq,
            tool: tool.to_string(),
            tenant: tenant.to_string(),
            entry_id: entry_id.map(str::to_string),
            change: change.map(str::to_string),
            extra,
        };
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)?;
        let mut line = serde_json::to_string(&event)?;
        line.push('\n');
        file.write_all(line.as_bytes())?;
        file.flush()?;
        Ok(seq)
    }

    /// Read all events for a tenant, oldest first. Malformed lines are
    /// skipped (logged audit writes are append-only and crash-safe, but a
    /// manual edit may leave garbage).
    pub fn read(&self, tenant: &str) -> Result<Vec<AuditEvent>> {
        let path = tenant_log_path(&self.root, tenant)?;
        if !path.exists() {
            return Ok(Vec::new());
        }
        let raw = fs::read_to_string(path)?;
        Ok(raw
            .lines()
            .filter(|l| !l.trim().is_empty())
            .filter_map(|l| serde_json::from_str::<AuditEvent>(l).ok())
            .collect())
    }
}

/// Replay an audit log into a fresh store: applies adds/supersedes/forgets
/// in sequence order. Consolidation/reflect events are skipped (their
/// effects are already captured by the supersede/add events they produced).
///
/// A replayed store mints new ids, so old-id references (supersede/forget)
/// are resolved through an id→id map built as adds are applied: the map keys
/// are the recorded entry ids, values are the replayed ids. Events whose
/// ids are unknown to the map are skipped (the corresponding add was not in
/// the log window).
pub fn replay(store: &mut crate::memory::MemoryStore, events: &[AuditEvent]) -> Result<usize> {
    let mut applied = 0usize;
    // id recorded in the log → id in the replayed store
    let mut id_map: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for event in events {
        match (event.tool.as_str(), event.change.as_deref()) {
            ("remember_add" | "add", _) | ("cli:add", Some("created")) => {
                // Content lives in extra.content at record time.
                let content = event
                    .extra
                    .as_ref()
                    .and_then(|e| e.get("content"))
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("");
                if content.is_empty() {
                    continue;
                }
                let entry = store.remember(
                    content,
                    crate::memory::MemoryKind::Episodic,
                    vec![],
                    0.5,
                    None,
                )?;
                if let Some(recorded) = event.entry_id.as_deref() {
                    id_map.insert(recorded.to_string(), entry.id.clone());
                }
                applied += 1;
            }
            ("remember_supersede" | "supersede", _) => {
                let old = event
                    .extra
                    .as_ref()
                    .and_then(|e| e.get("old_id"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string)
                    .or_else(|| event.entry_id.clone());
                let new = event
                    .extra
                    .as_ref()
                    .and_then(|e| e.get("new_id"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string);
                let (Some(old), Some(new)) = (old, new) else {
                    continue;
                };
                let Some(old_mapped) = id_map.get(&old) else {
                    continue;
                };
                let Some(new_mapped) = id_map.get(&new) else {
                    continue;
                };
                if store.supersede(old_mapped, new_mapped)? {
                    applied += 1;
                }
            }
            ("remember_forget" | "forget", _) => {
                let Some(recorded) = event.entry_id.as_deref() else {
                    continue;
                };
                let Some(mapped) = id_map.get(recorded).cloned() else {
                    continue;
                };
                if store.forget(&mapped)? {
                    applied += 1;
                }
            }
            _ => {}
        }
    }
    Ok(applied)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(test: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "remember-audit-{test}-{}-{}",
            std::process::id(),
            nanos
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn audit_records_append_with_continuous_seq() {
        let root = temp_root("append");
        let auditor = Auditor::new(root.clone());

        let s1 = auditor
            .record("alice", "remember_add", Some("m_1"), Some("created"), None)
            .unwrap();
        let s2 = auditor
            .record(
                "alice",
                "remember_forget",
                Some("m_1"),
                Some("deleted"),
                None,
            )
            .unwrap();
        assert_eq!(s1, 1);
        assert_eq!(s2, 2, "seq continues within one process");

        // A second Auditor instance (fresh process simulation) continues
        // from the on-disk last line.
        let auditor2 = Auditor::new(root.clone());
        let s3 = auditor2
            .record(
                "alice",
                "remember_supersede",
                Some("m_2"),
                Some("superseded"),
                None,
            )
            .unwrap();
        assert_eq!(s3, 3, "seq must continue across restarts");

        let events = auditor2.read("alice").unwrap();
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].tool, "remember_add");
        assert_eq!(events[2].change.as_deref(), Some("superseded"));

        // Tenant isolation: separate file per tenant.
        auditor2
            .record("bob", "remember_add", Some("m_9"), Some("created"), None)
            .unwrap();
        assert_eq!(auditor2.read("alice").unwrap().len(), 3);
        assert_eq!(auditor2.read("bob").unwrap().len(), 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn audit_rejects_invalid_tenant() {
        let root = temp_root("invalid");
        let auditor = Auditor::new(root.clone());
        assert!(auditor
            .record("../evil", "remember_add", None, None, None)
            .is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn replay_rebuilds_a_supersede_history() {
        let root = temp_root("replay");
        let mut store = crate::memory::MemoryStore::in_memory("replay");
        let a = store
            .remember(
                "Alice lives in Berlin",
                crate::memory::MemoryKind::Semantic,
                vec![],
                0.8,
                None,
            )
            .unwrap();
        let b = store
            .remember(
                "Alice lives in Munich",
                crate::memory::MemoryKind::Semantic,
                vec![],
                0.8,
                None,
            )
            .unwrap();
        store.supersede(&a.id, &b.id).unwrap();
        store.forget(&b.id).unwrap();

        // Build an audit log the way the server dispatcher would.
        let auditor = Auditor::new(root.clone());
        auditor
            .record(
                "alice",
                "remember_add",
                Some(&a.id),
                Some("created"),
                Some(serde_json::json!({"content": "Alice lives in Berlin"})),
            )
            .unwrap();
        auditor
            .record(
                "alice",
                "remember_add",
                Some(&b.id),
                Some("created"),
                Some(serde_json::json!({"content": "Alice lives in Munich"})),
            )
            .unwrap();
        auditor
            .record(
                "alice",
                "remember_supersede",
                Some(&a.id),
                Some("superseded"),
                Some(serde_json::json!({"old_id": a.id, "new_id": b.id})),
            )
            .unwrap();
        auditor
            .record(
                "alice",
                "remember_forget",
                Some(&b.id),
                Some("deleted"),
                None,
            )
            .unwrap();

        // Replay into a fresh store.
        let mut fresh = crate::memory::MemoryStore::in_memory("fresh");
        let applied = replay(&mut fresh, &auditor.read("alice").unwrap()).unwrap();
        assert_eq!(applied, 4);
        // The two adds landed; the forget removed the Munich entry.
        assert_eq!(fresh.len(), 1);
        assert!(fresh
            .list(None, 10)
            .iter()
            .any(|e| e.content == "Alice lives in Berlin"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn store_level_audit_captures_cli_and_stdio_paths() {
        // REMEMBER_AUDIT=1 makes every MemoryStore mutation append to the
        // audit log next to the store file — this covers CLI invocations,
        // the stdio MCP server, and Rune scripts (anything that mutates a
        // store), not just the HTTP dispatcher.
        // Serialise env access against the other audit tests.
        let _guard = AUDIT_ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let previous = std::env::var("REMEMBER_AUDIT").ok();
        std::env::set_var("REMEMBER_AUDIT", "1");
        let dir = temp_root("store-level");
        let path = dir.join("memory.json");
        {
            let mut store = crate::memory::MemoryStore::load(&path, "test-agent").unwrap();
            let a = store
                .remember(
                    "first entry",
                    crate::memory::MemoryKind::Semantic,
                    vec![],
                    0.5,
                    None,
                )
                .unwrap();
            let b = store
                .remember(
                    "second entry",
                    crate::memory::MemoryKind::Semantic,
                    vec![],
                    0.5,
                    None,
                )
                .unwrap();
            store.supersede(&a.id, &b.id).unwrap();
            store.forget(&b.id).unwrap();
        }
        std::env::remove_var("REMEMBER_AUDIT");

        // The log sits in <store-dir>/audit/<REMEMBER_TENANT>.jsonl (unset
        // tenant → "default").
        let auditor = Auditor::new(dir.clone());
        let events = auditor.read("default").unwrap();
        let tools: Vec<&str> = events.iter().map(|e| e.tool.as_str()).collect();
        assert_eq!(
            tools,
            vec!["add", "add", "supersede", "forget"],
            "{tools:?}"
        );
        assert_eq!(events[0].change.as_deref(), Some("created"));
        assert_eq!(
            events[0]
                .extra
                .as_ref()
                .and_then(|e| e.get("content"))
                .and_then(serde_json::Value::as_str),
            Some("first entry")
        );
        assert_eq!(events[2].change.as_deref(), Some("superseded"));

        // With the env var unset, no audit file is created.
        let dir2 = temp_root("store-level-off");
        let path2 = dir2.join("memory.json");
        {
            let mut store = crate::memory::MemoryStore::load(&path2, "test-agent").unwrap();
            store
                .remember(
                    "quiet entry",
                    crate::memory::MemoryKind::Semantic,
                    vec![],
                    0.5,
                    None,
                )
                .unwrap();
        }
        assert!(
            !dir2.join("audit").exists(),
            "audit must stay off by default"
        );
        match previous {
            Some(value) => std::env::set_var("REMEMBER_AUDIT", value),
            None => std::env::remove_var("REMEMBER_AUDIT"),
        }
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&dir2);
    }
}
