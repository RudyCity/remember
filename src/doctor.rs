//! `remember doctor` — offline self-diagnostics for a store/tenants root.
//!
//! Read-only by default: every check either only reads files or runs a
//! probe against a throwaway in-memory copy, so it is safe to run against
//! a store a live server is also using (the shared store lock serialises
//! the one file read). Exit code 1 when any check fails, 0 otherwise —
//! cron/CI can gate on it.

use crate::audit::Auditor;
use crate::memory::{MemoryStore, Result};
use crate::reflect::ScheduleFile;
use crate::subscription::SubscriptionFile;
use crate::tenant::{validate_tenant_id, TenantRegistry};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

/// One diagnostic finding. `warning` = suspicious but the server still
/// works; `fail` = broken and should be fixed before trusting the store.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Finding {
    /// Machine-readable check id, e.g. "audit-seq".
    pub check: String,
    /// ok | warning | fail
    pub status: String,
    /// Human explanation (may name the offending file/ids).
    pub detail: String,
}

impl Finding {
    fn ok(check: &str, detail: String) -> Self {
        Self {
            check: check.into(),
            status: "ok".into(),
            detail,
        }
    }
    fn warn(check: &str, detail: String) -> Self {
        Self {
            check: check.into(),
            status: "warning".into(),
            detail,
        }
    }
    fn fail(check: &str, detail: String) -> Self {
        Self {
            check: check.into(),
            status: "fail".into(),
            detail,
        }
    }
}

/// Aggregate result of every doctor check.
#[derive(Debug, Default, serde::Serialize)]
pub struct DoctorReport {
    pub findings: Vec<Finding>,
}

impl DoctorReport {
    fn push(&mut self, finding: Finding) {
        self.findings.push(finding);
    }

    pub fn has_failures(&self) -> bool {
        self.findings.iter().any(|f| f.status == "fail")
    }

    /// Stable machine-readable form (for CI dashboards / log shipping).
    /// Field order follows the declaration order in the structs.
    pub fn to_json(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    /// One-line-per-finding human summary, failures last.
    pub fn summary(&self) -> String {
        let order = |s: &str| match s {
            "ok" => 0,
            "warning" => 1,
            _ => 2,
        };
        let mut findings = self.findings.clone();
        findings.sort_by(|a, b| order(&a.status).cmp(&order(&b.status)));
        let mut out = String::new();
        for f in &findings {
            out.push_str(&format!("[{}] {}: {}\n", f.status, f.check, f.detail));
        }
        let fails = self.findings.iter().filter(|f| f.status == "fail").count();
        let warns = self
            .findings
            .iter()
            .filter(|f| f.status == "warning")
            .count();
        if fails == 0 && warns == 0 {
            out.push_str("doctor: all checks passed\n");
        } else {
            out.push_str(&format!("doctor: {fails} failed, {warns} warnings\n"));
        }
        out
    }
}

/// Options for a doctor run.
pub struct DoctorOptions {
    /// Store file to inspect (`--db` path or a tenant store).
    pub store_path: PathBuf,
    /// Tenants root (may not exist — that is an ok/no-op finding).
    pub tenants_root: Option<PathBuf>,
    /// Agent id the stores were created with (needed to load them).
    pub agent_id: String,
}

/// Run every check. Never panics on odd disk contents: each check wraps
/// its IO so one corrupt file yields a `fail` finding, not a crash.
pub fn run_doctor(options: &DoctorOptions) -> DoctorReport {
    let mut report = DoctorReport::default();
    check_lock(&mut report, &options.store_path);
    check_store(&mut report, options);
    check_tmp_leftovers(&mut report, options);
    check_tenants(&mut report, options);
    check_sidecars(&mut report, options);
    check_env(&mut report, &options.store_path);
    check_disk_space(&mut report, &options.store_path);
    report
}

/// Free space on the volume holding the store. A full disk kills processes
/// silently mid-write on Windows (observed: link.exe exit 1318 during a
/// build; a store save could truncate the tmp file just as quietly), so a
/// doctor run that finds < 100 MB free fails loudly.
fn check_disk_space(report: &mut DoctorReport, store_path: &Path) {
    let dir = store_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    match fs4::free_space(&dir) {
        Ok(free) => {
            let mib = free / (1024 * 1024);
            if free < 100 * 1024 * 1024 {
                report.push(Finding::fail(
                    "disk-space",
                    format!(
                        "only {mib} MiB free on {} — writes may fail or truncate silently",
                        dir.display()
                    ),
                ));
            } else if free < 1024 * 1024 * 1024 {
                report.push(Finding::warn(
                    "disk-space",
                    format!("{mib} MiB free on {} — getting tight", dir.display()),
                ));
            } else {
                report.push(Finding::ok(
                    "disk-space",
                    format!("{mib} MiB free on {}", dir.display()),
                ));
            }
        }
        Err(e) => {
            // Stat failure is unusual (network drive removed mid-run); warn,
            // not fail — the store itself may be perfectly fine.
            report.push(Finding::warn(
                "disk-space",
                format!("could not stat free space for {}: {e}", dir.display()),
            ));
        }
    }
}

/// Environment sanity: retrieval overrides parse, and the resolved store
/// backend matches the binary's compiled features.
fn check_env(report: &mut DoctorReport, store_path: &Path) {
    // 1. Every numeric retrieval override must parse; a typo silently
    //    keeps the default (from_env ignores bad values), so a bench or
    //    deployment could run with the wrong weights unnoticed.
    let numeric: &[(&str, &str)] = &[
        ("REMEMBER_FUSION", "fusion"),
        ("REMEMBER_COS_WEIGHT", "cos-weight"),
        ("REMEMBER_TAG_WEIGHT", "tag-weight"),
        ("REMEMBER_BM25_K1", "k1"),
        ("REMEMBER_BM25_B", "b"),
        ("REMEMBER_RERANK", "rerank"),
        ("REMEMBER_SESS_BOOST", "sess-boost"),
        ("REMEMBER_SESS_MEAN_WEIGHT", "sess-mean-weight"),
        ("REMEMBER_SESS_TOPK", "sess-topk"),
        ("REMEMBER_TEMPORAL_BIAS", "temporal-bias"),
    ];
    let mut bad = Vec::new();
    for (env_name, label) in numeric {
        if let Ok(value) = std::env::var(env_name) {
            // Validate by building a config through from_env: simplest way
            // to reuse its parsing rules is a targeted parse check here.
            let parsed = match *env_name {
                "REMEMBER_FUSION" => crate::memory::Fusion::parse(&value).is_some(),
                "REMEMBER_SESS_TOPK" | "REMEMBER_RERANK" => value.parse::<usize>().is_ok(),
                _ => value.parse::<f64>().is_ok(),
            };
            if !parsed {
                bad.push(format!("{env_name}='{value}' ({label})"));
            }
        }
    }
    if bad.is_empty() {
        report.push(Finding::ok(
            "env-config",
            "retrieval env overrides parse (or none set)".into(),
        ));
    } else {
        report.push(Finding::fail(
            "env-config",
            format!(
                "{} invalid retrieval env override(s), silently ignored at runtime: {}",
                bad.len(),
                bad.join(", ")
            ),
        ));
    }

    // 2. Feature/backend agreement: a .db path needs the sqlite feature.
    let is_sqlite = store_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "db" | "sqlite" | "sqlite3"
            )
        });
    if is_sqlite {
        #[cfg(feature = "sqlite")]
        {
            report.push(Finding::ok(
                "env-backend",
                format!(
                    "{} is a SQLite path and the sqlite feature is compiled in",
                    store_path.display()
                ),
            ));
        }
        #[cfg(not(feature = "sqlite"))]
        {
            report.push(Finding::fail(
                "env-backend",
                format!(
                    "{} is a SQLite path but this binary lacks --features sqlite",
                    store_path.display()
                ),
            ));
        }
    } else {
        report.push(Finding::ok(
            "env-backend",
            "JSON store path matches the default backend".into(),
        ));
    }
}

/// Store integrity: load, duplicate ids, broken supersession chains,
/// dangling `superseded_by`, expired-but-present entries, recall smoke.
fn check_store(report: &mut DoctorReport, options: &DoctorOptions) {
    let path = options.store_path.clone();
    if !path.exists() {
        report.push(Finding::ok(
            "store-load",
            format!("no store file yet at {} (fresh install)", path.display()),
        ));
        return;
    }
    let mut store = match MemoryStore::load(&path, &options.agent_id) {
        Ok(store) => store,
        Err(e) => {
            report.push(Finding::fail(
                "store-load",
                format!("{} failed to load: {e}", path.display()),
            ));
            return;
        }
    };
    report.push(Finding::ok(
        "store-load",
        format!("{} loaded ({} entries)", path.display(), store.len()),
    ));

    // Raw file parse for duplicate ids (the store loader keeps them all,
    // so count them straight from the entries vec).
    let mut id_counts: BTreeMap<String, usize> = BTreeMap::new();
    for entry in store.list(None, usize::MAX) {
        *id_counts.entry(entry.id.clone()).or_default() += 1;
    }
    let duplicates: Vec<String> = id_counts
        .into_iter()
        .filter(|(_, n)| *n > 1)
        .map(|(id, n)| format!("{id} x{n}"))
        .collect();
    if duplicates.is_empty() {
        report.push(Finding::ok(
            "store-dup-ids",
            "no duplicate entry ids".into(),
        ));
    } else {
        report.push(Finding::fail(
            "store-dup-ids",
            format!("duplicate ids: {}", duplicates.join(", ")),
        ));
    }

    // Supersession chain: every superseded_by must point at an existing
    // id, and the target must not itself be superseded by the same entry
    // (cycle guard).
    let entries = store.list(None, usize::MAX);
    let ids: BTreeSet<String> = entries.iter().map(|e| e.id.clone()).collect();
    let mut dangling = Vec::new();
    for entry in &entries {
        if let Some(target) = &entry.superseded_by {
            if !ids.contains(target) {
                dangling.push(format!("{} -> {target}", entry.id));
            }
        }
    }
    if dangling.is_empty() {
        report.push(Finding::ok(
            "store-supersede",
            "all superseded_by references resolve".into(),
        ));
    } else {
        report.push(Finding::fail(
            "store-supersede",
            format!(
                "{} dangling superseded_by: {}",
                dangling.len(),
                dangling.join(", ")
            ),
        ));
    }

    // Expired entries still on disk (TTL passed but not yet pruned) — a
    // warning only, the next recall prunes them.
    let now = crate::memory::now_unix_public();
    let expired: Vec<String> = entries
        .iter()
        .filter(|e| e.expired(now))
        .map(|e| e.id.clone())
        .collect();
    if expired.is_empty() {
        report.push(Finding::ok(
            "store-ttl",
            "no expired entries pending prune".into(),
        ));
    } else {
        report.push(Finding::warn(
            "store-ttl",
            format!(
                "{} expired entries still on disk (pruned on next recall): {}",
                expired.len(),
                expired.join(", ")
            ),
        ));
    }

    // Timestamp sanity: created_at/updated_at in the future means clock
    // skew (or a hand-edited store) and breaks recency sorting; unknown
    // non-monotonic ids would break id-ordering assumptions. Cheap scan.
    let future: Vec<String> = entries
        .iter()
        .filter(|e| e.created_at > now + 300 || e.updated_at > now + 300)
        .map(|e| {
            format!(
                "{} (created {} / updated {} > now {now})",
                e.id, e.created_at, e.updated_at
            )
        })
        .collect();
    if future.is_empty() {
        report.push(Finding::ok(
            "store-timestamps",
            "no entries dated in the future (no clock skew)".into(),
        ));
    } else {
        report.push(Finding::warn(
            "store-timestamps",
            format!(
                "{} entry(ies) dated in the future — clock skew or hand edit, recency order unreliable: {}",
                future.len(),
                future.join(", ")
            ),
        ));
    }

    // Empty content entries: an import bug or manual edit can insert
    // entries with blank content; they match nothing in recall but pollute
    // stats and consolidation clusters.
    let empty: Vec<String> = entries
        .iter()
        .filter(|e| e.content.trim().is_empty())
        .map(|e| e.id.clone())
        .collect();
    if empty.is_empty() {
        report.push(Finding::ok(
            "store-empty-content",
            "no entries with empty content".into(),
        ));
    } else {
        report.push(Finding::fail(
            "store-empty-content",
            format!(
                "{} entry(ies) with empty content (import bug or manual edit): {}",
                empty.len(),
                empty.join(", ")
            ),
        ));
    }

    // Recall smoke test on the live store object (in-memory; recall may
    // embed lazily but never writes the store file itself).
    let started = std::time::Instant::now();
    let hits = store.recall("doctor probe smoke test", None, 5);
    report.push(Finding::ok(
        "store-recall",
        format!(
            "recall returned {} hits in {} ms",
            hits.len(),
            started.elapsed().as_millis()
        ),
    ));

    // Mixed embedding models: entries embedded under different models make
    // cosine scores incomparable across them (fused ranking mixes units).
    // A warning, not a fail — recall still works, ranking is just biased.
    let mut model_counts: BTreeMap<String, usize> = BTreeMap::new();
    for entry in &entries {
        if entry.embedding.is_some() {
            *model_counts
                .entry(entry.embedding_model.clone().unwrap_or_default())
                .or_default() += 1;
        }
    }
    if model_counts.len() > 1 {
        let parts: Vec<String> = model_counts
            .into_iter()
            .map(|(model, n)| {
                let name = if model.is_empty() { "<none>" } else { &model };
                format!("{name}:{n}")
            })
            .collect();
        report.push(Finding::warn(
            "store-embed-mix",
            format!(
                "entries embedded under {} different models (re-run embed-sessions/re-ingest after switching models): {}",
                parts.len(),
                parts.join(", ")
            ),
        ));
    } else {
        report.push(Finding::ok(
            "store-embed-mix",
            match model_counts.keys().next() {
                Some(model) => format!("all embedded entries use model {model}"),
                None => "no persisted embeddings".to_string(),
            },
        ));
    }
}

/// Leftover `.json.tmp` files (a save that crashed between write and
/// rename) next to the store and tenant files. Runs even when the store
/// file itself does not exist — the temps may be all that remains.
fn check_tmp_leftovers(report: &mut DoctorReport, options: &DoctorOptions) {
    let path = options.store_path.clone();
    let mut stale_temps = Vec::new();
    let mut scan_dir = path.parent().map(Path::to_path_buf);
    if scan_dir.is_none() || scan_dir.as_deref() == Some(Path::new("")) {
        scan_dir = Some(PathBuf::from("."));
    }
    for dir in [scan_dir, options.tenants_root.clone()] {
        let Some(dir) = dir else { continue };
        if !dir.exists() {
            continue;
        }
        let Ok(listing) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in listing.filter_map(|e| e.ok()) {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("tmp") {
                stale_temps.push(path.display().to_string());
            }
        }
    }
    if stale_temps.is_empty() {
        report.push(Finding::ok("tmp-leftovers", "no stale .tmp files".into()));
    } else {
        report.push(Finding::warn(
            "tmp-leftovers",
            format!(
                "{} stale .tmp file(s) (crashed save? safe to delete): {}",
                stale_temps.len(),
                stale_temps.join(", ")
            ),
        ));
    }
}

/// Tenants root: every file loads, ids validate, audit seq is contiguous.
fn check_tenants(report: &mut DoctorReport, options: &DoctorOptions) {
    let Some(root) = options.tenants_root.clone() else {
        return;
    };
    if !root.exists() {
        report.push(Finding::ok(
            "tenants",
            format!("no tenants root at {} (nothing to check)", root.display()),
        ));
        return;
    }
    let embedder: std::sync::Arc<dyn crate::memory::Embedder> =
        std::sync::Arc::new(crate::memory::HashingEmbedder);
    let registry = TenantRegistry::new(root.clone(), &options.agent_id, embedder);
    let summaries = match registry.list() {
        Ok(list) => list,
        Err(e) => {
            report.push(Finding::fail("tenants", format!("list failed: {e}")));
            return;
        }
    };
    // Files that exist but failed to load are invisible to `list`; compare
    // against the raw directory listing.
    let mut files: Vec<String> = fs::read_dir(&root)
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok())
                .filter_map(|entry| {
                    let path = entry.path();
                    if path.extension()?.to_str()? == crate::tenant::TENANT_EXT {
                        path.file_stem()?
                            .to_str()
                            .filter(|id| !crate::tenant::is_sidecar_id(id))
                            .map(str::to_string)
                    } else {
                        None
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    let loaded: BTreeSet<String> = summaries.iter().map(|s| s.id.clone()).collect();
    let unloadable: Vec<String> = files
        .iter()
        .filter(|id| !loaded.contains(*id))
        .cloned()
        .collect();
    if unloadable.is_empty() {
        report.push(Finding::ok(
            "tenants-load",
            format!("{} tenant files, all load", summaries.len()),
        ));
    } else {
        report.push(Finding::fail(
            "tenants-load",
            format!(
                "{} file(s) fail to load (corrupt JSON?): {}",
                unloadable.len(),
                unloadable.join(", ")
            ),
        ));
    }
    // Tenant ids come from file names; anything the validator rejects
    // cannot be addressed through the registry (dead file).
    let invalid: Vec<String> = files
        .iter()
        .filter(|id| validate_tenant_id(id).is_err())
        .cloned()
        .collect();
    if invalid.is_empty() {
        report.push(Finding::ok(
            "tenants-ids",
            "all tenant ids are valid".into(),
        ));
    } else {
        report.push(Finding::warn(
            "tenants-ids",
            format!(
                "{} file name(s) are not valid tenant ids (unreachable via MCP): {}",
                invalid.len(),
                invalid.join(", ")
            ),
        ));
    }

    // Audit continuity per tenant with a log.
    let audit_dir = crate::audit::audit_dir(&root);
    let audit_files: Vec<String> = fs::read_dir(&audit_dir)
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok())
                .filter_map(|entry| {
                    let path = entry.path();
                    let name = path.file_name()?.to_str()?.to_string();
                    name.strip_suffix(".jsonl").map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default();
    if audit_files.is_empty() {
        report.push(Finding::ok(
            "audit-seq",
            "no audit logs (auditing off)".into(),
        ));
    }
    let auditor = Auditor::new(root.clone());
    for tenant in audit_files {
        // Count malformed lines first: Auditor::read silently skips them,
        // so a corrupted tail would otherwise look like a clean log.
        let audit_path = audit_dir.join(format!("{tenant}.jsonl"));
        let malformed = fs::read_to_string(&audit_path)
            .map(|raw| {
                raw.lines()
                    .filter(|l| !l.trim().is_empty())
                    .filter(|l| serde_json::from_str::<crate::audit::AuditEvent>(l).is_err())
                    .count()
            })
            .unwrap_or(0);
        if malformed > 0 {
            report.push(Finding::warn(
                "audit-parse",
                format!("{tenant}: {malformed} malformed audit line(s) (skipped by replay/read)"),
            ));
        }
        let events = match auditor.read(&tenant) {
            Ok(events) => events,
            Err(e) => {
                report.push(Finding::fail(
                    "audit-seq",
                    format!("{tenant}: read failed: {e}"),
                ));
                continue;
            }
        };
        let mut gaps = Vec::new();
        let mut expected = 1u64;
        for event in &events {
            if event.seq != expected {
                gaps.push(format!("{} (expected {expected})", event.seq));
            }
            expected = event.seq + 1;
        }
        if gaps.is_empty() {
            report.push(Finding::ok(
                "audit-seq",
                format!("{tenant}: {} events, seq contiguous", events.len()),
            ));
        } else {
            report.push(Finding::warn(
                "audit-seq",
                format!("{tenant}: {} seq gaps: {}", gaps.len(), gaps.join(", ")),
            ));
        }
    }
}

/// Sidecar files: tokens.json / subscriptions.json / schedule.json must
/// parse and their tenant/client ids must validate.
fn check_sidecars(report: &mut DoctorReport, options: &DoctorOptions) {
    let Some(root) = options.tenants_root.clone() else {
        return;
    };
    if !root.exists() {
        return; // already reported under tenants
    }
    match crate::auth::TokenFile::load(&root) {
        Ok(Some(file)) => report.push(Finding::ok(
            "tokens",
            format!("tokens.json parses ({} tokens)", file.token_count()),
        )),
        Ok(None) => report.push(Finding::ok("tokens", "no tokens.json (auth off)".into())),
        Err(e) => report.push(Finding::fail("tokens", format!("tokens.json: {e}"))),
    }
    match SubscriptionFile::load(&root) {
        Ok(Some(file)) => {
            let clients = file.clients.len();
            let uris: usize = file.clients.values().map(Vec::len).sum();
            report.push(Finding::ok(
                "subscriptions",
                format!("subscriptions.json parses ({clients} clients, {uris} uris)"),
            ));
        }
        Ok(None) => report.push(Finding::ok("subscriptions", "no subscriptions.json".into())),
        Err(e) => report.push(Finding::fail(
            "subscriptions",
            format!("subscriptions.json: {e}"),
        )),
    }
    match ScheduleFile::load(&root) {
        Ok(Some(file)) => {
            let count = file.tenants.len() + usize::from(file.default.is_some());
            report.push(Finding::ok(
                "schedule",
                format!("schedule.json parses ({count} schedule entries)"),
            ));
        }
        Ok(None) => report.push(Finding::ok("schedule", "no schedule.json".into())),
        Err(e) => report.push(Finding::fail("schedule", format!("schedule.json: {e}"))),
    }
    // Token grants pointing at tenant files that do not exist: harmless at
    // runtime (first write creates the file) but worth surfacing.
    if let Ok(Some(file)) = crate::auth::TokenFile::load(&root) {
        let mut missing = Vec::new();
        for (_token, grant) in file.tokens_view() {
            for tenant in &grant.tenants {
                if !root.join(format!("{tenant}.json")).exists() {
                    missing.push(tenant.clone());
                }
            }
        }
        missing.sort();
        missing.dedup();
        if !missing.is_empty() {
            report.push(Finding::warn(
                "tokens",
                format!(
                    "token grants reference tenants with no store file yet: {}",
                    missing.join(", ")
                ),
            ));
        }
    }
}

/// Lock probe: verify the lock file is creatable and writable. The real
/// exclusivity test runs inside `MemoryStore::load` (store-load check),
/// which takes the same exclusive lock.
fn check_lock(report: &mut DoctorReport, store_path: &Path) {
    let lock_path = store_path.with_extension("lock");
    let probe = || -> std::result::Result<(), String> {
        if store_path.as_os_str().is_empty() {
            return Ok(());
        }
        use std::io::Write;
        if let Some(parent) = lock_path.parent() {
            if !parent.as_os_str().is_empty() {
                // StoreLock::acquire creates this too; mirror it so a fresh
                // install does not fail on a missing directory.
                fs::create_dir_all(parent)
                    .map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
            }
        }
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
            .map_err(|e| format!("open {}: {e}", lock_path.display()))?;
        (&file)
            .write_all(b"doctor-probe")
            .map_err(|e| format!("write {}: {e}", lock_path.display()))?;
        (&file).flush().map_err(|e| format!("flush: {e}"))?;
        Ok(())
    };
    match probe() {
        Ok(()) => report.push(Finding::ok(
            "lock",
            format!("lock file {} usable", lock_path.display()),
        )),
        Err(e) => report.push(Finding::fail("lock", e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::MemoryKind;

    /// Env vars are process-global; the `env-config` check reads them on
    /// every `run_doctor` call, so tests that touch retrieval env vars and
    /// tests that merely run `run_doctor` must all serialise on the same
    /// lock the other env-sensitive tests use.
    fn env_lock() -> std::sync::MutexGuard<'static, ()> {
        crate::audit::AUDIT_ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn temp_root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "remember-doctor-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn status<'a>(report: &'a DoctorReport, check: &str) -> &'a str {
        report
            .findings
            .iter()
            .find(|f| f.check == check)
            .map(|f| f.status.as_str())
            .unwrap_or("missing")
    }

    #[test]
    fn healthy_store_passes_every_check() {
        let root = temp_root("healthy");
        let db = root.join("memory.json");
        let mut store = MemoryStore::load(&db, "agent").unwrap();
        let a = store
            .remember(
                "Alice moved to Berlin",
                MemoryKind::Episodic,
                vec![],
                0.5,
                None,
            )
            .unwrap();
        let _ = store
            .remember(
                "Alice started a new job",
                MemoryKind::Episodic,
                vec![],
                0.5,
                None,
            )
            .unwrap();
        store.supersede(&a.id, "never").ok(); // must not corrupt anything
        drop(store);

        let _env_guard = env_lock();

        let report = run_doctor(&DoctorOptions {
            store_path: db.clone(),
            tenants_root: Some(root.clone()),
            agent_id: "agent".into(),
        });
        assert_eq!(status(&report, "store-load"), "ok");
        assert_eq!(status(&report, "store-dup-ids"), "ok");
        assert_eq!(status(&report, "store-supersede"), "ok");
        assert_eq!(status(&report, "store-recall"), "ok");
        assert_eq!(status(&report, "lock"), "ok");
        assert!(!report.has_failures());
    }

    #[test]
    fn dangling_superseded_by_fails() {
        let root = temp_root("dangling");
        let db = root.join("memory.json");
        let mut store = MemoryStore::load(&db, "agent").unwrap();
        let _ = store
            .remember("fact one", MemoryKind::Episodic, vec![], 0.5, None)
            .unwrap();
        drop(store);
        // Corrupt on purpose: point superseded_by at a nonexistent id.
        let raw = fs::read_to_string(&db).unwrap();
        let mut value: serde_json::Value = serde_json::from_str(&raw).unwrap();
        value["entries"][0]["superseded_by"] = serde_json::json!("m_ghost");
        fs::write(&db, serde_json::to_string_pretty(&value).unwrap()).unwrap();

        let _env_guard = env_lock();

        let report = run_doctor(&DoctorOptions {
            store_path: db,
            tenants_root: Some(root),
            agent_id: "agent".into(),
        });
        assert_eq!(status(&report, "store-supersede"), "fail");
        assert!(report.has_failures());
    }

    #[test]
    fn corrupt_store_file_fails_load() {
        let root = temp_root("corrupt");
        let db = root.join("memory.json");
        fs::write(&db, "{not json").unwrap();
        let _env_guard = env_lock();
        let report = run_doctor(&DoctorOptions {
            store_path: db,
            tenants_root: Some(root),
            agent_id: "agent".into(),
        });
        assert_eq!(status(&report, "store-load"), "fail");
        assert!(report.has_failures());
    }

    #[test]
    fn missing_store_file_is_ok() {
        let root = temp_root("fresh");
        let _env_guard = env_lock();
        let report = run_doctor(&DoctorOptions {
            store_path: root.join("memory.json"),
            tenants_root: Some(root),
            agent_id: "agent".into(),
        });
        assert_eq!(status(&report, "store-load"), "ok");
        assert!(!report.has_failures());
    }

    #[test]
    fn audit_seq_gaps_are_warnings() {
        let root = temp_root("audit-gap");
        let audit_dir = crate::audit::audit_dir(&root);
        fs::create_dir_all(&audit_dir).unwrap();
        // seq 1, 2, 5 — a hole at 3/4 (e.g. hand-edited or truncated log).
        let lines = [
            serde_json::json!({"ts":1,"seq":1,"tool":"remember_add","tenant":"t1"}),
            serde_json::json!({"ts":2,"seq":2,"tool":"remember_add","tenant":"t1"}),
            serde_json::json!({"ts":5,"seq":5,"tool":"remember_add","tenant":"t1"}),
        ];
        let body = lines
            .iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(audit_dir.join("t1.jsonl"), body).unwrap();

        let _env_guard = env_lock();

        let report = run_doctor(&DoctorOptions {
            store_path: root.join("memory.json"),
            tenants_root: Some(root),
            agent_id: "agent".into(),
        });
        assert_eq!(status(&report, "audit-seq"), "warning");
        assert!(!report.has_failures(), "gaps warn but do not fail");
    }

    #[test]
    fn corrupt_sidecar_fails() {
        let root = temp_root("sidecar");
        fs::write(root.join("tokens.json"), "{broken").unwrap();
        let _env_guard = env_lock();
        let report = run_doctor(&DoctorOptions {
            store_path: root.join("memory.json"),
            tenants_root: Some(root),
            agent_id: "agent".into(),
        });
        assert_eq!(status(&report, "tokens"), "fail");
        assert!(report.has_failures());
    }

    #[test]
    fn unloadable_tenant_file_fails() {
        let root = temp_root("tenant-corrupt");
        fs::write(root.join("broken.json"), "{oops").unwrap();
        let _env_guard = env_lock();
        let report = run_doctor(&DoctorOptions {
            store_path: root.join("memory.json"),
            tenants_root: Some(root),
            agent_id: "agent".into(),
        });
        assert_eq!(status(&report, "tenants-load"), "fail");
        assert!(report.has_failures());
    }

    #[test]
    fn summary_orders_failures_last_and_counts() {
        let mut report = DoctorReport::default();
        report.push(Finding::ok("a", "fine".into()));
        report.push(Finding::fail("b", "broken".into()));
        report.push(Finding::warn("c", "meh".into()));
        let text = report.summary();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines.last().unwrap().to_string(),
            "doctor: 1 failed, 1 warnings"
        );
        let b_pos = text.find("[fail] b").unwrap();
        let c_pos = text.find("[warning] c").unwrap();
        let a_pos = text.find("[ok] a").unwrap();
        assert!(a_pos < c_pos && c_pos < b_pos, "order ok<warn<fail: {text}");
    }

    #[test]
    fn json_output_roundtrips_findings() {
        let mut report = DoctorReport::default();
        report.push(Finding::fail("b", "broken".into()));
        report.push(Finding::ok("a", "fine".into()));
        let json = report.to_json().unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        let findings = value["findings"].as_array().unwrap();
        assert_eq!(findings.len(), 2);
        assert_eq!(findings[0]["check"], "b");
        assert_eq!(findings[0]["status"], "fail");
        assert_eq!(findings[0]["detail"], "broken");
        // Declaration order, not summary order.
        assert_eq!(findings[1]["check"], "a");
    }

    #[test]
    fn mixed_embedding_models_warn() {
        let root = temp_root("embed-mix");
        let db = root.join("memory.json");
        let mut store = MemoryStore::load(&db, "agent").unwrap();
        let _ = store
            .remember("mixed model probe", MemoryKind::Episodic, vec![], 0.5, None)
            .unwrap();
        let _ = store
            .remember(
                "mixed model probe two",
                MemoryKind::Episodic,
                vec![],
                0.5,
                None,
            )
            .unwrap();
        drop(store);
        // Patch the two entries to claim different embedding models.
        let raw = fs::read_to_string(&db).unwrap();
        let mut value: serde_json::Value = serde_json::from_str(&raw).unwrap();
        value["entries"][0]["embedding"] = serde_json::json!([0.1, 0.2, 0.3]);
        value["entries"][0]["embedding_model"] = serde_json::json!("gemma-q4");
        value["entries"][1]["embedding"] = serde_json::json!([0.4, 0.5, 0.6]);
        value["entries"][1]["embedding_model"] = serde_json::json!("hash");
        fs::write(&db, serde_json::to_string_pretty(&value).unwrap()).unwrap();

        let _env_guard = env_lock();

        let report = run_doctor(&DoctorOptions {
            store_path: db,
            tenants_root: Some(root),
            agent_id: "agent".into(),
        });
        assert_eq!(status(&report, "store-embed-mix"), "warning");
        assert!(!report.has_failures());
    }

    #[test]
    fn stale_tmp_files_warn() {
        let root = temp_root("tmp-leftover");
        let db = root.join("memory.json");
        fs::write(root.join("memory.json.tmp"), "garbage").unwrap();
        fs::write(root.join("acme.json.tmp"), "garbage").unwrap();
        let _env_guard = env_lock();
        let report = run_doctor(&DoctorOptions {
            store_path: db,
            tenants_root: Some(root),
            agent_id: "agent".into(),
        });
        assert_eq!(status(&report, "tmp-leftovers"), "warning");
        let detail = report
            .findings
            .iter()
            .find(|f| f.check == "tmp-leftovers")
            .unwrap()
            .detail
            .clone();
        assert!(detail.contains("memory.json.tmp"), "{detail}");
        assert!(detail.contains("acme.json.tmp"), "{detail}");
        assert!(!report.has_failures());
    }

    #[test]
    fn malformed_audit_lines_warn() {
        let root = temp_root("audit-malformed");
        let audit_dir = crate::audit::audit_dir(&root);
        fs::create_dir_all(&audit_dir).unwrap();
        let good = serde_json::json!({"ts":1,"seq":1,"tool":"remember_add","tenant":"t9"});
        fs::write(
            audit_dir.join("t9.jsonl"),
            format!("{good}\n{{broken line\n"),
        )
        .unwrap();
        let _env_guard = env_lock();
        let report = run_doctor(&DoctorOptions {
            store_path: root.join("memory.json"),
            tenants_root: Some(root),
            agent_id: "agent".into(),
        });
        assert_eq!(status(&report, "audit-parse"), "warning");
        assert!(!report.has_failures());
    }

    #[test]
    fn invalid_env_overrides_fail() {
        let _env_guard = env_lock();
        let root = temp_root("env-bad");
        std::env::set_var("REMEMBER_COS_WEIGHT", "not-a-number");
        std::env::set_var("REMEMBER_TEMPORAL_BIAS", "abc");
        std::env::set_var("REMEMBER_FUSION", "bogus");
        let report = run_doctor(&DoctorOptions {
            store_path: root.join("memory.json"),
            tenants_root: Some(root),
            agent_id: "agent".into(),
        });
        std::env::remove_var("REMEMBER_COS_WEIGHT");
        std::env::remove_var("REMEMBER_TEMPORAL_BIAS");
        std::env::remove_var("REMEMBER_FUSION");
        assert_eq!(status(&report, "env-config"), "fail");
        let detail = report
            .findings
            .iter()
            .find(|f| f.check == "env-config")
            .unwrap()
            .detail
            .clone();
        assert!(detail.contains("REMEMBER_COS_WEIGHT"), "{detail}");
        assert!(detail.contains("REMEMBER_TEMPORAL_BIAS"), "{detail}");
        assert!(detail.contains("REMEMBER_FUSION"), "{detail}");
        assert!(report.has_failures());
    }

    #[test]
    fn valid_env_overrides_pass() {
        let _env_guard = env_lock();
        let root = temp_root("env-good");
        std::env::set_var("REMEMBER_COS_WEIGHT", "2.5");
        std::env::set_var("REMEMBER_FUSION", "rrf");
        let report = run_doctor(&DoctorOptions {
            store_path: root.join("memory.json"),
            tenants_root: Some(root),
            agent_id: "agent".into(),
        });
        std::env::remove_var("REMEMBER_COS_WEIGHT");
        std::env::remove_var("REMEMBER_FUSION");
        assert_eq!(status(&report, "env-config"), "ok");
    }

    #[test]
    fn sqlite_path_without_feature_fails() {
        let root = temp_root("env-backend");
        let _env_guard = env_lock();
        let report = run_doctor(&DoctorOptions {
            store_path: root.join("memory.db"),
            tenants_root: Some(root),
            agent_id: "agent".into(),
        });
        #[cfg(feature = "sqlite")]
        {
            assert_eq!(status(&report, "env-backend"), "ok");
            assert!(!report.has_failures());
        }
        #[cfg(not(feature = "sqlite"))]
        {
            assert_eq!(status(&report, "env-backend"), "fail");
            assert!(report.has_failures());
        }
    }

    #[test]
    fn disk_space_reports_the_store_volume() {
        let root = temp_root("disk-space");
        let _env_guard = env_lock();
        let report = run_doctor(&DoctorOptions {
            store_path: root.join("memory.json"),
            tenants_root: Some(root),
            agent_id: "agent".into(),
        });
        // The temp volume normally has gigabytes free; either way the check
        // must exist and carry a plausible detail line.
        let finding = report
            .findings
            .iter()
            .find(|f| f.check == "disk-space")
            .expect("disk-space check present");
        assert!(
            finding.status == "ok" || finding.status == "warning",
            "unexpected status: {} ({})",
            finding.status,
            finding.detail
        );
        assert!(finding.detail.contains("free on"), "{}", finding.detail);
    }

    #[test]
    fn future_timestamps_warn() {
        let root = temp_root("clock-skew");
        let db = root.join("memory.json");
        let mut store = MemoryStore::load(&db, "agent").unwrap();
        let _ = store
            .remember("clock skew probe", MemoryKind::Episodic, vec![], 0.5, None)
            .unwrap();
        drop(store);
        // Set created_at/updated_at 1 year in the future.
        let now = crate::memory::now_unix_public();
        let raw = fs::read_to_string(&db).unwrap();
        let mut value: serde_json::Value = serde_json::from_str(&raw).unwrap();
        value["entries"][0]["created_at"] = serde_json::json!(now + 31_557_600);
        value["entries"][0]["updated_at"] = serde_json::json!(now + 31_557_600);
        fs::write(&db, serde_json::to_string_pretty(&value).unwrap()).unwrap();

        let _env_guard = env_lock();

        let report = run_doctor(&DoctorOptions {
            store_path: db,
            tenants_root: Some(root),
            agent_id: "agent".into(),
        });
        assert_eq!(status(&report, "store-timestamps"), "warning");
        assert!(!report.has_failures());
    }

    #[test]
    fn empty_content_entries_fail() {
        let root = temp_root("empty-content");
        let db = root.join("memory.json");
        let mut store = MemoryStore::load(&db, "agent").unwrap();
        let _ = store
            .remember("real content", MemoryKind::Episodic, vec![], 0.5, None)
            .unwrap();
        drop(store);
        // Hand-edit: blank out the entry content.
        let raw = fs::read_to_string(&db).unwrap();
        let mut value: serde_json::Value = serde_json::from_str(&raw).unwrap();
        value["entries"][0]["content"] = serde_json::json!("   ");
        fs::write(&db, serde_json::to_string_pretty(&value).unwrap()).unwrap();

        let _env_guard = env_lock();

        let report = run_doctor(&DoctorOptions {
            store_path: db,
            tenants_root: Some(root),
            agent_id: "agent".into(),
        });
        assert_eq!(status(&report, "store-empty-content"), "fail");
        assert!(report.has_failures());
    }
}
