//! `workspace.addAttachment` / `workspace.removeAttachment` (protocols.md
//! §2.5 M2): files saved under `.multiplex/attachments/<id>/<name>` in the
//! worktree, which `.multiplex/` keeps out of git.

use std::io::Read;
use std::path::{Path, PathBuf};

use base64::Engine;
use mx_proto::local::{Attachment, AttachmentKind, AttachmentSource};

use super::files::mime_for;
use crate::error::{ApiError, ApiResult};

/// The largest attachment.
pub const MAX_ATTACHMENT_BYTES: u64 = 25 * 1024 * 1024;
/// Longest sanitized name, in characters.
pub const MAX_NAME_CHARS: usize = 120;
/// Where attachments live, relative to the worktree.
pub const ATTACHMENTS_DIR: &str = ".multiplex/attachments";

/// A safe file name: the last path component, no `/` or NUL, no leading
/// dots, at most [`MAX_NAME_CHARS`] characters (keeping the extension).
pub fn sanitize_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = last
        .chars()
        .filter(|c| *c != '\0' && !c.is_control())
        .collect();
    let cleaned = cleaned.trim().trim_start_matches('.').trim().to_owned();
    if cleaned.is_empty() {
        return "attachment".to_owned();
    }
    if cleaned.chars().count() <= MAX_NAME_CHARS {
        return cleaned;
    }
    let (stem, ext) = match cleaned.rfind('.') {
        Some(i) if i > 0 && cleaned.len() - i <= 16 => (&cleaned[..i], &cleaned[i..]),
        _ => (cleaned.as_str(), ""),
    };
    let keep = MAX_NAME_CHARS.saturating_sub(ext.chars().count());
    let stem: String = stem.chars().take(keep).collect();
    format!("{stem}{ext}")
}

/// Whether pasted text looks like Markdown (headings, lists, fences, links).
pub fn looks_like_markdown(text: &str) -> bool {
    let mut hits = 0;
    for line in text.lines().take(200) {
        let l = line.trim_start();
        if l.starts_with("# ")
            || l.starts_with("## ")
            || l.starts_with("```")
            || l.starts_with("- [ ]")
            || l.starts_with("> ")
            || (l.starts_with("|") && l.ends_with('|') && l.len() > 2)
        {
            hits += 2;
        } else if l.starts_with("- ") || l.starts_with("* ") || l.starts_with("1. ") {
            hits += 1;
        }
        if l.contains("](") || l.contains("**") {
            hits += 1;
        }
    }
    hits >= 2
}

fn kind_of(mime: Option<&str>, text_source: bool) -> AttachmentKind {
    match mime {
        _ if text_source => AttachmentKind::Text,
        Some(m) if m.starts_with("image/") => AttachmentKind::Image,
        Some(m) if m.starts_with("text/") || m == "application/json" => AttachmentKind::Text,
        _ => AttachmentKind::File,
    }
}

fn too_big() -> ApiError {
    ApiError::invalid_params(format!(
        "attachments are limited to {} MiB",
        MAX_ATTACHMENT_BYTES / (1024 * 1024)
    ))
}

/// Saves an attachment into the worktree `root` (blocking). `text_number`
/// names pasted text (`pasted-text-<n>`).
pub fn add(
    root: &Path,
    id: &str,
    name: &str,
    source: &AttachmentSource,
    text_number: u32,
) -> ApiResult<Attachment> {
    let (bytes, file_name, mime, text_source) = match source {
        AttachmentSource::Path { path } => {
            let p = Path::new(path);
            if !p.is_absolute() {
                return Err(ApiError::invalid_params("path must be absolute"));
            }
            let meta = std::fs::metadata(p).map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => {
                    ApiError::not_found(format!("{path} does not exist"))
                }
                _ => ApiError::invalid_params(format!("{path} cannot be read: {e}")),
            })?;
            if meta.is_dir() {
                return Err(ApiError::invalid_params(
                    "folders can't be attached; mention them with @path instead",
                ));
            }
            if !meta.is_file() {
                return Err(ApiError::invalid_params(format!(
                    "{path} is not a regular file"
                )));
            }
            if meta.len() > MAX_ATTACHMENT_BYTES {
                return Err(too_big());
            }
            let mut buf = Vec::with_capacity(meta.len() as usize);
            std::fs::File::open(p)
                .map_err(|e| ApiError::invalid_params(format!("{path} cannot be read: {e}")))?
                .take(MAX_ATTACHMENT_BYTES + 1)
                .read_to_end(&mut buf)?;
            if buf.len() as u64 > MAX_ATTACHMENT_BYTES {
                return Err(too_big());
            }
            let fallback = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let n = sanitize_name(if name.trim().is_empty() {
                &fallback
            } else {
                name
            });
            let mime = mime_for(&n).map(str::to_owned);
            (buf, n, mime, false)
        }
        AttachmentSource::Data { data_b64, mime } => {
            // Base64 is 4/3 of the bytes; refuse early before decoding.
            if (data_b64.len() as u64) / 4 * 3 > MAX_ATTACHMENT_BYTES + 3 {
                return Err(too_big());
            }
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(data_b64.trim())
                .map_err(|e| ApiError::invalid_params(format!("dataB64 is not base64: {e}")))?;
            if bytes.len() as u64 > MAX_ATTACHMENT_BYTES {
                return Err(too_big());
            }
            let mut n = sanitize_name(name);
            // Give a nameless paste the extension of its type.
            if Path::new(&n).extension().is_none()
                && let Some(ext) = mime.as_deref().and_then(ext_for_mime)
            {
                n = format!("{n}.{ext}");
            }
            let mime = mime.clone().or_else(|| mime_for(&n).map(str::to_owned));
            (bytes, n, mime, false)
        }
        AttachmentSource::Text { text } => {
            if text.len() as u64 > MAX_ATTACHMENT_BYTES {
                return Err(too_big());
            }
            let md = looks_like_markdown(text);
            let ext = if md { "md" } else { "txt" };
            let n = format!("pasted-text-{text_number}.{ext}");
            let mime = Some(if md { "text/markdown" } else { "text/plain" }.to_owned());
            (text.as_bytes().to_vec(), n, mime, true)
        }
    };
    let dir = root.join(ATTACHMENTS_DIR).join(id);
    std::fs::create_dir_all(&dir)?;
    let dest = dir.join(&file_name);
    std::fs::write(&dest, &bytes)?;
    Ok(Attachment {
        id: id.to_owned(),
        path: format!("{ATTACHMENTS_DIR}/{id}/{file_name}"),
        kind: kind_of(mime.as_deref(), text_source),
        size: bytes.len() as u64,
        name: file_name,
        mime,
    })
}

fn ext_for_mime(mime: &str) -> Option<&'static str> {
    Some(match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/tiff" => "tiff",
        "image/heic" => "heic",
        "application/pdf" => "pdf",
        "text/plain" => "txt",
        "text/markdown" => "md",
        "application/json" => "json",
        _ => return None,
    })
}

/// The folder of attachment `id` in `root`; ids are single path segments.
pub fn folder(root: &Path, id: &str) -> ApiResult<PathBuf> {
    let ok = !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if !ok {
        return Err(ApiError::not_found(format!("attachment {id} not found")));
    }
    Ok(root.join(ATTACHMENTS_DIR).join(id))
}

/// Deletes attachment `id` (blocking). `NOT_FOUND` when it does not exist.
pub fn remove(root: &Path, id: &str) -> ApiResult<()> {
    let dir = folder(root, id)?;
    match std::fs::symlink_metadata(&dir) {
        Ok(m) if m.is_dir() => {
            std::fs::remove_dir_all(&dir)?;
            Ok(())
        }
        _ => Err(ApiError::not_found(format!("attachment {id} not found"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_sanitized() {
        assert_eq!(sanitize_name("shot.png"), "shot.png");
        assert_eq!(sanitize_name("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_name(".env"), "env");
        assert_eq!(sanitize_name("  "), "attachment");
        assert_eq!(sanitize_name("a\0b\nc.txt"), "abc.txt");
        let long = format!("{}.png", "x".repeat(300));
        let s = sanitize_name(&long);
        assert_eq!(s.chars().count(), MAX_NAME_CHARS);
        assert!(s.ends_with(".png"));
    }

    #[test]
    fn markdown_detection() {
        assert!(looks_like_markdown("# Title\n\nSome text\n- a\n- b\n"));
        assert!(!looks_like_markdown("just a long log line\nanother line\n"));
    }

    #[test]
    fn add_and_remove() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let a = add(
            root,
            "id1",
            "",
            &AttachmentSource::Data {
                data_b64: "iVBORw==".into(),
                mime: Some("image/png".into()),
            },
            1,
        )
        .unwrap();
        assert_eq!(a.name, "attachment.png");
        assert_eq!(a.kind, AttachmentKind::Image);
        assert_eq!(a.path, ".multiplex/attachments/id1/attachment.png");
        assert_eq!(std::fs::read(root.join(&a.path)).unwrap().len(), 4);
        let t = add(
            root,
            "id2",
            "ignored",
            &AttachmentSource::Text {
                text: "# Notes\n\n- one\n".into(),
            },
            3,
        )
        .unwrap();
        assert_eq!(
            (t.name.as_str(), t.kind),
            ("pasted-text-3.md", AttachmentKind::Text)
        );
        let src = root.join("src.pdf");
        std::fs::write(&src, b"%PDF").unwrap();
        let f = add(
            root,
            "id3",
            "",
            &AttachmentSource::Path {
                path: src.to_string_lossy().into_owned(),
            },
            1,
        )
        .unwrap();
        assert_eq!((f.name.as_str(), f.kind), ("src.pdf", AttachmentKind::File));
        assert_eq!(f.mime.as_deref(), Some("application/pdf"));
        let e = add(
            root,
            "id4",
            "",
            &AttachmentSource::Path {
                path: root.to_string_lossy().into_owned(),
            },
            1,
        )
        .unwrap_err();
        assert_eq!(e.0.code, -32602);
        let e = add(
            root,
            "id5",
            "",
            &AttachmentSource::Path { path: "rel".into() },
            1,
        )
        .unwrap_err();
        assert_eq!(e.0.code, -32602);
        remove(root, "id1").unwrap();
        assert!(!root.join(".multiplex/attachments/id1").exists());
        assert!(
            remove(root, "id1")
                .unwrap_err()
                .is(mx_proto::ErrorReason::NotFound)
        );
        assert!(
            remove(root, "../x")
                .unwrap_err()
                .is(mx_proto::ErrorReason::NotFound)
        );
    }
}
