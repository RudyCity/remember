//! Reflection pass: the maintenance loop an agent runs periodically (cron,
//! Task Scheduler, or on demand) to keep a memory store healthy:
//!
//! 1. **Consolidate** — distil clusters of related episodic/working entries
//!    into semantic facts and supersede the originals (see `consolidate`).
//! 2. **Prune** — hard-delete entries that were superseded long enough ago
//!    (`prune_superseded_after_days`), bounding the bi-temporal history;
//!    point-in-time recall stays correct for the retained window.
//!
//! Everything runs in one pass and returns a report of what changed, so the
//! caller (CLI, MCP tool, cron job) can log or display it.

use crate::consolidate::{ConsolidateOptions, Consolidation};
use crate::memory::MemoryStore;

pub type Result<T> = crate::memory::Result<T>;

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone)]
pub struct ReflectOptions {
    /// Run a consolidation pass as part of the reflection.
    pub consolidate: bool,
    /// Cosine threshold for the consolidation pass. The 0.62 default suits
    /// paraphrases; conversational turns need a lower value (see README).
    pub consolidate_threshold: f32,
    /// Hard-delete superseded entries whose validity ended more than this
    /// many days ago. None = never hard-delete (bi-temporal history kept
    /// forever; the store only grows by consolidation, not pruning).
    pub prune_superseded_after_days: Option<u64>,
    /// Preview mode: compute what would happen, change nothing.
    pub dry_run: bool,
}

impl Default for ReflectOptions {
    fn default() -> Self {
        Self {
            consolidate: true,
            consolidate_threshold: 0.62,
            prune_superseded_after_days: Some(30),
            dry_run: false,
        }
    }
}

#[derive(Debug, Default)]
pub struct ReflectReport {
    /// Facts created by the consolidation pass.
    pub consolidated: Vec<Consolidation>,
    /// Ids of superseded entries hard-deleted by the prune pass.
    pub pruned: Vec<String>,
    /// Ids that would be pruned in a future pass (age threshold not met).
    pub prunable_later: usize,
}

/// Run one reflection pass over `store`.
pub fn reflect(store: &mut MemoryStore, options: &ReflectOptions) -> Result<ReflectReport> {
    let mut report = ReflectReport::default();

    if options.consolidate {
        let consolidate_options = ConsolidateOptions {
            threshold: options.consolidate_threshold,
            dry_run: options.dry_run,
            ..ConsolidateOptions::default()
        };
        report.consolidated = crate::consolidate::consolidate(store, &consolidate_options)?;
    }

    if let Some(days) = options.prune_superseded_after_days {
        let now = now_unix();
        let horizon = now - (days as i64).saturating_mul(86_400);
        let prunable: Vec<String> = store
            .list(None, usize::MAX)
            .into_iter()
            .filter(|e| e.superseded_by.is_some())
            .filter(|e| e.valid_until.is_some_and(|until| until <= horizon))
            .map(|e| e.id)
            .collect();
        if options.dry_run {
            report.pruned = Vec::new();
            report.prunable_later = prunable.len();
        } else {
            for id in &prunable {
                if store.forget(id)? {
                    report.pruned.push(id.clone());
                }
            }
        }
    }

    Ok(report)
}

impl ReflectReport {
    /// One-line-per-action summary for CLI / cron logs.
    pub fn summary(&self) -> String {
        let mut out = String::new();
        for consolidation in &self.consolidated {
            out.push_str(&format!(
                "consolidated {} -> {} ({})\n",
                consolidation.source_ids.join(","),
                consolidation.new_entry_id.as_deref().unwrap_or("?"),
                consolidation.fact
            ));
        }
        if !self.pruned.is_empty() {
            out.push_str(&format!(
                "pruned {} superseded entries\n",
                self.pruned.len()
            ));
        }
        if self.consolidated.is_empty() && self.pruned.is_empty() && self.prunable_later == 0 {
            out.push_str("nothing to do\n");
        }
        out
    }
}

/// Per-tenant reflection schedule, loaded from `schedule.json` in the
/// tenants root:
///
/// ```json
/// {
///   "default": {"every_secs": 300, "threshold": 0.3, "prune_after_days": 7},
///   "work":    {"every_secs": 0}
/// }
/// ```
///
/// `every_secs: 0` (or a tenant missing from the file) disables reflection
/// for that tenant. A global entry may set defaults for tenants not listed.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
pub struct TenantSchedule {
    /// Reflection interval in seconds; 0 disables.
    #[serde(default)]
    pub every_secs: u64,
    /// Consolidation cosine threshold override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threshold: Option<f32>,
    /// Prune window override in days; `never` maps to None externally.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prune_after_days: Option<u64>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
pub struct ScheduleFile {
    /// Defaults applied to any tenant without an explicit entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<TenantSchedule>,
    /// Per-tenant overrides.
    #[serde(flatten)]
    pub tenants: std::collections::BTreeMap<String, TenantSchedule>,
}

pub const SCHEDULE_FILE: &str = "schedule.json";

impl ScheduleFile {
    /// Load `schedule.json`; a missing file means "no schedules at all".
    /// Malformed tenant ids are rejected so a typo cannot silently disable
    /// the safety net around the store file naming scheme.
    pub fn load(root: &std::path::Path) -> crate::memory::Result<Option<Self>> {
        let path = root.join(SCHEDULE_FILE);
        if !path.exists() {
            return Ok(None);
        }
        let raw = std::fs::read_to_string(&path)?;
        if raw.trim().is_empty() {
            return Ok(None);
        }
        let file: Self =
            serde_json::from_str(&raw).map_err(|e| format!("{}: {e}", path.display()))?;
        for tenant in file.tenants.keys() {
            crate::tenant::validate_tenant_id(tenant)
                .map_err(|e| format!("{}: {e}", path.display()))?;
        }
        Ok(Some(file))
    }

    /// Resolve the effective schedule for one tenant. `fallback_secs` is the
    /// server-wide `--reflect-every-secs` value used when neither a global
    /// default nor a tenant entry specifies an interval.
    pub fn resolve(&self, tenant: &str, fallback_secs: u64) -> Option<ReflectOptions> {
        let entry = self
            .tenants
            .get(tenant)
            .or(self.default.as_ref())
            .cloned()
            .unwrap_or(TenantSchedule {
                every_secs: fallback_secs,
                threshold: None,
                prune_after_days: None,
            });
        if entry.every_secs == 0 {
            return None;
        }
        Some(ReflectOptions {
            consolidate: true,
            consolidate_threshold: entry.threshold.unwrap_or(0.62),
            prune_superseded_after_days: entry.prune_after_days.or(Some(30)),
            dry_run: false,
        })
    }
}

/// Run one reflection pass over every tenant that has a schedule. Returns
/// the number of tenants whose pass failed (0 = all healthy). Used by the
/// stdio scheduler thread and the HTTP background task alike; entries that
/// resolve to `None` (disabled) are skipped.
pub fn run_scheduled_pass(
    registry: &crate::tenant::TenantRegistry,
    fallback_secs: u64,
) -> crate::memory::Result<usize> {
    let schedules = ScheduleFile::load(registry.root())?;
    let mut failures = 0usize;
    for summary in registry.list()? {
        let options = match &schedules {
            Some(file) => file.resolve(&summary.id, fallback_secs),
            None => {
                if fallback_secs == 0 {
                    None
                } else {
                    Some(ReflectOptions::default())
                }
            }
        };
        let Some(options) = options else {
            continue; // disabled for this tenant
        };
        let store = match registry.store(&summary.id) {
            Ok(store) => store,
            Err(_) => {
                failures += 1;
                continue;
            }
        };
        let mut guard = store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match reflect(&mut guard, &options) {
            Ok(report) => {
                if !report.pruned.is_empty() || !report.consolidated.is_empty() {
                    eprintln!(
                        "scheduled reflect [{}]: {} consolidated, {} pruned",
                        summary.id,
                        report.consolidated.len(),
                        report.pruned.len()
                    );
                }
            }
            Err(_) => failures += 1,
        }
    }
    if failures > 0 {
        eprintln!("scheduled reflect: {failures} tenant(s) failed");
    }
    Ok(failures)
}

/// Background thread for the stdio MCP server: the request loop owns stdin
/// and cannot await, so scheduling happens on a plain OS thread that ticks
/// `every_secs` and runs a scheduled pass. Dies with the process on stdin
/// EOF; use a generous interval — passes are cheap but not free.
pub fn spawn_stdio_scheduler(
    registry: std::sync::Arc<crate::tenant::TenantRegistry>,
    every_secs: u64,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        if every_secs == 0 {
            return;
        }
        eprintln!("scheduled reflection (stdio): every {every_secs}s over scheduled tenants");
        // Sleep-first, like the HTTP task: give the agent a chance to seed
        // data before consolidating.
        std::thread::sleep(std::time::Duration::from_secs(every_secs));
        loop {
            if let Err(e) = run_scheduled_pass(&registry, every_secs) {
                eprintln!("scheduled reflect pass failed: {e}");
            }
            std::thread::sleep(std::time::Duration::from_secs(every_secs));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::{MemoryKind, MemoryStore};

    #[test]
    fn reflect_consolidates_and_prunes_old_superseded() {
        let mut store = MemoryStore::in_memory("test");
        let first = store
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

        // Simulate an old superseded entry: superseded 40 days ago.
        let old = store
            .remember(
                "Old address: Java street",
                MemoryKind::Semantic,
                vec![],
                0.5,
                None,
            )
            .unwrap();
        let newer = store
            .remember(
                "New address: Berlin center",
                MemoryKind::Semantic,
                vec![],
                0.5,
                None,
            )
            .unwrap();
        store.supersede(&old.id, &newer.id).unwrap();
        let forty_days_ago = now_unix() - 40 * 86_400;
        store.backdate_superseded(&old.id, forty_days_ago);

        let options = ReflectOptions::default();
        let report = reflect(&mut store, &options).unwrap();

        // The similar pair consolidated into one semantic fact.
        assert_eq!(report.consolidated.len(), 1);
        assert!(report
            .consolidated
            .iter()
            .any(|c| c.source_ids.contains(&first.id)));

        // The 40-day-old superseded entry was hard-deleted; the fresh one kept.
        assert_eq!(report.pruned, vec![old.id.clone()]);
        let remaining: Vec<String> = store
            .list(None, usize::MAX)
            .into_iter()
            .map(|e| e.id)
            .collect();
        assert!(!remaining.contains(&old.id));
        assert!(remaining.contains(&newer.id));
    }

    #[test]
    fn reflect_dry_run_changes_nothing() {
        let mut store = MemoryStore::in_memory("test");
        store
            .remember(
                "Alice moved to Berlin",
                MemoryKind::Episodic,
                vec![],
                0.5,
                None,
            )
            .unwrap();
        store
            .remember(
                "Alice relocated to Berlin",
                MemoryKind::Episodic,
                vec![],
                0.5,
                None,
            )
            .unwrap();
        let old = store
            .remember("Old fact", MemoryKind::Semantic, vec![], 0.5, None)
            .unwrap();
        let newer = store
            .remember("New fact", MemoryKind::Semantic, vec![], 0.5, None)
            .unwrap();
        store.supersede(&old.id, &newer.id).unwrap();
        store.backdate_superseded(&old.id, now_unix() - 100 * 86_400);

        let options = ReflectOptions {
            dry_run: true,
            consolidate_threshold: 0.5,
            ..ReflectOptions::default()
        };
        let report = reflect(&mut store, &options).unwrap();
        assert!(report.pruned.is_empty(), "dry run must not delete");
        assert_eq!(report.prunable_later, 1, "dry run still reports");
        assert_eq!(store.len(), 4, "dry run must not consolidate");
        // And the superseded pair is still there for the real pass.
        let options = ReflectOptions {
            consolidate_threshold: 0.5,
            ..ReflectOptions::default()
        };
        let report = reflect(&mut store, &options).unwrap();
        assert_eq!(report.pruned.len(), 1);
        assert_eq!(report.consolidated.len(), 1);
    }

    #[test]
    fn reflect_without_consolidate_only_prunes() {
        let mut store = MemoryStore::in_memory("test");
        store
            .remember(
                "Alice moved to Berlin",
                MemoryKind::Episodic,
                vec![],
                0.5,
                None,
            )
            .unwrap();
        store
            .remember(
                "Alice relocated to Berlin",
                MemoryKind::Episodic,
                vec![],
                0.5,
                None,
            )
            .unwrap();
        let options = ReflectOptions {
            consolidate: false,
            consolidate_threshold: 0.62,
            prune_superseded_after_days: None,
            dry_run: false,
        };
        let report = reflect(&mut store, &options).unwrap();
        assert!(report.consolidated.is_empty());
        assert!(report.pruned.is_empty());
        assert_eq!(store.len(), 2, "nothing changed");
        assert_eq!(report.summary().trim(), "nothing to do");
    }

    #[test]
    fn schedule_resolution_per_tenant_and_defaults() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "remember-sched-test-{}-{}",
            std::process::id(),
            nanos
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        // No schedule file: nothing resolves when fallback is 0.
        let file = ScheduleFile::load(&root).unwrap();
        assert!(file.is_none());
        let resolved = file.as_ref().and_then(|f| f.resolve("alice", 0));
        assert!(resolved.is_none(), "no schedule + fallback 0 = disabled");

        // Write a schedule: default 300s/0.3, alice disabled, work tuned.
        std::fs::write(
            root.join(SCHEDULE_FILE),
            r#"{
                "default": {"every_secs": 300, "threshold": 0.3},
                "alice": {"every_secs": 0},
                "work": {"every_secs": 60, "threshold": 0.55, "prune_after_days": 7}
            }"#,
        )
        .unwrap();
        let file = ScheduleFile::load(&root).unwrap().unwrap();

        // alice: explicitly disabled.
        assert!(file.resolve("alice", 60).is_none());
        // unknown tenant: falls back to the global default.
        let fallback = file.resolve("carol", 60).unwrap();
        assert!((fallback.consolidate_threshold - 0.3).abs() < 1e-6);
        // work: explicit overrides.
        let work = file.resolve("work", 60).unwrap();
        assert!((work.consolidate_threshold - 0.55).abs() < 1e-6);
        assert_eq!(work.prune_superseded_after_days, Some(7));
        // Invalid tenant id in the file is rejected at load.
        std::fs::write(
            root.join(SCHEDULE_FILE),
            r#"{ "bad/../id": {"every_secs": 60} }"#,
        )
        .unwrap();
        assert!(ScheduleFile::load(&root).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn scheduled_pass_respects_per_tenant_disable() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "remember-sched-pass-{}-{}",
            std::process::id(),
            nanos
        ));
        let _ = std::fs::remove_dir_all(&root);
        let registry = std::sync::Arc::new(crate::tenant::TenantRegistry::new(
            root.clone(),
            "test-agent",
            std::sync::Arc::new(crate::memory::HashingEmbedder),
        ));

        // alice: similar pair that any pass would consolidate.
        let alice = registry.store("alice").unwrap();
        {
            let mut guard = alice
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .remember(
                    "Pair one distinct apple",
                    crate::memory::MemoryKind::Episodic,
                    vec![],
                    0.5,
                    None,
                )
                .unwrap();
            guard
                .remember(
                    "Pair one separate apple fruit",
                    crate::memory::MemoryKind::Episodic,
                    vec![],
                    0.5,
                    None,
                )
                .unwrap();
        }
        // bob: same pair.
        let bob = registry.store("bob").unwrap();
        {
            let mut guard = bob
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .remember(
                    "Bob pair distinct apple",
                    crate::memory::MemoryKind::Episodic,
                    vec![],
                    0.5,
                    None,
                )
                .unwrap();
            guard
                .remember(
                    "Bob pair separate apple fruit",
                    crate::memory::MemoryKind::Episodic,
                    vec![],
                    0.5,
                    None,
                )
                .unwrap();
        }

        // No schedule file + fallback 0: pass must be a global no-op.
        let failures = run_scheduled_pass(&registry, 0).unwrap();
        assert_eq!(failures, 0);
        assert_eq!(alice.lock().unwrap().len(), 2, "alice untouched");
        assert_eq!(bob.lock().unwrap().len(), 2, "bob untouched");

        // Schedule: bob disabled, default threshold tuned low for alice.
        std::fs::write(
            root.join(SCHEDULE_FILE),
            r#"{
                "default": {"every_secs": 60, "threshold": 0.5},
                "bob": {"every_secs": 0}
            }"#,
        )
        .unwrap();
        let failures = run_scheduled_pass(&registry, 0).unwrap();
        assert_eq!(failures, 0);
        assert_eq!(
            alice.lock().unwrap().len(),
            3,
            "alice consolidated (2 episodes + 1 fact)"
        );
        assert_eq!(bob.lock().unwrap().len(), 2, "bob disabled, untouched");
        let _ = std::fs::remove_dir_all(&root);
    }
}
