//! Review comments stored by the daemon (§4.6; owner: git). `add` and `list`
//! work over the store and publish `workspace:<id>` `reviewComments`.

use std::sync::Arc;

use mx_proto::m3::git::{Author, NewReviewComment, ReviewComment, ReviewCommentState};
use mx_proto::{EventBody, Topic};
use mx_store::Queries;

use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};

/// Adds comments to a workspace as drafts.
pub async fn add(
    d: &Arc<Daemon>,
    ws_id: &str,
    comments: Vec<NewReviewComment>,
    author: Author,
    session_id: Option<String>,
) -> ApiResult<Vec<ReviewComment>> {
    if comments.is_empty() {
        return Ok(Vec::new());
    }
    if let Some(c) = comments.iter().find(|c| c.body.trim().is_empty()) {
        return Err(ApiError::invalid_params(format!(
            "the comment on {}:{} is empty",
            c.path, c.line
        )));
    }
    let wid = ws_id.to_owned();
    let added = d
        .store
        .write_async(move |w| {
            w.get_workspace(&wid)?;
            let now = w.now();
            comments
                .into_iter()
                .map(|c| {
                    let rc = ReviewComment {
                        id: crate::new_id(),
                        workspace_id: wid.clone(),
                        path: c.path,
                        line: c.line,
                        side: c.side,
                        line_text: c.line_text,
                        body: c.body,
                        author,
                        session_id: session_id.clone(),
                        state: ReviewCommentState::Draft,
                        content_hash: c.content_hash,
                        created_at: now,
                        updated_at: now,
                    };
                    mx_store::m3::review_comments::insert(w, &rc)
                })
                .collect::<mx_store::Result<Vec<_>>>()
        })
        .await?;
    publish(d, ws_id).await;
    Ok(added)
}

/// A workspace's comments, oldest first.
pub async fn list(d: &Arc<Daemon>, ws_id: &str) -> ApiResult<Vec<ReviewComment>> {
    let wid = ws_id.to_owned();
    Ok(d.store
        .read_async(move |r| {
            r.get_workspace(&wid)?;
            mx_store::m3::review_comments::list(r, &wid)
        })
        .await?)
}

/// Publishes the full list on `workspace:<id>`.
pub async fn publish(d: &Arc<Daemon>, ws_id: &str) {
    let topic = Topic::workspace(ws_id);
    if !d.hub.has_subscribers(&topic) {
        return;
    }
    match list(d, ws_id).await {
        Ok(comments) => d.hub.publish(topic, EventBody::ReviewComments { comments }),
        Err(e) => tracing::warn!(
            workspace = ws_id,
            "review comments unavailable: {}",
            e.message()
        ),
    }
}

// ---- reviewComments.* (protocols.md §5.4.4) ----------------------------------------

use mx_proto::m3::git::{
    NewReviewComment as NewComment, ReviewCommentAddParams, ReviewCommentUpdateParams,
    ReviewCommentsListParams, ReviewCommentsListResult,
};
use mx_proto::m3::shared::IdsParams;

/// `reviewComments.list`.
pub async fn list_method(
    d: &Arc<Daemon>,
    p: ReviewCommentsListParams,
) -> ApiResult<ReviewCommentsListResult> {
    Ok(ReviewCommentsListResult {
        comments: list(d, &p.workspace_id).await?,
    })
}

/// `reviewComments.add` (author `user`).
pub async fn add_method(d: &Arc<Daemon>, p: ReviewCommentAddParams) -> ApiResult<ReviewComment> {
    if p.path.trim().is_empty() {
        return Err(ApiError::invalid_params("path must not be empty"));
    }
    let added = add(
        d,
        &p.workspace_id,
        vec![NewComment {
            path: p.path,
            line: p.line,
            side: p.side,
            line_text: p.line_text,
            body: p.body,
            content_hash: p.content_hash,
        }],
        Author::User,
        None,
    )
    .await?;
    added
        .into_iter()
        .next()
        .ok_or_else(|| ApiError::internal("the comment was not stored"))
}

/// `reviewComments.update`.
pub async fn update_method(
    d: &Arc<Daemon>,
    p: ReviewCommentUpdateParams,
) -> ApiResult<ReviewComment> {
    let body = p.body.trim().to_owned();
    if body.is_empty() {
        return Err(ApiError::invalid_params("body must not be empty"));
    }
    let id = p.id.clone();
    let c = d
        .store
        .write_async(move |w| mx_store::m3::review_comments::update_body(w, &id, &body))
        .await?;
    publish(d, &c.workspace_id).await;
    Ok(c)
}

/// The workspaces the comments `ids` belong to (unknown ids are skipped;
/// the store rejects them).
async fn owners(d: &Arc<Daemon>, ids: &[String]) -> ApiResult<Vec<String>> {
    let ids = ids.to_vec();
    let mut ws: Vec<String> = d
        .store
        .read_async(move |r| {
            ids.iter()
                .map(|id| mx_store::m3::review_comments::find(r, id))
                .collect::<mx_store::Result<Vec<_>>>()
        })
        .await?
        .into_iter()
        .flatten()
        .map(|c| c.workspace_id)
        .collect();
    ws.sort();
    ws.dedup();
    Ok(ws)
}

/// `reviewComments.delete`. NOT_FOUND, deleting nothing, when any id is
/// not a stored comment (the caller's list is stale).
pub async fn delete_method(d: &Arc<Daemon>, p: IdsParams) -> ApiResult<()> {
    let ws = owners(d, &p.ids).await?;
    let ids = p.ids;
    d.store
        .write_async(move |w| mx_store::m3::review_comments::delete(w, &ids))
        .await?;
    for w in ws {
        publish(d, &w).await;
    }
    Ok(())
}

/// `reviewComments.markSent`. NOT_FOUND, changing nothing, when any id is
/// not a stored comment.
pub async fn mark_sent_method(d: &Arc<Daemon>, p: IdsParams) -> ApiResult<()> {
    set_state(d, p.ids, ReviewCommentState::Sent).await
}

/// Sets the state of comments and publishes their workspaces.
pub async fn set_state(
    d: &Arc<Daemon>,
    ids: Vec<String>,
    state: ReviewCommentState,
) -> ApiResult<()> {
    let ws = owners(d, &ids).await?;
    d.store
        .write_async(move |w| mx_store::m3::review_comments::set_state(w, &ids, state))
        .await?;
    for w in ws {
        publish(d, &w).await;
    }
    Ok(())
}
