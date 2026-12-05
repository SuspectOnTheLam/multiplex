//! `snippets.*` (protocols §5.4.3): local text snippets for the composer.

use std::sync::Arc;

use mx_proto::m3::chat::{Snippet, SnippetSaveParams, SnippetsListResult};
use mx_store::m3::snippets;

use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};

/// The longest snippet body.
pub const MAX_BODY_CHARS: usize = 20_000;
/// The longest snippet name.
pub const MAX_NAME_CHARS: usize = 100;

/// Whether `k` is a valid keyword: `^[a-z0-9-]{1,32}$`.
pub fn valid_keyword(k: &str) -> bool {
    (1..=32).contains(&k.len())
        && k.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// `snippets.list`: the local snippets, then the active org's (M4,
/// `source: "org"`, read-only).
pub async fn list(d: &Arc<Daemon>) -> ApiResult<SnippetsListResult> {
    let mut snippets = d.store.read_async(|r| snippets::list(r)).await?;
    snippets.extend(crate::m4::cloud::org_snippets(d));
    Ok(SnippetsListResult { snippets })
}

/// M4: an org snippet's id (only org admins change those, in the org
/// settings).
fn refuse_org(d: &Daemon, id: &str) -> ApiResult<()> {
    if crate::m4::cloud::org_snippets(d).iter().any(|s| s.id == id) {
        return Err(ApiError::kinded(
            mx_proto::ErrorReason::InvalidState,
            "orgSnippet",
            "this snippet belongs to your organization; ask an admin to change it",
        ));
    }
    Ok(())
}

pub async fn save(d: &Arc<Daemon>, p: SnippetSaveParams) -> ApiResult<Snippet> {
    let name = p.name.trim().to_owned();
    if name.is_empty() || name.chars().count() > MAX_NAME_CHARS {
        return Err(ApiError::invalid_params(format!(
            "name must be 1–{MAX_NAME_CHARS} characters"
        )));
    }
    if p.body.trim().is_empty() || p.body.chars().count() > MAX_BODY_CHARS {
        return Err(ApiError::invalid_params(format!(
            "body must be 1–{MAX_BODY_CHARS} characters"
        )));
    }
    let keyword = p
        .keyword
        .map(|k| k.trim().to_owned())
        .filter(|k| !k.is_empty());
    if let Some(k) = &keyword
        && !valid_keyword(k)
    {
        return Err(ApiError::invalid_params(
            "keyword must be 1–32 lowercase letters, digits or dashes",
        ));
    }
    if let Some(id) = p.id.clone() {
        refuse_org(d, &id)?;
        let i2 = id.clone();
        if d.store
            .read_async(move |r| snippets::find(r, &i2))
            .await?
            .is_none()
        {
            return Err(ApiError::not_found(format!("snippet {id} not found")));
        }
    }
    let s = d
        .store
        .write_async(move |w| {
            snippets::save(w, p.id.as_deref(), &name, keyword.as_deref(), &p.body)
        })
        .await?;
    Ok(s)
}

pub async fn delete(d: &Arc<Daemon>, id: &str) -> ApiResult<()> {
    refuse_org(d, id)?;
    let id = id.to_owned();
    d.store
        .write_async(move |w| snippets::delete(w, &id))
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keywords() {
        assert!(valid_keyword("fix-tests"));
        assert!(valid_keyword("a1"));
        assert!(!valid_keyword(""));
        assert!(!valid_keyword("Fix"));
        assert!(!valid_keyword("with space"));
        assert!(!valid_keyword(&"a".repeat(33)));
    }
}
