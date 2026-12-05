//! `repo.*` (feature `repoMeta` for the M3 parts; protocols §5.4.1): add
//! (single remote → `Repo.remote`, `-vN` names, `multiplex.json` import),
//! update, reorder, remove `{archiveWorkspaces}`, branches, remotes, the
//! files-to-copy preview and the settings import.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use mx_git::cmd::Cmd;
use mx_proto::local::{Empty, IdParams, RepoAddParams, RepoBranchesResult, RepoUpdateParams};
use mx_proto::m3::lifecycle::{
    FilesToCopySource, GitRemote, RepoFilesToCopyPreviewParams, RepoFilesToCopyPreviewResult,
    RepoImportSettingsResult, RepoRemotesResult, RepoRemoveParams,
};
use mx_proto::{Repo, RepoSettingsPatch, WorkspaceState};
use mx_store::Queries;
use serde_json::Value;

use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult, blocking};

/// Files listed by the preview.
pub const MAX_PREVIEW_FILES: usize = 500;
/// The committed settings file `repo.importSettings` reads.
pub const SETTINGS_FILE: &str = "multiplex.json";

/// `name`, or `name-v2`, `name-v3`… when another repo has it.
pub fn dedupe_name(name: &str, taken: &HashSet<String>) -> String {
    if !taken.contains(name) {
        return name.to_owned();
    }
    (2..)
        .map(|n| format!("{name}-v{n}"))
        .find(|c| !taken.contains(c))
        .expect("an unused name")
}

/// The remote a new repo uses: its only remote, else `origin` when present,
/// else the first one, else `origin`.
pub fn pick_remote(names: &[String]) -> String {
    match names {
        [one] => one.clone(),
        _ if names.iter().any(|n| n == "origin") => "origin".to_owned(),
        [first, ..] => first.clone(),
        [] => mx_proto::entities::DEFAULT_REMOTE.to_owned(),
    }
}

/// `repo.add`: registers a local checkout (or returns the existing repo).
pub async fn add(d: &Arc<Daemon>, p: RepoAddParams) -> ApiResult<Repo> {
    let path = crate::paths::expand_home(p.path.trim());
    if !path.is_absolute() {
        return Err(ApiError::invalid_params("path must be absolute"));
    }
    add_path(d, &path).await
}

/// [`add`] for a path the daemon chose (clone, quick start).
pub async fn add_path(d: &Arc<Daemon>, path: &Path) -> ApiResult<Repo> {
    let p = path.to_path_buf();
    let (info, remotes) = blocking(move || -> mx_git::Result<_> {
        let info = mx_git::repo::inspect(&p)?;
        let remotes = mx_git::repo::remotes(&info.path)?;
        Ok((info, remotes))
    })
    .await?;
    let path_str = info.path.to_string_lossy().into_owned();
    let ps = path_str.clone();
    let (existing, names) = d
        .store
        .read_async(move |r| {
            let names: HashSet<String> = r.list_repos()?.into_iter().map(|r| r.name).collect();
            Ok((r.find_repo_by_path(&ps)?, names))
        })
        .await?;
    if let Some(existing) = existing {
        return Ok(existing);
    }
    let remote_names: Vec<String> = remotes.iter().map(|r| r.0.clone()).collect();
    let remote = pick_remote(&remote_names);
    let remote_url = remotes
        .iter()
        .find(|r| r.0 == remote)
        .map(|r| r.1.clone())
        .or(info.remote_url.clone());
    let name = dedupe_name(&info.name, &names);
    let repo = d
        .store
        .write_async(move |w| {
            w.create_repo(mx_store::NewRepo {
                id: None,
                name,
                path: path_str,
                default_branch: info.default_branch,
                remote_url,
                settings: Default::default(),
                remote: Some(remote),
                display_name: None,
            })
        })
        .await?;
    d.state_changed();
    // A committed multiplex.json seeds the settings (best effort).
    match import_settings(d, &repo.id).await {
        Ok(r) if r.imported => return Ok(r.repo),
        Ok(_) => {}
        Err(e) => tracing::debug!(repo = %repo.id, "settings not imported: {}", e.message()),
    }
    Ok(repo)
}

/// `repo.update`.
pub async fn update(d: &Arc<Daemon>, p: RepoUpdateParams) -> ApiResult<Repo> {
    let rid = p.id.clone();
    let repo = d.store.read_async(move |r| r.get_repo(&rid)).await?;
    if let Some(b) = &p.default_branch {
        let (path, b) = (PathBuf::from(&repo.path), b.clone());
        blocking(move || mx_git::repo::validate_branch_name(&path, &b)).await?;
    }
    if let Some(name) = &p.display_name.clone().flatten()
        && name.chars().count() > 100
    {
        return Err(ApiError::invalid_params(
            "displayName must be at most 100 characters",
        ));
    }
    let mut remote_url = None;
    if let Some(remote) = &p.remote {
        let (path, rem) = (PathBuf::from(&repo.path), remote.clone());
        let found = blocking(move || mx_git::repo::remotes(&path)).await?;
        match found.iter().find(|r| &r.0 == remote) {
            Some(r) => remote_url = Some(Some(r.1.clone())),
            None => {
                return Err(ApiError::invalid_params(format!(
                    "the repository has no remote {rem:?}"
                )));
            }
        }
    }
    if let Some(s) = &p.settings
        && let Some(prefix) = &s.branch_prefix
        && !prefix.is_empty()
    {
        let (path, probe) = (PathBuf::from(&repo.path), format!("{prefix}x"));
        blocking(move || mx_git::repo::validate_branch_name(&path, &probe))
            .await
            .map_err(|_| {
                ApiError::invalid_params(format!("{prefix:?} is not a valid branch prefix"))
            })?;
    }
    let id = p.id.clone();
    let repo = d
        .store
        .write_async(move |w| {
            w.update_repo(
                &id,
                mx_store::RepoUpdate {
                    default_branch: p.default_branch,
                    settings: p.settings,
                    display_name: p
                        .display_name
                        .map(|n| n.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())),
                    hidden: p.hidden,
                    remote: p.remote,
                    remote_url,
                    ..Default::default()
                },
            )
        })
        .await?;
    d.state_changed();
    Ok(repo)
}

/// `repo.reorder {ids}`: listed repos first, in that order.
pub async fn reorder(d: &Arc<Daemon>, ids: Vec<String>) -> ApiResult<Empty> {
    d.store
        .write_async(move |w| {
            let all = w.list_repos()?;
            for r in &all {
                let pos = ids.iter().position(|i| i == &r.id).map(|p| p as i64);
                if r.sort_order != pos {
                    w.update_repo(
                        &r.id,
                        mx_store::RepoUpdate {
                            sort_order: Some(pos),
                            ..Default::default()
                        },
                    )?;
                }
            }
            Ok(())
        })
        .await?;
    d.state_changed();
    Ok(Empty {})
}

/// Waits until a workspace leaves `archiving`.
async fn wait_archived(d: &Daemon, id: &str) -> ApiResult<()> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15 * 60);
    loop {
        let wid = id.to_owned();
        let ws = d.store.read_async(move |r| r.get_workspace(&wid)).await?;
        match ws.state {
            WorkspaceState::Archived => return Ok(()),
            WorkspaceState::Archiving if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            _ => {
                return Err(ApiError::invalid_state(format!(
                    "{} could not be archived: {}",
                    ws.title,
                    ws.failure.map(|f| f.message).unwrap_or_default()
                )));
            }
        }
    }
}

/// `repo.remove {archiveWorkspaces}`: with `true`, archives every live
/// workspace first (one at a time); then removes the repo, its workspaces'
/// rows, its env vars and its icon.
///
/// M4 projects: a repository that belongs to a project is refused
/// (`INVALID_STATE` `kind: "inProject"`); a project workspace with a
/// worktree in it counts as one of its workspaces (archived with
/// `archiveWorkspaces`, else refused), and its archived project workspaces
/// are deleted first, so every member's refs are cleaned up.
pub async fn remove(d: &Arc<Daemon>, p: RepoRemoveParams) -> ApiResult<Empty> {
    let id = p.id.clone();
    let (repo, projects, workspaces) = d
        .store
        .read_async(move |r| {
            let repo = r.get_repo(&id)?;
            let projects: Vec<String> = mx_store::m4::projects::list(r)?
                .into_iter()
                .filter(|pr| pr.repo_ids.contains(&id))
                .map(|pr| pr.name)
                .collect();
            let workspaces: Vec<_> = r
                .list_workspaces(None)?
                .into_iter()
                .filter(|w| uses_repo(w, &id))
                .collect();
            Ok((repo, projects, workspaces))
        })
        .await?;
    if let Some(name) = projects.first() {
        return Err(ApiError::kinded(
            mx_proto::ErrorReason::InvalidState,
            "inProject",
            format!(
                "{} is part of the project {name}. Remove it from the project, or delete the project, first.",
                repo.display_name.as_deref().unwrap_or(&repo.name)
            ),
        ));
    }
    let live: Vec<_> = workspaces
        .iter()
        .filter(|w| w.state != WorkspaceState::Archived)
        .collect();
    if p.archive_workspaces == Some(true) {
        for ws in &live {
            if ws.state != WorkspaceState::Archiving {
                crate::workspace::archive(d, &ws.id).await?;
            }
            wait_archived(d, &ws.id).await?;
        }
    } else if let Some(ws) = live.first() {
        return Err(ApiError::invalid_state(format!(
            "repo has an unarchived workspace ({})",
            ws.dir_name
        )));
    }
    // Archived project workspaces: deleted the full way (every member's
    // worktree folder, refs and branch), not only their rows.
    for ws in workspaces.iter().filter(|w| w.project_id.is_some()) {
        crate::workspace::delete(d, &ws.id).await?;
    }
    let id = p.id.clone();
    let sessions: Vec<String> = d
        .store
        .read_async(move |r| {
            let mut ids = Vec::new();
            for ws in r.list_workspaces(Some(&id))? {
                ids.extend(r.list_sessions(Some(&ws.id))?.into_iter().map(|s| s.id));
            }
            Ok(ids)
        })
        .await?;
    let id = p.id.clone();
    d.store.write_async(move |w| w.delete_repo(&id)).await?;
    for s in sessions {
        d.forget_session(&s);
    }
    if let Err(e) = super::env::forget_repo(d, &p.id).await {
        tracing::warn!(repo = %p.id, "env not cleaned up: {}", e.message());
    }
    let _ = std::fs::remove_file(super::icons::icon_path(d, &p.id));
    d.state_changed();
    Ok(Empty {})
}

/// Whether a workspace has a worktree in the repository: its own, or a
/// member's in a project workspace.
fn uses_repo(ws: &mx_proto::Workspace, repo_id: &str) -> bool {
    ws.repo_id == repo_id || ws.members.iter().flatten().any(|m| m.repo_id == repo_id)
}

/// `repo.branches`.
pub async fn branches(d: &Arc<Daemon>, p: IdParams) -> ApiResult<RepoBranchesResult> {
    let repo = d.store.read_async(move |r| r.get_repo(&p.id)).await?;
    let path = PathBuf::from(&repo.path);
    let b = blocking(move || mx_git::repo::branches(&path)).await?;
    Ok(RepoBranchesResult {
        local: b.local,
        remote: b.remote,
        default: repo.default_branch,
    })
}

/// `repo.remotes`.
pub async fn remotes(d: &Arc<Daemon>, id: String) -> ApiResult<RepoRemotesResult> {
    let repo = d.store.read_async(move |r| r.get_repo(&id)).await?;
    let path = PathBuf::from(&repo.path);
    let list = blocking(move || mx_git::repo::remotes(&path)).await?;
    Ok(RepoRemotesResult {
        remotes: list
            .into_iter()
            .map(|(name, fetch_url, push_url)| GitRemote {
                name,
                push_url: if push_url.is_empty() {
                    fetch_url.clone()
                } else {
                    push_url
                },
                fetch_url,
            })
            .collect(),
    })
}

/// The patterns of a `.worktreeinclude` (comments and blanks dropped).
fn include_patterns(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_owned)
        .collect()
}

/// `repo.filesToCopyPreview {patterns?}`: what a new workspace would get,
/// with the given patterns (unsaved edits) or the saved ones.
pub async fn files_to_copy_preview(
    d: &Arc<Daemon>,
    p: RepoFilesToCopyPreviewParams,
) -> ApiResult<RepoFilesToCopyPreviewResult> {
    let id = p.id.clone();
    let repo = d.store.read_async(move |r| r.get_repo(&id)).await?;
    let main = PathBuf::from(&repo.path);
    let globs = p.patterns.unwrap_or(repo.settings.files_to_copy.clone());
    blocking(move || -> ApiResult<RepoFilesToCopyPreviewResult> {
        let (source, mut files) = mx_git::copy::list_files_to_copy(&main, &globs)?;
        let (source, patterns) = match source {
            mx_git::PatternSource::WorktreeInclude => (
                FilesToCopySource::Worktreeinclude,
                include_patterns(
                    &std::fs::read_to_string(main.join(mx_git::copy::WORKTREE_INCLUDE))
                        .unwrap_or_default(),
                ),
            ),
            mx_git::PatternSource::Settings => (
                FilesToCopySource::Settings,
                globs
                    .iter()
                    .filter(|g| !g.trim().is_empty())
                    .cloned()
                    .collect(),
            ),
            mx_git::PatternSource::Default => (
                FilesToCopySource::Default,
                mx_git::copy::DEFAULT_FILES_TO_COPY
                    .iter()
                    .map(|s| (*s).to_owned())
                    .collect(),
            ),
        };
        let truncated = files.len() > MAX_PREVIEW_FILES;
        files.truncate(MAX_PREVIEW_FILES);
        Ok(RepoFilesToCopyPreviewResult {
            source,
            patterns,
            files,
            truncated,
        })
    })
    .await
}

/// Reads `multiplex.json` into a settings patch. Accepts the
/// `RepoSettings` keys, plus `scripts: {setup, run, archive}`.
pub fn parse_settings_file(text: &str) -> ApiResult<RepoSettingsPatch> {
    let mut v: Value = serde_json::from_str(text)
        .map_err(|e| ApiError::invalid_params(format!("{SETTINGS_FILE} is not valid JSON: {e}")))?;
    let obj = v
        .as_object_mut()
        .ok_or_else(|| ApiError::invalid_params(format!("{SETTINGS_FILE} must be an object")))?;
    if let Some(Value::Object(scripts)) = obj.remove("scripts") {
        for (k, key) in [
            ("setup", "setupScript"),
            ("run", "runScript"),
            ("archive", "archiveScript"),
        ] {
            if let Some(s) = scripts.get(k) {
                obj.entry(key).or_insert(s.clone());
            }
        }
    }
    // Never imported: where this was imported from.
    obj.remove("importedFrom");
    serde_json::from_value(v).map_err(|e| ApiError::invalid_params(format!("{SETTINGS_FILE}: {e}")))
}

/// `repo.importSettings`: the committed `multiplex.json` on
/// `<remote>/<default>` (or the local default branch), once per blob.
pub async fn import_settings(d: &Arc<Daemon>, id: &str) -> ApiResult<RepoImportSettingsResult> {
    let rid = id.to_owned();
    let repo = d.store.read_async(move |r| r.get_repo(&rid)).await?;
    let path = PathBuf::from(&repo.path);
    let (remote, default) = (repo.remote.clone(), repo.default_branch.clone());
    let found = blocking(move || -> mx_git::Result<Option<(String, String)>> {
        for rev in [format!("{remote}/{default}"), default.clone()] {
            let spec = format!("{rev}:{SETTINGS_FILE}");
            if let Some(sha) = Cmd::git(&path)
                .args(["rev-parse", "--verify", "--quiet", &spec])
                .opt_text()?
            {
                let text = Cmd::git(&path).args(["show", &spec]).text()?;
                return Ok(Some((sha.trim().to_owned(), text)));
            }
        }
        Ok(None)
    })
    .await?;
    let Some((sha, text)) = found else {
        return Ok(RepoImportSettingsResult {
            imported: false,
            from: None,
            repo,
        });
    };
    let from = format!("{SETTINGS_FILE}@{}", &sha[..sha.len().min(12)]);
    if repo.settings.imported_from.as_deref() == Some(from.as_str()) {
        return Ok(RepoImportSettingsResult {
            imported: false,
            from: Some(from),
            repo,
        });
    }
    let patch = parse_settings_file(&text)?;
    let id = repo.id.clone();
    let from2 = from.clone();
    let repo = d
        .store
        .write_async(move |w| {
            w.update_repo(
                &id,
                mx_store::RepoUpdate {
                    settings: Some(patch),
                    imported_from: Some(Some(from2)),
                    ..Default::default()
                },
            )
        })
        .await?;
    d.state_changed();
    Ok(RepoImportSettingsResult {
        imported: true,
        from: Some(from),
        repo,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_remotes() {
        let taken: HashSet<String> = ["app".into(), "app-v2".into()].into();
        assert_eq!(dedupe_name("app", &taken), "app-v3");
        assert_eq!(dedupe_name("web", &taken), "web");
        assert_eq!(pick_remote(&["upstream".into()]), "upstream");
        assert_eq!(pick_remote(&["fork".into(), "origin".into()]), "origin");
        assert_eq!(pick_remote(&["a".into(), "b".into()]), "a");
        assert_eq!(pick_remote(&[]), "origin");
    }

    #[test]
    fn settings_file() {
        let p = parse_settings_file(
            r#"{"scripts": {"setup": "npm i", "run": "npm run dev"}, "filesToCopy": [".env"], "importedFrom": "x"}"#,
        )
        .unwrap();
        assert_eq!(p.setup_script.as_deref(), Some("npm i"));
        assert_eq!(p.run_script.as_deref(), Some("npm run dev"));
        assert_eq!(p.files_to_copy, Some(vec![".env".to_owned()]));
        assert!(parse_settings_file("[1]").is_err());
    }

    #[test]
    fn include_file_patterns() {
        assert_eq!(
            include_patterns("# c\n.env\n\n config/*.local \n"),
            vec![".env", "config/*.local"]
        );
    }
}
