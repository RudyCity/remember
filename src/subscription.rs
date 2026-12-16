//! Persistent subscriptions: `resources/subscribe` records client interest
//! in `memory://<tenant>/<entry-id>` URIs to disk so interests survive a
//! server restart — the client re-connects its SSE stream with
//! `?client=<id>` and the server restores the stored URI list.
//!
//! File layout: `<tenants-root>/subscriptions.json`
//!
//! ```json
//! {
//!   "web-ui-1": ["memory://alice/m_...", "memory://work/m_..."],
//!   "agent-b":  ["memory://work/m_..."]
//! }
//! ```
//!
//! Design notes:
//! - Written atomically (tmp + rename) like the store itself, so a crash
//!   cannot leave a half-written registry.
//! - The client id is opaque (any non-empty string up to 128 chars); it is
//!   a namespace key, not a credential — auth still gates the tenant.
//! - `unsubscribe` removes the URI for that client; an empty list removes
//!   the client entry entirely.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

pub type Result<T> = crate::memory::Result<T>;

pub const SUBSCRIPTIONS_FILE: &str = "subscriptions.json";

fn subscriptions_path(root: &Path) -> PathBuf {
    root.join(SUBSCRIPTIONS_FILE)
}

fn validate_client_id(client: &str) -> Result<()> {
    if client.is_empty() {
        return Err("client id must not be empty".into());
    }
    if client.len() > 128 {
        return Err("client id is longer than 128 characters".into());
    }
    if !client
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':' | ' '))
    {
        return Err(format!(
            "client id may only contain A-Z a-z 0-9 '_' '-' '.' ':' ' ': '{client}'"
        )
        .into());
    }
    Ok(())
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct SubscriptionFile {
    /// client id → subscribed URIs.
    #[serde(flatten)]
    pub clients: BTreeMap<String, Vec<String>>,
}

impl SubscriptionFile {
    /// Load the registry; a missing file means "no subscriptions yet".
    pub fn load(root: &Path) -> Result<Option<Self>> {
        let path = subscriptions_path(root);
        if !path.exists() {
            return Ok(None);
        }
        let raw = fs::read_to_string(&path)?;
        if raw.trim().is_empty() || raw.trim() == "{}" {
            return Ok(None);
        }
        let file: Self =
            serde_json::from_str(&raw).map_err(|e| format!("{}: {e}", path.display()))?;
        for client in file.clients.keys() {
            validate_client_id(client).map_err(|e| format!("{}: {e}", path.display()))?;
        }
        Ok(Some(file))
    }

    /// Save atomically (tmp + rename, with the Windows truncation fallback
    /// the store save path uses).
    pub fn save(&self, root: &Path) -> Result<()> {
        for client in self.clients.keys() {
            validate_client_id(client)?;
        }
        let path = subscriptions_path(root);
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let tmp = path.with_extension("json.tmp");
        let body = serde_json::to_string_pretty(self)?;
        fs::write(&tmp, &body).or_else(|_| fs::write(&path, &body))?;
        fs::rename(&tmp, &path).or_else(|_| fs::write(&path, &body))?;
        Ok(())
    }

    /// Subscribe `client` to `uri` (validated by the caller). Idempotent.
    pub fn subscribe(&mut self, client: &str, uri: &str) {
        validate_client_id(client).expect("validated by caller");
        let list = self.clients.entry(client.to_string()).or_default();
        if !list.iter().any(|u| u == uri) {
            list.push(uri.to_string());
        }
    }

    /// Unsubscribe `client` from `uri`; drops the client when its list
    /// empties. Returns whether the URI was present.
    pub fn unsubscribe(&mut self, client: &str, uri: &str) -> bool {
        let Some(list) = self.clients.get_mut(client) else {
            return false;
        };
        let before = list.len();
        list.retain(|u| u != uri);
        let removed = list.len() != before;
        if list.is_empty() {
            self.clients.remove(client);
        }
        removed
    }

    /// The stored URI list for `client`, or an empty list.
    pub fn for_client(&self, client: &str) -> Vec<String> {
        self.clients.get(client).cloned().unwrap_or_default()
    }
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
            "remember-subscribe-{test}-{}-{}",
            std::process::id(),
            nanos
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn subscribe_persists_across_restart() {
        let root = temp_root("persist");
        // First "process": subscribe and save.
        {
            let mut file = SubscriptionFile::load(&root).unwrap().unwrap_or_default();
            file.subscribe("web-ui-1", "memory://alice/m_1");
            file.subscribe("web-ui-1", "memory://work/m_2");
            file.subscribe("agent-b", "memory://work/m_3");
            file.save(&root).unwrap();
        }
        // Second "process": the registry survives.
        let restored = SubscriptionFile::load(&root).unwrap().unwrap();
        assert_eq!(
            restored.for_client("web-ui-1"),
            vec!["memory://alice/m_1", "memory://work/m_2"]
        );
        assert_eq!(restored.for_client("agent-b"), vec!["memory://work/m_3"]);
        assert_eq!(restored.for_client("unknown"), Vec::<String>::new());

        // Unsubscribe removes one URI; the client entry goes when empty.
        let mut restored = restored;
        assert!(restored.unsubscribe("web-ui-1", "memory://alice/m_1"));
        assert!(!restored.unsubscribe("web-ui-1", "memory://alice/m_1"));
        restored.save(&root).unwrap();
        let after = SubscriptionFile::load(&root).unwrap().unwrap();
        assert_eq!(after.for_client("web-ui-1"), vec!["memory://work/m_2"]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn unsubscribe_drops_empty_clients() {
        let root = temp_root("empty");
        let mut file = SubscriptionFile::default();
        file.subscribe("only", "memory://a/m_1");
        assert!(file.unsubscribe("only", "memory://a/m_1"));
        assert!(file.clients.is_empty(), "empty client list is dropped");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn client_ids_are_validated() {
        let root = temp_root("validate");
        for good in ["web-ui-1", "agent b", "cli:local"] {
            let mut file = SubscriptionFile::default();
            file.subscribe(good, "memory://a/m_1");
            file.save(&root).unwrap();
        }
        // A hostile client key must not be writable through save().
        let mut file = SubscriptionFile::default();
        file.clients.insert("../evil".to_string(), vec![]);
        assert!(file.save(&root).is_err());
        // A corrupt registry file fails load with a clear error.
        fs::write(root.join(SUBSCRIPTIONS_FILE), r#"{"../evil": []}"#).unwrap();
        let err = SubscriptionFile::load(&root).unwrap_err().to_string();
        assert!(err.contains("client id"), "{err}");
        let _ = fs::remove_dir_all(&root);
    }
}
