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
}
