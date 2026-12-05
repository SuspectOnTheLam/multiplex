//! `section.*`: user-defined sidebar sections (protocols §5.4.5). Sections
//! are part of `state`; every write publishes a state change.

use std::sync::Arc;

use mx_proto::m3::Section;
use mx_proto::m3::shell::{SectionCreateParams, SectionUpdateParams};

use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};

/// The longest section name, in characters.
pub const MAX_NAME_CHARS: usize = 60;

/// A trimmed name of 1–60 characters, or -32602.
pub fn validate_name(name: &str) -> ApiResult<String> {
    let t = name.trim();
    let n = t.chars().count();
    if n == 0 || n > MAX_NAME_CHARS {
        return Err(ApiError::invalid_params(format!(
            "section name must be 1–{MAX_NAME_CHARS} characters"
        )));
    }
    Ok(t.to_owned())
}

/// `section.create`: a new section at the end of the order.
pub async fn create(d: &Arc<Daemon>, p: SectionCreateParams) -> ApiResult<Section> {
    let name = validate_name(&p.name)?;
    let s = d
        .store
        .write_async(move |w| mx_store::m3::sections::create(w, &name))
        .await?;
    d.state_changed();
    Ok(s)
}

/// `section.update`: renames a section (no fields = unchanged).
pub async fn update(d: &Arc<Daemon>, p: SectionUpdateParams) -> ApiResult<Section> {
    let name = p.name.as_deref().map(validate_name).transpose()?;
    let id = p.id;
    let s = d
        .store
        .write_async(move |w| match name {
            Some(n) => mx_store::m3::sections::rename(w, &id, &n),
            None => mx_store::m3::sections::get(w, &id),
        })
        .await?;
    d.state_changed();
    Ok(s)
}

/// `section.reorder`: `ids` first in that order, the rest after them. Every
/// id must name a section.
pub async fn reorder(d: &Arc<Daemon>, ids: Vec<String>) -> ApiResult<()> {
    d.store
        .write_async(move |w| {
            for id in &ids {
                mx_store::m3::sections::get(w, id)?;
            }
            mx_store::m3::sections::reorder(w, &ids)
        })
        .await?;
    d.state_changed();
    Ok(())
}

/// `section.delete`: its workspaces lose `sectionId`.
pub async fn delete(d: &Arc<Daemon>, id: String) -> ApiResult<()> {
    d.store
        .write_async(move |w| mx_store::m3::sections::delete(w, &id))
        .await?;
    d.state_changed();
    Ok(())
}
