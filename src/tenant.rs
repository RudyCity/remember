//! Multi-tenant registry: every tenant is its own store file under one
//! root directory, so isolation is total — recall scores, dedup keys,
//! access counts and supersession chains never cross tenants.
//!
//! Tenant ids map 1:1 to file names (`<root>/<id>.json`) and are validated
//! against path traversal (`..`, separators) and Windows reserved names.

use crate::memory::{Embedder, MemoryStore};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

pub const TENANT_EXT: &str = "json";

/// Reserved DOS device names: a tenant id like `con` would map to a file
/// Windows refuses to create (or worse, a device).
const WINDOWS_RESERVED: &[&str] = &[
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

pub(crate) fn is_sidecar_id(id: &str) -> bool {
    ["tokens", "subscriptions", "schedule"]
        .iter()
        .any(|name| id.eq_ignore_ascii_case(name))
}

pub fn validate_tenant_id(id: &str) -> crate::memory::Result<()> {
    if id.is_empty() {
        return Err("tenant id must not be empty".into());
    }
    if id.len() > 64 {
        return Err(format!("tenant id is {} chars, max is 64", id.len()).into());
    }
    if !id.chars().next().is_some_and(|c| c.is_ascii_alphanumeric()) {
        return Err(format!("tenant id must start with an alphanumeric character: '{id}'").into());
    }
    if !id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
    {
        return Err(format!("tenant id may only contain A-Z a-z 0-9 '_' '-' '.': '{id}'").into());
    }
    let lowercase = id.to_ascii_lowercase();
    if WINDOWS_RESERVED.contains(&lowercase.split('.').next().unwrap_or_default()) {
        return Err(format!("tenant id '{id}' is a reserved device name on Windows").into());
    }
    if cfg!(windows) && id != lowercase {
        return Err("tenant ids must be lowercase on Windows".into());
    }
    if is_sidecar_id(id) {
        return Err(format!("tenant id '{id}' is reserved for server configuration").into());
    }
    Ok(())
}

/// Validate and join: the only sanctioned way to turn a tenant id into a path.
pub fn tenant_path(root: &Path, id: &str) -> crate::memory::Result<PathBuf> {
    validate_tenant_id(id)?;
    Ok(root.join(format!("{id}.{TENANT_EXT}")))
}

#[derive(Debug, Clone)]
pub struct TenantSummary {
    pub id: String,
    pub path: PathBuf,
    pub total: usize,
    pub by_kind: Vec<(String, usize)>,
}

pub struct TenantRegistry {
    root: PathBuf,
    agent_id: String,
    embedder: Arc<dyn Embedder>,
    audit_enabled: std::sync::atomic::AtomicBool,
    cache: Mutex<HashMap<String, Arc<Mutex<MemoryStore>>>>,
}

fn lock_map(
    cache: &Mutex<HashMap<String, Arc<Mutex<MemoryStore>>>>,
) -> MutexGuard<'_, HashMap<String, Arc<Mutex<MemoryStore>>>> {
    cache.lock().unwrap_or_else(PoisonError::into_inner)
}

impl TenantRegistry {
    pub fn new(root: PathBuf, agent_id: &str, embedder: Arc<dyn Embedder>) -> Self {
        Self {
            root,
            agent_id: agent_id.to_string(),
            embedder,
            audit_enabled: std::sync::atomic::AtomicBool::new(crate::memory::audit_enabled()),
            cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    #[cfg(feature = "mcp-http")]
    pub(crate) fn set_audit_enabled(&self, enabled: bool) {
        self.audit_enabled
            .store(enabled, std::sync::atomic::Ordering::Release);
    }

    /// The agent id every store in this registry loads with (stamped on
    /// new entries; used by doctor to load stores the same way).
    pub fn agent_id(&self) -> &str {
        &self.agent_id
    }

    /// Load (and memoise) the store backing one tenant. The file is only
    /// created on the first write — a read-only lookup never touches disk.
    pub fn store(&self, id: &str) -> crate::memory::Result<Arc<Mutex<MemoryStore>>> {
        validate_tenant_id(id)?;
        let mut cache = lock_map(&self.cache);
        if let Some(shared) = cache.get(id) {
            return Ok(shared.clone());
        }
        fs::create_dir_all(&self.root)?;
        let path = self.path_for(id)?;
        let mut store = MemoryStore::load(&path, &self.agent_id)?;
        store.set_embedder(self.embedder.clone());
        store.set_audit_tenant(
            &self.root,
            id,
            self.audit_enabled
                .load(std::sync::atomic::Ordering::Acquire),
        );
        let shared = Arc::new(Mutex::new(store));
        cache.insert(id.to_string(), shared.clone());
        Ok(shared)
    }

    /// The store file path for a tenant (without loading it). Validated
    /// like `store` so callers cannot escape the root.
    pub fn store_path(&self, id: &str) -> crate::memory::Result<PathBuf> {
        self.path_for(id)
    }

    fn path_for(&self, id: &str) -> crate::memory::Result<PathBuf> {
        tenant_path(&self.root, id)
    }

    /// Every tenant file under the root, sorted by id, with entry counts.
    /// Files that fail to load (corrupt JSON) are skipped, not fatal.
    pub fn list(&self) -> crate::memory::Result<Vec<TenantSummary>> {
        self.list_allowed(|_| true)
    }

    pub(crate) fn list_allowed(
        &self,
        allowed: impl Fn(&str) -> bool,
    ) -> crate::memory::Result<Vec<TenantSummary>> {
        let mut out = Vec::new();
        if !self.root.exists() {
            return Ok(out);
        }
        let mut ids: Vec<String> = fs::read_dir(&self.root)?
            .filter_map(|entry| entry.ok())
            .filter_map(|entry| {
                let path = entry.path();
                let ext = path.extension()?.to_str()?.to_ascii_lowercase();
                if ext != TENANT_EXT {
                    return None;
                }
                path.file_stem()?.to_str().map(str::to_string)
            })
            .collect();
        ids.sort();
        for id in ids.into_iter().filter(|id| allowed(id)) {
            let Ok(path) = self.path_for(&id) else {
                continue;
            };
            if !path.exists() {
                continue;
            }
            if let Ok(store) = MemoryStore::load(&path, &self.agent_id) {
                let by_kind = store
                    .count_by_kind()
                    .into_iter()
                    .map(|(kind, n)| (kind.as_str().to_string(), n))
                    .collect();
                out.push(TenantSummary {
                    id,
                    path,
                    total: store.len(),
                    by_kind,
                });
            }
        }
        Ok(out)
    }

    /// Remove a tenant's store file. In-flight cached stores are dropped from
    /// the cache first; callers must treat this as destructive.
    pub fn delete(&self, id: &str) -> crate::memory::Result<bool> {
        let path = self.path_for(id)?;
        lock_map(&self.cache).remove(id);
        if path.exists() {
            fs::remove_file(&path)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tenant_ids_reject_traversal_and_reserved_names() {
        for id in ["alice", "a1-b_c.d", "team_42"] {
            assert!(validate_tenant_id(id).is_ok(), "{id} should be valid");
        }
        for id in [
            "",
            "..",
            "../evil",
            "a/b",
            "a\\b",
            ".hidden",
            "-lead",
            "con",
            "nul",
            "con.suffix",
            "tokens",
            "subscriptions",
            "schedule",
        ] {
            assert!(validate_tenant_id(id).is_err(), "{id} should be rejected");
        }
        let long = "a".repeat(65);
        assert!(validate_tenant_id(&long).is_err());
        assert_eq!(validate_tenant_id("Team_42").is_ok(), !cfg!(windows));
    }

    #[test]
    fn registry_isolates_tenants_and_lists_them() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let dir =
            std::env::temp_dir().join(format!("remember-tenant-{}-{}", std::process::id(), nanos));
        let _ = fs::remove_dir_all(&dir);
        let registry = TenantRegistry::new(
            dir.clone(),
            "test-agent",
            Arc::new(crate::memory::HashingEmbedder),
        );

        let alice = registry.store("alice").unwrap();
        lock_guard(&alice)
            .remember(
                "Alice likes tea",
                crate::memory::MemoryKind::Semantic,
                vec![],
                0.5,
                None,
            )
            .unwrap();
        let bob = registry.store("bob").unwrap();
        lock_guard(&bob)
            .remember(
                "Bob likes coffee",
                crate::memory::MemoryKind::Semantic,
                vec![],
                0.5,
                None,
            )
            .unwrap();

        let hits = lock_guard(&alice).recall("coffee", None, 5);
        assert!(hits.is_empty(), "alice must not see bob's memories");
        let hits = lock_guard(&bob).recall("tea", None, 5);
        assert!(hits.is_empty(), "bob must not see alice's memories");

        let summaries = registry.list().unwrap();
        let ids: Vec<&str> = summaries.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["alice", "bob"]);

        assert!(registry.delete("alice").unwrap());
        assert!(!registry.delete("alice").unwrap());
        let summaries = registry.list().unwrap();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].id, "bob");

        assert!(registry.store("../escape").is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    fn lock_guard(store: &Arc<Mutex<MemoryStore>>) -> MutexGuard<'_, MemoryStore> {
        store.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
