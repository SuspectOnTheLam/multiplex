//! `artifact.*` (protocols §6.4.7): publishing workspace artifacts to the
//! cloud (`/v1/artifacts`), versions, visibility, content and comments.
//!
//! `artifact.publish` reads the file the way `workspace.readFile` does
//! (panel's M3 rules: inside the worktree, archived workspaces read kept
//! `.multiplex/` files), accepts only `.multiplex/` paths and
//! `.html`/`.htm`/`.md` files (Markdown is rendered to a page), and
//! remembers workspace path → artifact id in `artifact_publications`, so
//! publishing the same file again adds a version. It runs as a job of kind
//! `artifactPublish` for progress.

use std::path::Path;
use std::sync::Arc;

use mx_proto::local::IdParams;
use mx_proto::m4::cloud::{
    ArtifactCommentParams, ArtifactPublishParams, ArtifactPublishedParams,
    ArtifactResolveCommentParams, ArtifactScope, ArtifactSetVisibilityParams,
    ArtifactVersionParams, ArtifactVisibility, MAX_ARTIFACT_BYTES, PublishedArtifact,
};
use mx_proto::m4::shared::job_kinds;
use mx_proto::rpc::Empty;
use mx_proto::{ErrorReason, Settings};
use mx_store::Queries;
use mx_store::m4::artifact_publications::{self as pubs, ArtifactPublication};
use reqwest::Method;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::Params;
use super::org::{invalid_kind, is_offline, seg};
use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult, blocking};
use crate::m4::{params, to_value};

pub async fn dispatch(d: &Arc<Daemon>, method: &str, p: &Params) -> Option<ApiResult<Value>> {
    Some(match method {
        "artifact.publish" => match params::<ArtifactPublishParams>(p) {
            Ok(p) => publish(d, p).await.and_then(to_value),
            Err(e) => Err(e),
        },
        "artifact.published" => published(d, p).await,
        "artifact.versions" => versions(d, p).await,
        "artifact.content" => content(d, p).await,
        "artifact.setVisibility" => set_visibility(d, p).await,
        "artifact.unpublish" => unpublish(d, p).await,
        "artifact.comments" => comments(d, p).await,
        "artifact.comment" => comment(d, p).await,
        "artifact.resolveComment" => resolve_comment(d, p).await,
        _ => return None,
    })
}

/// Maps a cloud error of an `artifact.*` call to the §6.4.7 kinds.
fn artifact_error(e: ApiError) -> ApiError {
    match e.kind() {
        Some("offline") => ApiError::kinded(
            ErrorReason::InvalidState,
            "offline",
            "the Multiplex cloud can't be reached; try again when you're online",
        ),
        Some("forbidden" | "notOwner") => ApiError::kinded(
            ErrorReason::InvalidState,
            "notOwner",
            "only the person who published this artifact can do this",
        ),
        Some("personalOrg") => invalid_kind(
            "personalOrg",
            "a personal organization has no members to share with; choose Private or Public",
        ),
        _ => e,
    }
}

fn decode<T: DeserializeOwned>(v: Value, what: &str) -> ApiResult<T> {
    serde_json::from_value(v)
        .map_err(|e| ApiError::internal(format!("the cloud sent an unexpected {what}: {e}")))
}

async fn api(d: &Daemon, method: Method, path: &str, body: Option<Value>) -> ApiResult<Value> {
    d.cloud
        .api(method, path, body)
        .await
        .map_err(artifact_error)
}

/// Artifact ids are UUIDs (anything else cannot exist).
fn artifact_path(id: &str) -> ApiResult<String> {
    let ok = (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-');
    if !ok {
        return Err(ApiError::not_found(format!("artifact {id} not found")));
    }
    Ok(format!("/v1/artifacts/{}", seg(id)))
}

// ---- publishing ------------------------------------------------------------------------

/// The kinds of file that publish.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    Html,
    Markdown,
}

/// Checks a publish path: workspace-relative, inside `.multiplex/`, no
/// `..`, and an `.html`/`.htm`/`.md` file. Returns the normalized path.
pub fn check_path(path: &str) -> ApiResult<(String, SourceKind)> {
    let p = path.trim().trim_start_matches("./");
    let inside = p.starts_with(".multiplex/")
        && !p.split('/').any(|c| c == ".." || c.is_empty())
        && !p.contains('\\')
        && p.len() > ".multiplex/".len();
    if !inside {
        return Err(invalid_kind(
            "path",
            "only files in the workspace's .multiplex folder can be published",
        ));
    }
    let ext = Path::new(p)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let kind = match ext.as_str() {
        "html" | "htm" => SourceKind::Html,
        "md" | "markdown" => SourceKind::Markdown,
        _ => {
            return Err(invalid_kind(
                "fileType",
                "only HTML and Markdown artifacts can be published",
            ));
        }
    };
    Ok((p.to_owned(), kind))
}

/// The title of a published file: the given one, the page's `<title>` or
/// first heading, else the file name.
pub fn title_for(given: Option<&str>, path: &str, kind: SourceKind, text: &str) -> String {
    if let Some(t) = given.map(str::trim).filter(|t| !t.is_empty()) {
        return t.chars().take(200).collect();
    }
    let head: String = text.chars().take(4096).collect();
    let found = match kind {
        SourceKind::Html => {
            crate::m3::panel::artifacts::title_of(mx_proto::m3::panel::ArtifactKind::Html, &head)
        }
        SourceKind::Markdown => crate::m3::panel::artifacts::title_of(
            mx_proto::m3::panel::ArtifactKind::Markdown,
            &head,
        ),
    };
    found
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| {
            Path::new(path)
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "Artifact".to_owned())
        })
        .chars()
        .take(200)
        .collect()
}

fn settings_now(d: &Daemon) -> ApiResult<Settings> {
    Ok(d.store.read(|r| r.get_settings())?)
}

/// The org an artifact is published to: the given one, else the active
/// org, else the personal org.
fn publish_org(s: &Settings, given: Option<&str>) -> ApiResult<String> {
    if let Some(o) = given.filter(|o| !o.is_empty()) {
        return Ok(o.to_owned());
    }
    if let Some(o) = s.m3.active_org_id.clone().filter(|o| !o.is_empty()) {
        return Ok(o);
    }
    s.account
        .as_ref()
        .map(|a| a.user_id.clone())
        .ok_or_else(|| ApiError::unauthenticated("not signed in to Multiplex"))
}

/// `artifact.publish`.
pub async fn publish(d: &Arc<Daemon>, p: ArtifactPublishParams) -> ApiResult<PublishedArtifact> {
    if !d.cloud.is_signed_in() {
        return Err(ApiError::unauthenticated("not signed in to Multiplex"));
    }
    let (path, kind) = check_path(&p.path)?;
    let s = settings_now(d)?;
    let org = publish_org(&s, p.org_id.as_deref())?;
    let personal = s.account.as_ref().is_some_and(|a| a.user_id == org);
    if personal && p.visibility == ArtifactVisibility::Org {
        return Err(invalid_kind(
            "personalOrg",
            "a personal organization has no members to share with; choose Private or Public",
        ));
    }
    // Read the file (panel's rules), at most 2 MiB.
    let root = crate::m3::panel::artifacts::read_root(d, &p.workspace_id, &path).await?;
    let rel = path.clone();
    let file = blocking(move || {
        crate::m2::files::read_file(&root, &rel, Some(MAX_ARTIFACT_BYTES as u64), false)
    })
    .await?;
    if file.truncated {
        return Err(too_large());
    }
    if file.binary {
        return Err(invalid_kind("fileType", "this file is not text"));
    }
    let text = file.text.unwrap_or_default();
    let title = title_for(p.title.as_deref(), &path, kind, &text);
    let html = match kind {
        SourceKind::Html => text,
        SourceKind::Markdown => super::markdown::document(&title, &text),
    };
    if html.len() > MAX_ARTIFACT_BYTES {
        return Err(too_large());
    }
    let name = Path::new(&path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.clone());

    // A job for progress; the result comes back to this request.
    let (tx, rx) = tokio::sync::oneshot::channel();
    let ws_id = p.workspace_id.clone();
    let visibility = p.visibility;
    crate::m3::jobs::spawn_with(
        d,
        job_kinds::ARTIFACT_PUBLISH,
        format!("Publishing {name}"),
        false,
        move |ctx| async move {
            ctx.progress("Uploading", Some(0.2));
            let r = upload(ctx.daemon(), &ws_id, &path, &org, &title, visibility, html).await;
            let out = r
                .as_ref()
                .map(|a| Some(json!({"artifactId": a.id, "version": a.version, "url": a.url})));
            let out = match out {
                Ok(v) => Ok(v),
                Err(e) => Err(e.clone()),
            };
            let _ = tx.send(r);
            out
        },
    );
    rx.await
        .map_err(|_| ApiError::internal("the publish job ended unexpectedly"))?
}

fn too_large() -> ApiError {
    invalid_kind(
        "tooLarge",
        format!(
            "artifacts are at most {} MiB",
            MAX_ARTIFACT_BYTES / (1024 * 1024)
        ),
    )
}

/// Creates the artifact or adds a version, and remembers the publication.
async fn upload(
    d: &Arc<Daemon>,
    ws_id: &str,
    path: &str,
    org: &str,
    title: &str,
    visibility: ArtifactVisibility,
    html: String,
) -> ApiResult<PublishedArtifact> {
    let (w, rel) = (ws_id.to_owned(), path.to_owned());
    let existing = d.store.read_async(move |r| pubs::get(r, &w, &rel)).await?;
    let mut published: Option<PublishedArtifact> = None;
    if let Some(prev) = &existing {
        let v = api(
            d,
            Method::POST,
            &format!("{}/versions", artifact_path(&prev.artifact_id)?),
            Some(json!({"html": html})),
        )
        .await;
        match v {
            Ok(v) => {
                let mut a: PublishedArtifact = decode(v, "artifact")?;
                if a.visibility != visibility || a.title != title {
                    a = decode(
                        api(
                            d,
                            Method::PATCH,
                            &artifact_path(&a.id)?,
                            Some(json!({"visibility": visibility, "title": title})),
                        )
                        .await?,
                        "artifact",
                    )?;
                }
                published = Some(a);
            }
            // Unpublished elsewhere (or no longer ours): publish anew.
            Err(e) if e.is(ErrorReason::NotFound) || e.kind() == Some("notOwner") => {}
            Err(e) => return Err(e),
        }
    }
    let a = match published {
        Some(a) => a,
        None => decode(
            api(
                d,
                Method::POST,
                "/v1/artifacts",
                Some(json!({"orgId": org, "title": title, "visibility": visibility, "html": html})),
            )
            .await?,
            "artifact",
        )?,
    };
    let row = ArtifactPublication {
        workspace_id: ws_id.to_owned(),
        path: path.to_owned(),
        artifact_id: a.id.clone(),
        version: a.version,
        visibility: a.visibility.as_str().to_owned(),
        url: a.url.clone(),
        updated_at: a.updated_at,
    };
    d.store.write_async(move |w| pubs::upsert(w, &row)).await?;
    Ok(PublishedArtifact {
        workspace_id: Some(ws_id.to_owned()),
        path: Some(path.to_owned()),
        ..a
    })
}

/// Fills `workspaceId`/`path` of the artifacts this device published.
fn with_local(d: &Daemon, mut list: Vec<PublishedArtifact>) -> Vec<PublishedArtifact> {
    let local = d.store.read(|r| pubs::list(r, None)).unwrap_or_default();
    for a in &mut list {
        if let Some(p) = local.iter().find(|p| p.artifact_id == a.id) {
            a.workspace_id = Some(p.workspace_id.clone());
            a.path = Some(p.path.clone());
        }
    }
    list
}

/// The offline cache of one list: per signed-in user (another account
/// never sees it) and per filter (`mine` with and without `orgId` differ).
fn list_cache_key(user: &str, scope: ArtifactScope, org: Option<&str>) -> String {
    match scope {
        ArtifactScope::Mine => match org.filter(|o| !o.is_empty()) {
            Some(o) => format!("cache.artifacts.{user}.mine.{o}"),
            None => format!("cache.artifacts.{user}.mine"),
        },
        ArtifactScope::Org => format!("cache.artifacts.{user}.org.{}", org.unwrap_or("")),
    }
}

/// `artifact.published`: mine, or the org's (default: the active org).
async fn published(d: &Arc<Daemon>, p: &Params) -> ApiResult<Value> {
    let p: ArtifactPublishedParams = params(p)?;
    let s = settings_now(d)?;
    let org = match p.scope {
        ArtifactScope::Mine => p.org_id.clone().filter(|o| !o.is_empty()),
        ArtifactScope::Org => Some(publish_org(&s, p.org_id.as_deref())?),
    };
    let mut q = format!(
        "/v1/artifacts?scope={}",
        match p.scope {
            ArtifactScope::Mine => "mine",
            ArtifactScope::Org => "org",
        }
    );
    if let Some(o) = &org {
        q.push_str(&format!("&orgId={}", seg(o)));
    }
    let user = s
        .account
        .as_ref()
        .map(|a| a.user_id.clone())
        .unwrap_or_default();
    let key = list_cache_key(&user, p.scope, org.as_deref());
    match api(d, Method::GET, &q, None).await {
        Ok(v) => {
            let list: Vec<PublishedArtifact> = decode(
                v.get("artifacts").cloned().unwrap_or(json!([])),
                "artifact list",
            )?;
            let list = with_local(d, list);
            let json = serde_json::to_string(&list)?;
            let k = key.clone();
            let _ = d
                .store
                .write_async(move |w| w.put_internal(&k, &json))
                .await;
            Ok(json!({ "artifacts": list }))
        }
        Err(e) if is_offline(&e) => {
            let cached: Option<Vec<PublishedArtifact>> = super::cached(d, &key);
            match cached {
                Some(list) => Ok(json!({ "artifacts": list, "stale": true })),
                None => Err(e),
            }
        }
        Err(e) => Err(e),
    }
}

async fn versions(d: &Arc<Daemon>, p: &Params) -> ApiResult<Value> {
    let p: IdParams = params(p)?;
    let v = api(
        d,
        Method::GET,
        &format!("{}/versions", artifact_path(&p.id)?),
        None,
    )
    .await?;
    let r: mx_proto::m4::cloud::ArtifactVersionsResult = decode(v, "version list")?;
    to_value(r)
}

async fn content(d: &Arc<Daemon>, p: &Params) -> ApiResult<Value> {
    let p: ArtifactVersionParams = params(p)?;
    let mut path = format!("{}/content", artifact_path(&p.id)?);
    if let Some(v) = p.version {
        path.push_str(&format!("?version={v}"));
    }
    let v = api(d, Method::GET, &path, None).await?;
    let r: mx_proto::m4::cloud::ArtifactContentResult = decode(v, "artifact content")?;
    to_value(r)
}

async fn set_visibility(d: &Arc<Daemon>, p: &Params) -> ApiResult<Value> {
    let p: ArtifactSetVisibilityParams = params(p)?;
    let v = api(
        d,
        Method::PATCH,
        &artifact_path(&p.id)?,
        Some(json!({"visibility": p.visibility})),
    )
    .await?;
    let a: PublishedArtifact = decode(v, "artifact")?;
    // Keep the local record in step.
    let (id, vis) = (a.id.clone(), a.visibility.as_str().to_owned());
    let _ = d
        .store
        .write_async(move |w| {
            if let Some(mut row) = pubs::find_by_artifact(w, &id)? {
                row.visibility = vis;
                pubs::upsert(w, &row)?;
            }
            Ok::<_, mx_store::StoreError>(())
        })
        .await;
    to_value(with_local(d, vec![a]).remove(0))
}

async fn unpublish(d: &Arc<Daemon>, p: &Params) -> ApiResult<Value> {
    let p: IdParams = params(p)?;
    api(d, Method::DELETE, &artifact_path(&p.id)?, None).await?;
    let id = p.id.clone();
    d.store
        .write_async(move |w| pubs::delete_by_artifact(w, &id))
        .await?;
    to_value(Empty {})
}

async fn comments(d: &Arc<Daemon>, p: &Params) -> ApiResult<Value> {
    let p: ArtifactVersionParams = params(p)?;
    let mut path = format!("{}/comments", artifact_path(&p.id)?);
    if let Some(v) = p.version {
        path.push_str(&format!("?version={v}"));
    }
    let v = api(d, Method::GET, &path, None).await?;
    let r: mx_proto::m4::cloud::ArtifactCommentsResult = decode(v, "comment list")?;
    to_value(r)
}

/// The longest comment.
pub const MAX_COMMENT_CHARS: usize = 5000;

async fn comment(d: &Arc<Daemon>, p: &Params) -> ApiResult<Value> {
    let p: ArtifactCommentParams = params(p)?;
    let body = p.body.trim();
    if body.is_empty() || body.chars().count() > MAX_COMMENT_CHARS {
        return Err(ApiError::invalid_params(format!(
            "comments are 1–{MAX_COMMENT_CHARS} characters"
        )));
    }
    let mut req = json!({"version": p.version, "body": body});
    if let Some(a) = &p.anchor {
        req["anchor"] = to_value(a)?;
    }
    let v = api(
        d,
        Method::POST,
        &format!("{}/comments", artifact_path(&p.id)?),
        Some(req),
    )
    .await?;
    let c: mx_proto::m4::cloud::ArtifactComment = decode(v, "comment")?;
    to_value(c)
}

async fn resolve_comment(d: &Arc<Daemon>, p: &Params) -> ApiResult<Value> {
    let p: ArtifactResolveCommentParams = params(p)?;
    let v = api(
        d,
        Method::PATCH,
        &format!("{}/comments/{}", artifact_path(&p.id)?, seg(&p.comment_id)),
        Some(json!({"resolved": p.resolved})),
    )
    .await?;
    let c: mx_proto::m4::cloud::ArtifactComment = decode(v, "comment")?;
    to_value(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        assert_eq!(
            check_path(".multiplex/artifacts/report.html").unwrap(),
            (
                ".multiplex/artifacts/report.html".to_owned(),
                SourceKind::Html
            )
        );
        assert_eq!(
            check_path("./.multiplex/plans/p.md").unwrap().1,
            SourceKind::Markdown
        );
        for bad in [
            "src/index.html",
            ".multiplex/../secret.html",
            "/etc/x.html",
            ".multiplex/",
            ".multiplex//x.html",
        ] {
            assert_eq!(check_path(bad).unwrap_err().kind(), Some("path"), "{bad}");
        }
        assert_eq!(
            check_path(".multiplex/a.png").unwrap_err().kind(),
            Some("fileType")
        );
    }

    #[test]
    fn titles() {
        assert_eq!(
            title_for(Some(" Mine "), "x.html", SourceKind::Html, ""),
            "Mine"
        );
        assert_eq!(
            title_for(
                None,
                ".multiplex/r.html",
                SourceKind::Html,
                "<title>Report</title>"
            ),
            "Report"
        );
        assert_eq!(
            title_for(
                None,
                ".multiplex/plans/p.md",
                SourceKind::Markdown,
                "# The plan\n"
            ),
            "The plan"
        );
        assert_eq!(
            title_for(None, ".multiplex/notes.md", SourceKind::Markdown, "text"),
            "notes"
        );
    }

    #[test]
    fn ids() {
        assert!(artifact_path("0190f0a0-0000-7000-8000-000000000001").is_ok());
        assert!(artifact_path("../etc").is_err());
        assert!(artifact_path("").is_err());
    }
}
