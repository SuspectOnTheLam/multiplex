//! `project.*` (protocols §6.4.1): multi-repo projects, and how the
//! settings of their repositories merge for a project workspace.

use std::collections::BTreeMap;
use std::sync::Arc;

use mx_proto::m3::shared::Prompts;
use mx_proto::m4::Project;
use mx_proto::m4::lifecycle::{
    ProjectCreateParams, ProjectEffectiveSettings, ProjectEnvKey, ProjectListResult, ProjectScript,
    ProjectUpdateParams,
};
use mx_proto::{ErrorReason, Repo, WorkspaceState};
use mx_store::Queries;
use mx_store::m4::projects as store;

use super::invalid_params_kinded;
use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};

/// Longest project name.
pub const MAX_NAME_CHARS: usize = 100;

fn clean_name(name: &str) -> ApiResult<String> {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() {
        return Err(ApiError::invalid_params("the project needs a name"));
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(ApiError::invalid_params(format!(
            "a project name is at most {MAX_NAME_CHARS} characters"
        )));
    }
    Ok(name)
}

fn check_repo_ids(ids: &[String]) -> ApiResult<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for id in ids {
        let id = id.trim();
        if !id.is_empty() && !out.iter().any(|x| x == id) {
            out.push(id.to_owned());
        }
    }
    if out.len() < 2 {
        return Err(invalid_params_kinded(
            "tooFewRepos",
            "a project needs at least two repositories",
        ));
    }
    Ok(out)
}

fn duplicate_name(name: &str) -> ApiError {
    ApiError::kinded(
        ErrorReason::InvalidState,
        "duplicateName",
        format!("a project named “{name}” already exists"),
    )
}

fn map_store(e: mx_store::StoreError, name: &str) -> ApiError {
    match e {
        mx_store::StoreError::Conflict(_) => duplicate_name(name),
        e => ApiError::from(e),
    }
}

/// `project.list`.
pub async fn list(d: &Arc<Daemon>) -> ApiResult<ProjectListResult> {
    let projects = d.store.read_async(|r| store::list(r)).await?;
    Ok(ProjectListResult { projects })
}

/// `project.create`.
pub async fn create(d: &Arc<Daemon>, p: ProjectCreateParams) -> ApiResult<Project> {
    let name = clean_name(&p.name)?;
    let ids = check_repo_ids(&p.repo_ids)?;
    let n = name.clone();
    let project = d
        .store
        .write_async(move |w| {
            if store::find_by_name(w, &n)?.is_some() {
                return Err(mx_store::StoreError::Conflict(n.clone()));
            }
            store::create(w, &n, &ids)
        })
        .await
        .map_err(|e| map_store(e, &name))?;
    d.state_changed();
    Ok(project)
}

/// `project.update` (a new repo list affects new workspaces only).
pub async fn update(d: &Arc<Daemon>, p: ProjectUpdateParams) -> ApiResult<Project> {
    let name = p.name.as_deref().map(clean_name).transpose()?;
    let ids = p.repo_ids.as_deref().map(check_repo_ids).transpose()?;
    let (id, n) = (p.id.clone(), name.clone());
    let project = d
        .store
        .write_async(move |w| {
            if let Some(n) = &n
                && store::find_by_name(w, n)?.is_some_and(|other| other.id != id)
            {
                return Err(mx_store::StoreError::Conflict(n.clone()));
            }
            store::update(w, &id, n.as_deref(), ids.as_deref())
        })
        .await
        .map_err(|e| map_store(e, name.as_deref().unwrap_or_default()))?;
    d.state_changed();
    Ok(project)
}

/// `project.delete`: refused (`INVALID_STATE` `hasWorkspaces`) while the
/// project has workspaces that are not archived. Archived ones keep their
/// members and can still be restored or deleted.
pub async fn delete(d: &Arc<Daemon>, id: &str) -> ApiResult<()> {
    let id = id.to_owned();
    d.store
        .write_async(
            move |w| -> Result<Result<(), usize>, mx_store::StoreError> {
                store::get(w, &id)?;
                let live = store::workspace_ids(w, &id)?
                    .into_iter()
                    .filter_map(|wid| w.get_workspace(&wid).ok())
                    .filter(|ws| ws.state != WorkspaceState::Archived)
                    .count();
                if live > 0 {
                    return Ok(Err(live));
                }
                store::delete(w, &id)?;
                Ok(Ok(()))
            },
        )
        .await?
        .map_err(|n| {
            ApiError::kinded(
                ErrorReason::InvalidState,
                "hasWorkspaces",
                format!(
                    "archive the project's {n} workspace{} before deleting it",
                    if n == 1 { "" } else { "s" }
                ),
            )
        })?;
    d.state_changed();
    Ok(())
}

/// The project and its repositories, in project order.
pub async fn load(d: &Daemon, id: &str) -> ApiResult<(Project, Vec<Repo>)> {
    let id = id.to_owned();
    Ok(d.store
        .read_async(move |r| {
            let p = store::get(r, &id)?;
            let repos = p
                .repo_ids
                .iter()
                .map(|rid| r.get_repo(rid))
                .collect::<mx_store::Result<Vec<_>>>()?;
            Ok((p, repos))
        })
        .await?)
}

/// `project.effectiveSettings`.
pub async fn effective_settings_for(
    d: &Arc<Daemon>,
    id: &str,
) -> ApiResult<ProjectEffectiveSettings> {
    let (_, repos) = load(d, id).await?;
    let settings = d.settings().await?;
    let mut env: Vec<(String, Vec<String>)> = Vec::new();
    for repo in &repos {
        env.push((repo.id.clone(), repo_env_keys(d, repo).await));
    }
    Ok(effective_settings(
        &repos,
        settings.m3.archive_on_merge,
        &env,
    ))
}

/// The keys a repository sets in a workspace's environment: its stored
/// vars and the keys of its env files (read from the main checkout).
async fn repo_env_keys(d: &Daemon, repo: &Repo) -> Vec<String> {
    let repo2 = repo.clone();
    let cfg = d
        .store
        .read_async(move |r| {
            mx_store::m3::env_vars::get(r, mx_proto::m3::lifecycle::EnvScope::Repo, Some(&repo2.id))
        })
        .await
        .unwrap_or_default();
    let mut keys: Vec<String> = cfg.vars.iter().map(|v| v.key.clone()).collect();
    let main = std::path::PathBuf::from(&repo.path);
    let mut files = cfg.files.clone();
    for f in &repo.settings.env_files {
        if !files.contains(f) {
            files.push(f.clone());
        }
    }
    let file_keys = crate::error::blocking(move || {
        Ok::<_, ApiError>(
            files
                .iter()
                .flat_map(|f| crate::m3::lifecycle::env::read_env_file(Some(&main), f))
                .map(|(k, _)| k)
                .collect::<Vec<_>>(),
        )
    })
    .await
    .unwrap_or_default();
    keys.extend(file_keys);
    keys.retain(|k| !cfg.unset.contains(k));
    let mut seen = std::collections::HashSet::new();
    keys.retain(|k| seen.insert(k.clone()));
    keys
}

/// The folder name of each member inside a project workspace: the repo's
/// name as a path segment, `-2`, `-3`… on a collision.
pub fn member_dirs(repos: &[Repo]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for r in repos {
        let base = crate::paths::safe_segment(&r.name);
        let base = if base.is_empty() || base == ".multiplex" {
            "repo".to_owned()
        } else {
            base
        };
        let mut name = base.clone();
        let mut n = 2;
        while out.iter().any(|d| d.eq_ignore_ascii_case(&name)) {
            name = format!("{base}-{n}");
            n += 1;
        }
        out.push(name);
    }
    out
}

/// One prompt merged over the members: each repo's text prefixed "In the
/// <dir> repository: ", in project order.
fn merge_prompt(parts: &[(&str, Option<&String>)]) -> Option<String> {
    let texts: Vec<String> = parts
        .iter()
        .filter_map(|(dir, t)| {
            t.map(|t| t.trim())
                .filter(|t| !t.is_empty())
                .map(|t| format!("In the {dir} repository: {t}"))
        })
        .collect();
    (!texts.is_empty()).then(|| texts.join("\n\n"))
}

/// The repositories' prompts merged for a project (§6.4.1).
pub fn merged_prompts(repos: &[Repo], dirs: &[String]) -> Prompts {
    let pick = |f: fn(&Prompts) -> Option<&String>| -> Option<String> {
        let parts: Vec<(&str, Option<&String>)> = repos
            .iter()
            .zip(dirs)
            .map(|(r, d)| (d.as_str(), f(&r.settings.prompts)))
            .collect();
        merge_prompt(&parts)
    };
    Prompts {
        general: pick(|p| p.general.as_ref()),
        code_review: pick(|p| p.code_review.as_ref()),
        create_pr: pick(|p| p.create_pr.as_ref()),
        fix_errors: pick(|p| p.fix_errors.as_ref()),
        resolve_conflicts: pick(|p| p.resolve_conflicts.as_ref()),
        rename_branch: pick(|p| p.rename_branch.as_ref()),
    }
}

/// Archive on merge applies to a project workspace only when every member
/// has it on (each repo's setting, else the user's default).
pub fn archive_on_merge(repos: &[Repo], default_on: bool) -> bool {
    !repos.is_empty()
        && repos
            .iter()
            .all(|r| r.settings.archive_on_merge.unwrap_or(default_on))
}

/// What a project workspace runs with (`project.effectiveSettings`).
/// `env` holds each repo's env keys, in project order.
pub fn effective_settings(
    repos: &[Repo],
    default_aom: bool,
    env: &[(String, Vec<String>)],
) -> ProjectEffectiveSettings {
    let dirs = member_dirs(repos);
    let scripts = |f: fn(&Repo) -> &String| -> Vec<ProjectScript> {
        repos
            .iter()
            .zip(&dirs)
            .filter(|(r, _)| !f(r).trim().is_empty())
            .map(|(r, d)| ProjectScript {
                repo_id: r.id.clone(),
                dir: d.clone(),
                script: f(r).clone(),
            })
            .collect()
    };
    let mut conflicts = Vec::new();
    // Env: the primary's keys first; another member only adds keys not set
    // yet.
    let mut owner: BTreeMap<String, String> = BTreeMap::new();
    let mut env_keys = Vec::new();
    let mut shadowed: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (rid, keys) in env {
        for k in keys {
            match owner.get(k) {
                None => {
                    owner.insert(k.clone(), rid.clone());
                    env_keys.push(ProjectEnvKey {
                        key: k.clone(),
                        repo_id: rid.clone(),
                    });
                }
                Some(o) if o != rid => shadowed.entry(k.clone()).or_default().push(rid.clone()),
                Some(_) => {}
            }
        }
    }
    let dir_of = |rid: &str| {
        repos
            .iter()
            .zip(&dirs)
            .find(|(r, _)| r.id == rid)
            .map(|(_, d)| d.clone())
            .unwrap_or_else(|| rid.to_owned())
    };
    for (k, others) in &shadowed {
        let winner = dir_of(&owner[k]);
        let losers: Vec<String> = others.iter().map(|r| dir_of(r)).collect();
        conflicts.push(format!(
            "{k} is set by {winner} and {}; the value from {winner} is used",
            losers.join(", ")
        ));
    }
    let modes: std::collections::HashSet<_> = repos.iter().map(|r| r.settings.run_mode).collect();
    if modes.len() > 1 {
        conflicts
            .push("The repositories use different run modes; actions run one at a time".to_owned());
    }
    let aom = archive_on_merge(repos, default_aom);
    if !aom
        && repos
            .iter()
            .any(|r| r.settings.archive_on_merge.unwrap_or(default_aom))
    {
        conflicts.push("Archive on merge is off because not every repository has it on".to_owned());
    }
    ProjectEffectiveSettings {
        setup_scripts: scripts(|r| &r.settings.setup_script),
        archive_scripts: scripts(|r| &r.settings.archive_script),
        env_keys,
        prompts: merged_prompts(repos, &dirs),
        archive_on_merge: aom,
        conflicts,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn repo(id: &str, name: &str) -> Repo {
        serde_json::from_value(json!({
            "id": id, "name": name, "path": format!("/r/{name}"), "defaultBranch": "main",
            "remote": "origin", "createdAt": 0, "updatedAt": 0, "revision": 1
        }))
        .unwrap()
    }

    #[test]
    fn dirs_dedupe() {
        let rs = [
            repo("1", "api"),
            repo("2", "web"),
            repo("3", "API"),
            repo("4", "a/b"),
        ];
        assert_eq!(member_dirs(&rs), vec!["api", "web", "API-2", "a-b"]);
    }

    #[test]
    fn names_and_repos() {
        assert_eq!(clean_name("  My   app ").unwrap(), "My app");
        assert!(clean_name(" ").is_err());
        assert!(clean_name(&"x".repeat(101)).is_err());
        let e = check_repo_ids(&["a".into(), "a".into()]).unwrap_err();
        assert_eq!(e.0.code, -32602);
        assert_eq!(e.kind(), Some("tooFewRepos"));
        assert_eq!(
            check_repo_ids(&["a".into(), " b ".into(), "a".into()]).unwrap(),
            vec!["a", "b"]
        );
    }

    #[test]
    fn merged_settings() {
        let mut api = repo("1", "api");
        api.settings.setup_script = "make deps".into();
        api.settings.prompts.general = Some("Use Go 1.22.".into());
        api.settings.archive_on_merge = Some(true);
        let mut web = repo("2", "web");
        web.settings.archive_script = "rm -rf out".into();
        web.settings.prompts.general = Some("Use pnpm.".into());
        web.settings.archive_on_merge = Some(false);
        web.settings.run_mode = mx_proto::m3::panel::RunMode::Concurrent;
        let env = vec![
            (
                "1".to_owned(),
                vec!["API_URL".to_owned(), "PORT".to_owned()],
            ),
            (
                "2".to_owned(),
                vec!["API_URL".to_owned(), "NEXT_KEY".to_owned()],
            ),
        ];
        let e = effective_settings(&[api.clone(), web.clone()], false, &env);
        assert_eq!(e.setup_scripts.len(), 1);
        assert_eq!(e.setup_scripts[0].dir, "api");
        assert_eq!(e.archive_scripts[0].dir, "web");
        assert_eq!(
            e.env_keys
                .iter()
                .map(|k| (k.key.as_str(), k.repo_id.as_str()))
                .collect::<Vec<_>>(),
            vec![("API_URL", "1"), ("PORT", "1"), ("NEXT_KEY", "2")]
        );
        assert_eq!(
            e.prompts.general.as_deref(),
            Some("In the api repository: Use Go 1.22.\n\nIn the web repository: Use pnpm.")
        );
        assert!(!e.archive_on_merge);
        assert_eq!(e.conflicts.len(), 3, "{:?}", e.conflicts);
        assert!(e.conflicts[0].starts_with("API_URL is set by api and web"));
        web.settings.archive_on_merge = Some(true);
        assert!(archive_on_merge(&[api, web], false));
    }
}
