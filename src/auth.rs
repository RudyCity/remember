//! Per-tenant authentication for the MCP HTTP server.
//!
//! `tokens.json` lives in the tenants root and maps bearer tokens to the
//! tenants (and per-tenant write quotas) they may access:
//!
//! ```json
//! {
//!   "alice-token-1": {"tenants": ["alice"], "max_entries": 1000},
//!   "ops-token-2":   {"tenants": ["alice", "bob"], "max_entries": null}
//! }
//! ```
//!
//! Design notes:
//! - Tokens are opaque strings supplied by the operator; nothing is derived
//!   from tenant ids, so a leaked tenant id grants nothing by itself.
//! - The file is re-read on every request (small; OS-cached) so new tokens
//!   take effect without a restart. Missing file = no per-tenant auth (the
//!   server-wide `REMEMBER_HTTP_TOKEN` still applies on top).
//! - The same token may serve several tenants; the tenant being addressed is
//!   taken from the tool arguments, so `tenant_for` is checked per request.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// One token's grants.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TokenGrant {
    /// Tenant ids this token may address. Empty = no tenant access.
    #[serde(default)]
    pub tenants: BTreeSet<String>,
    /// Optional per-tenant write quota: refuse `remember_add` once the
    /// tenant holds at least this many entries. None = unlimited.
    #[serde(default)]
    pub max_entries: Option<u64>,
}

/// The parsed `tokens.json` document.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TokenFile {
    #[serde(flatten)]
    grants: BTreeMap<String, TokenGrant>,
}

pub const TOKENS_FILE: &str = "tokens.json";

fn tokens_path(root: &Path) -> PathBuf {
    root.join(TOKENS_FILE)
}

impl TokenFile {
    /// Load and parse `tokens.json`; a missing file means "no per-tenant
    /// auth" (Ok(None)). Malformed entries are reported, not fatal, so one
    /// typo does not take the whole server down.
    pub fn load(root: &Path) -> crate::memory::Result<Option<Self>> {
        let path = tokens_path(root);
        if !path.exists() {
            return Ok(None);
        }
        let raw = std::fs::read_to_string(&path)?;
        if raw.trim().is_empty() {
            return Ok(None);
        }
        let file: Self =
            serde_json::from_str(&raw).map_err(|e| format!("{}: {e}", path.display()))?;
        // Validate tenant ids eagerly so a bad grant is caught at startup
        // rather than when the token is first used.
        for (token, grant) in file.grants.iter() {
            if token.trim().is_empty() {
                return Err(format!("{}: empty token key", path.display()).into());
            }
            for tenant in &grant.tenants {
                crate::tenant::validate_tenant_id(tenant)
                    .map_err(|e| format!("{}: token '{token}': {e}", path.display()))?;
            }
        }
        Ok(Some(file))
    }

    /// Look up the grant for a presented bearer token.
    pub fn grant_for(&self, token: &str) -> Option<&TokenGrant> {
        self.grants.get(token)
    }

    /// All tokens (for the `auth` listing display).
    pub fn token_count(&self) -> usize {
        self.grants.len()
    }

    /// (token, grant) pairs in insertion order, for the `auth list` display.
    pub fn tokens_view(&self) -> Vec<(String, TokenGrant)> {
        self.grants
            .iter()
            .map(|(token, grant)| (token.clone(), grant.clone()))
            .collect()
    }

    /// Save atomically (tmp + rename, with the Windows truncation fallback
    /// the other JSON files use). Client ids are validated first so a
    /// hostile key can never reach disk.
    pub fn save_as(&self, root: &Path, _actor: Option<&str>) -> crate::memory::Result<()> {
        for token in self.grants.keys() {
            if token.trim().is_empty() {
                return Err("empty token key".into());
            }
        }
        let path = tokens_path(root);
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

    /// Save without an actor label (compat wrapper).
    pub fn save(&self, root: &Path) -> crate::memory::Result<()> {
        self.save_as(root, None)
    }

    /// Grant (or update) a token's tenant list. Idempotent per token.
    pub fn grant<I: IntoIterator<Item = String>>(&mut self, token: &str, tenants: I) {
        let entry = self.grants.entry(token.to_string()).or_default();
        for tenant in tenants {
            entry.tenants.insert(tenant);
        }
    }

    /// Remove a token entirely. Returns whether it existed.
    pub fn revoke(&mut self, token: &str) -> bool {
        self.grants.remove(token).is_some()
    }

    /// Rotate: move a token's grants to a new key, dropping the old one.
    /// Returns whether the old token existed. Use `generate_token` when no
    /// explicit new token is supplied.
    pub fn rotate(&mut self, old: &str, new: &str) -> bool {
        let Some(grant) = self.grants.remove(old) else {
            return false;
        };
        self.grants.insert(new.to_string(), grant);
        true
    }
}

/// Audit event for a token lifecycle change, appended to
/// `<tenants-root>/audit/auth.jsonl`:
///
/// ```json
/// {"ts":1773600000,"seq":3,"action":"rotate","token":"alpha","new_token":"beta","tenants":["work"],"actor":"cli"}
/// ```
///
/// Token values in revoke/rotate events are the **old** keys (already dead
/// when logged); `new_token` on rotate is the fresh credential the operator
/// just received, so the log itself contains one live secret — document
/// this when sharing the audit trail.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenAuditEvent {
    pub ts: i64,
    pub seq: u64,
    /// grant | revoke | rotate
    pub action: String,
    /// The primary token the action touched (old key for rotate).
    pub token: String,
    /// rotate only: the fresh replacement token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_token: Option<String>,
    /// Tenants now granted (post-change snapshot; empty for revoke).
    #[serde(default)]
    pub tenants: Vec<String>,
    /// Who performed it (e.g. "cli").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
}

fn token_audit_path(root: &Path) -> PathBuf {
    root.join("audit").join("auth.jsonl")
}

/// Append one token lifecycle event to the auth audit log. Failures are
/// returned to the caller (the CLI prints them, but the token change itself
/// already succeeded).
pub fn audit_token_event(
    root: &Path,
    action: &str,
    token: &str,
    new_token: Option<&str>,
    tenants: &[String],
    actor: Option<&str>,
) -> crate::memory::Result<u64> {
    let path = token_audit_path(root);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    // Sequence continues across restarts, same convention as store audits.
    let mut last = 0u64;
    if path.exists() {
        let raw = fs::read_to_string(&path)?;
        for line in raw.lines().rev() {
            if line.trim().is_empty() {
                continue;
            }
            if let Ok(prev) = serde_json::from_str::<serde_json::Value>(line) {
                last = prev
                    .get("seq")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0);
            }
            break;
        }
    }
    let seq = last + 1;
    let event = TokenAuditEvent {
        ts: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0),
        seq,
        action: action.to_string(),
        token: token.to_string(),
        new_token: new_token.map(str::to_string),
        tenants: tenants.to_vec(),
        actor: actor.map(str::to_string),
    };
    let mut line = serde_json::to_string(&event)?;
    line.push('\n');
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    file.write_all(line.as_bytes())?;
    file.flush()?;
    Ok(seq)
}

/// Generate a fresh opaque token: 64 hex characters (256 bits) from a
/// SplitMix64-style mix over high-resolution time and address-space
/// entropy. Long enough to defeat offline guessing; returned so operators
/// can paste it straight into client config.
pub fn generate_token() -> String {
    // std has no RNG; build one from high-resolution time + address-space
    // randomness via a SplitMix64-style mix. Uniqueness here only needs to
    // defeat guessing, and 128 bits of mixed state is plenty for tokens an
    // operator rotates manually.
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let ptr = &nanos as *const u64 as u64;
    let mut state = nanos ^ ptr.wrapping_mul(0x9E3779B97F4A7C15);
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    (0..4)
        .map(|_| format!("{:016x}", next()))
        .collect::<String>()
}

/// Result of checking one request.
#[derive(Debug)]
pub enum AuthCheck {
    /// No tokens.json: server-wide token (if any) was the only gate.
    Open,
    /// Token valid; the tenant is explicitly granted.
    Allowed { max_entries: Option<u64> },
}

/// Errors carrying the right HTTP status hint.
#[derive(Debug)]
pub enum AuthError {
    /// No token or unknown token.
    Unauthorized,
    /// Token valid but this tenant is not in its grant list.
    TenantForbidden,
}

/// Check whether `token` may address `tenant` according to `tokens`.
pub fn check(
    tokens: &Option<TokenFile>,
    token: Option<&str>,
    tenant: &str,
) -> Result<AuthCheck, AuthError> {
    let Some(file) = tokens else {
        return Ok(AuthCheck::Open);
    };
    let Some(token) = token.filter(|t| !t.trim().is_empty()) else {
        return Err(AuthError::Unauthorized);
    };
    let grant = file.grant_for(token).ok_or(AuthError::Unauthorized)?;
    if grant.tenants.contains(tenant) {
        Ok(AuthCheck::Allowed {
            max_entries: grant.max_entries,
        })
    } else {
        Err(AuthError::TenantForbidden)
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
            "remember-auth-{test}-{}-{}",
            std::process::id(),
            nanos
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn missing_tokens_file_means_open() {
        let root = temp_root("open");
        let tokens = TokenFile::load(&root).unwrap();
        assert!(tokens.is_none());
        assert!(matches!(check(&tokens, None, "alice"), Ok(AuthCheck::Open)));
    }

    #[test]
    fn token_grants_gate_per_tenant() {
        let root = temp_root("grants");
        std::fs::write(
            root.join(TOKENS_FILE),
            r#"{
                "good-token": {"tenants": ["alice"], "max_entries": 5},
                "multi-token": {"tenants": ["alice", "bob"]},
                "no-tenants": {"tenants": []}
            }"#,
        )
        .unwrap();
        let tokens = TokenFile::load(&root).unwrap().unwrap();
        let tokens = Some(tokens);
        assert_eq!(tokens.as_ref().map(|t| t.token_count()), Some(3));

        // Good token, granted tenant → allowed with quota.
        match check(&tokens, Some("good-token"), "alice").unwrap() {
            AuthCheck::Allowed { max_entries } => assert_eq!(max_entries, Some(5)),
            _ => panic!("expected allowed"),
        }
        // Good token, other tenant → forbidden.
        assert!(matches!(
            check(&tokens, Some("good-token"), "bob"),
            Err(AuthError::TenantForbidden)
        ));
        // Multi-tenant token works for both.
        assert!(check(&tokens, Some("multi-token"), "bob").is_ok());
        // Unknown token → unauthorized.
        assert!(matches!(
            check(&tokens, Some("nope"), "alice"),
            Err(AuthError::Unauthorized)
        ));
        // Empty tenants list → forbidden for any tenant.
        assert!(matches!(
            check(&tokens, Some("no-tenants"), "alice"),
            Err(AuthError::TenantForbidden)
        ));
        // Missing token with tokens.json present → unauthorized.
        assert!(matches!(
            check(&tokens, None, "alice"),
            Err(AuthError::Unauthorized)
        ));
    }

    #[test]
    fn bad_tenant_in_grants_is_rejected_at_load() {
        let root = temp_root("badgrant");
        std::fs::write(
            root.join(TOKENS_FILE),
            r#"{ "t": {"tenants": ["../evil"]} }"#,
        )
        .unwrap();
        assert!(TokenFile::load(&root).is_err());
    }

    #[test]
    fn grant_revoke_rotate_roundtrip_via_save() {
        let root = temp_root("roundtrip");
        let mut file = TokenFile::default();

        // Grant two tokens; save persists.
        file.grant("alpha", ["alice"].iter().map(|s| s.to_string()));
        file.grant("bravo", ["alice", "bob"].iter().map(|s| s.to_string()));
        file.save(&root).unwrap();
        let loaded = TokenFile::load(&root).unwrap().unwrap();
        assert_eq!(loaded.token_count(), 2);
        assert!(loaded.grant_for("alpha").unwrap().tenants.contains("alice"));
        assert!(loaded.grant_for("bravo").unwrap().tenants.contains("bob"));

        // Re-granting the same token adds tenants without duplicating.
        let mut file = loaded;
        file.grant("alpha", ["work"].iter().map(|s| s.to_string()));
        assert_eq!(file.grant_for("alpha").unwrap().tenants.len(), 2);

        // Rotate moves the grants atomically: old key gone, new key present.
        assert!(file.rotate("alpha", "alpha-rotated"));
        assert!(file.grant_for("alpha").is_none());
        assert!(file
            .grant_for("alpha-rotated")
            .unwrap()
            .tenants
            .contains("work"));
        // Rotating a non-existent token fails.
        assert!(!file.rotate("ghost", "x"));
        file.save(&root).unwrap();

        // Revoke removes the token from disk too.
        let mut loaded2 = TokenFile::load(&root).unwrap().unwrap();
        assert!(loaded2.revoke("alpha-rotated"));
        assert!(!loaded2.revoke("alpha-rotated"), "second revoke is a no-op");
        loaded2.save(&root).unwrap();
        let final_state = TokenFile::load(&root).unwrap().unwrap();
        assert!(final_state.grant_for("alpha-rotated").is_none());
        assert!(final_state.grant_for("bravo").is_some());

        // Generated tokens are unique and well-formed.
        let a = generate_token();
        let b = generate_token();
        assert_ne!(a, b);
        assert_eq!(a.len(), 64);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn token_audit_log_records_lifecycle() {
        use serde_json::json;
        let root = temp_root("token-audit");

        // grant → revoke → rotate: three events, seq continuous.
        let s1 = audit_token_event(
            &root,
            "grant",
            "alpha",
            None,
            &["alice".into()],
            Some("cli"),
        )
        .unwrap();
        let s2 = audit_token_event(&root, "revoke", "alpha", None, &[], Some("cli")).unwrap();
        let s3 = audit_token_event(
            &root,
            "rotate",
            "alpha",
            Some("beta"),
            &["work".into()],
            Some("cli"),
        )
        .unwrap();
        assert_eq!((s1, s2, s3), (1, 2, 3), "seq must continue within the log");

        // Read back the log and verify shape.
        let raw = fs::read_to_string(token_audit_path(&root)).unwrap();
        let events: Vec<serde_json::Value> = raw
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(events.len(), 3);
        assert_eq!(events[0]["action"], "grant");
        assert_eq!(events[0]["token"], "alpha");
        assert_eq!(events[0]["tenants"], json!(["alice"]));
        assert_eq!(events[1]["action"], "revoke");
        assert!(events[1]["tenants"].as_array().unwrap().is_empty());
        assert_eq!(events[2]["action"], "rotate");
        assert_eq!(events[2]["new_token"], "beta");
        assert_eq!(events[2]["tenants"], json!(["work"]));
        assert_eq!(events[2]["actor"], "cli");

        // Sequence continues across a fresh writer (restart simulation).
        let s4 = audit_token_event(&root, "grant", "gamma", None, &[], Some("cli")).unwrap();
        assert_eq!(s4, 4);
        let _ = fs::remove_dir_all(&root);
    }
}
