//! `env_vars` and `env_meta`: user and repo environment variables (M3,
//! owner: lifecycle). Secret values live in the Keychain; their rows keep
//! `value = NULL, secret = 1`.

use mx_proto::m3::lifecycle::{EnvConfig, EnvScope, EnvVar};
use rusqlite::{OptionalExtension, params};

use super::{json_parse, json_text};
use crate::error::Result;
use crate::tx::{Queries, WriteTx};

/// The `(scope, repo_id)` key of a scope: user scope uses `repo_id = ''`.
fn key(scope: EnvScope, repo_id: Option<&str>) -> (&'static str, String) {
    match scope {
        EnvScope::User => ("user", String::new()),
        EnvScope::Repo => ("repo", repo_id.unwrap_or_default().to_owned()),
    }
}

/// A scope's variables (secrets without values), files and unset keys.
pub fn get(q: &impl Queries, scope: EnvScope, repo_id: Option<&str>) -> Result<EnvConfig> {
    let (scope, repo) = key(scope, repo_id);
    let mut stmt = q.conn().prepare_cached(
        "SELECT key, value, secret FROM env_vars WHERE scope = ?1 AND repo_id = ?2 ORDER BY key",
    )?;
    let vars = stmt
        .query_map(params![scope, repo], |r| {
            let secret: bool = r.get(2)?;
            Ok(EnvVar {
                key: r.get(0)?,
                value: if secret { None } else { r.get(1)? },
                secret,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let meta: Option<(String, String)> = q
        .conn()
        .query_row(
            "SELECT files, unset FROM env_meta WHERE scope = ?1 AND repo_id = ?2",
            params![scope, repo],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let (files, unset) = match meta {
        Some((f, u)) => (
            json_parse("env_meta.files", &f)?,
            json_parse("env_meta.unset", &u)?,
        ),
        None => (Vec::new(), Vec::new()),
    };
    Ok(EnvConfig { vars, files, unset })
}

/// Sets one variable. Secrets store no value here.
pub fn set_var(
    w: &mut WriteTx<'_>,
    scope: EnvScope,
    repo_id: Option<&str>,
    var_key: &str,
    value: Option<&str>,
    secret: bool,
) -> Result<()> {
    let (scope, repo) = key(scope, repo_id);
    let now = w.now();
    let value = if secret { None } else { value };
    w.tx.execute(
        "INSERT INTO env_vars (scope, repo_id, key, value, secret, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT (scope, repo_id, key) DO UPDATE SET value = excluded.value,
             secret = excluded.secret, updated_at = excluded.updated_at",
        params![scope, repo, var_key, value, secret, now],
    )?;
    Ok(())
}

pub fn delete_var(
    w: &mut WriteTx<'_>,
    scope: EnvScope,
    repo_id: Option<&str>,
    var_key: &str,
) -> Result<()> {
    let (scope, repo) = key(scope, repo_id);
    w.tx.execute(
        "DELETE FROM env_vars WHERE scope = ?1 AND repo_id = ?2 AND key = ?3",
        params![scope, repo, var_key],
    )?;
    Ok(())
}

/// Replaces a scope's env files and/or unset keys (`None` keeps them).
pub fn set_meta(
    w: &mut WriteTx<'_>,
    scope: EnvScope,
    repo_id: Option<&str>,
    files: Option<&[String]>,
    unset: Option<&[String]>,
) -> Result<()> {
    let current = get(w, scope, repo_id)?;
    let files = files.map(<[String]>::to_vec).unwrap_or(current.files);
    let unset = unset.map(<[String]>::to_vec).unwrap_or(current.unset);
    let (scope, repo) = key(scope, repo_id);
    w.tx.execute(
        "INSERT INTO env_meta (scope, repo_id, files, unset) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (scope, repo_id) DO UPDATE SET files = excluded.files, unset = excluded.unset",
        params![
            scope,
            repo,
            json_text("env_meta.files", &files)?,
            json_text("env_meta.unset", &unset)?
        ],
    )?;
    Ok(())
}

/// Removes everything stored for a repo (on `repo.remove`).
pub fn delete_repo(w: &mut WriteTx<'_>, repo_id: &str) -> Result<()> {
    w.tx.execute(
        "DELETE FROM env_vars WHERE scope = 'repo' AND repo_id = ?1",
        [repo_id],
    )?;
    w.tx.execute(
        "DELETE FROM env_meta WHERE scope = 'repo' AND repo_id = ?1",
        [repo_id],
    )?;
    Ok(())
}
