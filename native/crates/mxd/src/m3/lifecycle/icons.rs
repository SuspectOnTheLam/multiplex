//! Repo icons (feature `repoMeta`; protocols §5.4.1): favicon candidates in
//! the checkout, uploads and SF Symbols. Images are stored as a 128×128 PNG
//! in `<dataDir>/icons/<repoId>.png`.

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::Engine;
use mx_proto::Repo;
use mx_proto::m3::lifecycle::{
    RepoFaviconCandidatesResult, RepoIcon, RepoIconData, RepoIconInput, RepoIconKind,
    RepoIconSource,
};
use mx_store::Queries;

use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult, blocking};

/// Largest image accepted.
pub const MAX_ICON_BYTES: u64 = 5 * 1024 * 1024;
/// Stored size.
pub const ICON_SIZE: u32 = 128;

/// Folders searched for icons, and the file names that count.
const DIRS: &[&str] = &[
    "",
    "public",
    "static",
    "app",
    "assets",
    "src",
    "src/app",
    "public/images",
    "images",
];
const NAMES: &[&str] = &[
    "favicon.svg",
    "favicon.png",
    "favicon.ico",
    "icon.svg",
    "icon.png",
    "apple-touch-icon.png",
    "logo.svg",
    "logo.png",
];

/// Where a repo's icon image is stored.
pub fn icon_path(d: &Daemon, repo_id: &str) -> PathBuf {
    d.paths
        .data_dir
        .join("icons")
        .join(format!("{}.png", crate::paths::safe_segment(repo_id)))
}

/// Repo-relative icon files, best first.
pub fn candidates(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for dir in DIRS {
        for name in NAMES {
            let rel = if dir.is_empty() {
                (*name).to_owned()
            } else {
                format!("{dir}/{name}")
            };
            let p = root.join(&rel);
            if std::fs::symlink_metadata(&p).is_ok_and(|m| m.is_file() && m.len() <= MAX_ICON_BYTES)
            {
                out.push(rel);
            }
        }
    }
    out
}

/// Decodes any supported image into a 128×128 PNG (aspect kept, centred on
/// transparency). ICO and SVG go through macOS's own converters.
pub fn to_png(bytes: &[u8], hint: &str) -> ApiResult<Vec<u8>> {
    if bytes.len() as u64 > MAX_ICON_BYTES {
        return Err(ApiError::invalid_params("the image is larger than 5 MiB"));
    }
    let img = match image::load_from_memory(bytes) {
        Ok(i) => i,
        Err(_) => image::load_from_memory(&convert_with_system(bytes, hint)?)
            .map_err(|e| ApiError::invalid_params(format!("unsupported image: {e}")))?,
    };
    let fitted = img.resize(ICON_SIZE, ICON_SIZE, image::imageops::FilterType::Lanczos3);
    let mut canvas = image::RgbaImage::new(ICON_SIZE, ICON_SIZE);
    let (w, h) = (fitted.width(), fitted.height());
    image::imageops::overlay(
        &mut canvas,
        &fitted.to_rgba8(),
        ((ICON_SIZE - w) / 2) as i64,
        ((ICON_SIZE - h) / 2) as i64,
    );
    let mut out = Vec::new();
    image::DynamicImage::ImageRgba8(canvas)
        .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
        .map_err(|e| ApiError::internal(format!("encoding the icon: {e}")))?;
    Ok(out)
}

/// ICO via `sips`, SVG via Quick Look (`qlmanage -t`): both ship with macOS.
fn convert_with_system(bytes: &[u8], hint: &str) -> ApiResult<Vec<u8>> {
    let dir = tempfile_dir()?;
    let is_svg = hint.contains("svg") || bytes.starts_with(b"<svg") || bytes.starts_with(b"<?xml");
    let input = dir.join(if is_svg { "in.svg" } else { "in.ico" });
    std::fs::write(&input, bytes)?;
    let out = if is_svg {
        let status = std::process::Command::new("/usr/bin/qlmanage")
            .args(["-t", "-s", "256", "-o"])
            .arg(&dir)
            .arg(&input)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()?;
        let p = dir.join("in.svg.png");
        if !status.success() || !p.is_file() {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(ApiError::invalid_params("this SVG could not be rendered"));
        }
        p
    } else {
        let p = dir.join("out.png");
        let status = std::process::Command::new("/usr/bin/sips")
            .args(["-s", "format", "png"])
            .arg(&input)
            .arg("--out")
            .arg(&p)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()?;
        if !status.success() || !p.is_file() {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(ApiError::invalid_params("unsupported image format"));
        }
        p
    };
    let data = std::fs::read(&out)?;
    let _ = std::fs::remove_dir_all(&dir);
    Ok(data)
}

fn tempfile_dir() -> std::io::Result<PathBuf> {
    let dir = std::env::temp_dir().join(format!("mx-icon-{}", crate::new_id()));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn valid_color(c: &str) -> bool {
    c.len() == 7 && c.starts_with('#') && c[1..].chars().all(|x| x.is_ascii_hexdigit())
}

/// `repo.faviconCandidates`.
pub async fn favicon_candidates(
    d: &Arc<Daemon>,
    id: String,
) -> ApiResult<RepoFaviconCandidatesResult> {
    let repo = d.store.read_async(move |r| r.get_repo(&id)).await?;
    let root = PathBuf::from(&repo.path);
    Ok(RepoFaviconCandidatesResult {
        paths: blocking(move || Ok::<_, ApiError>(candidates(&root))).await?,
    })
}

/// `repo.setIcon`.
pub async fn set_icon(d: &Arc<Daemon>, id: String, source: RepoIconInput) -> ApiResult<Repo> {
    let rid = id.clone();
    let repo = d.store.read_async(move |r| r.get_repo(&rid)).await?;
    let dest = icon_path(d, &id);
    let now = crate::now_ms();
    let icon = match source {
        RepoIconInput::None => {
            let _ = std::fs::remove_file(&dest);
            None
        }
        RepoIconInput::Symbol { symbol, color } => {
            let symbol = symbol.trim().to_owned();
            if symbol.is_empty()
                || symbol.len() > 80
                || !symbol
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '.')
            {
                return Err(ApiError::invalid_params("not an SF Symbol name"));
            }
            if let Some(c) = &color
                && !valid_color(c)
            {
                return Err(ApiError::invalid_params("color must be #RRGGBB"));
            }
            let _ = std::fs::remove_file(&dest);
            Some(RepoIcon {
                kind: RepoIconKind::Symbol,
                source: None,
                symbol: Some(symbol),
                color,
                updated_at: now,
            })
        }
        RepoIconInput::Favicon { path } => {
            let root = PathBuf::from(&repo.path);
            let dest2 = dest.clone();
            blocking(move || -> ApiResult<()> {
                let rel = match path {
                    Some(p) => p,
                    None => candidates(&root)
                        .into_iter()
                        .next()
                        .ok_or_else(|| ApiError::not_found("no icon found in this repository"))?,
                };
                let rel_path = Path::new(&rel);
                if rel_path.is_absolute()
                    || rel_path
                        .components()
                        .any(|c| matches!(c, std::path::Component::ParentDir))
                {
                    return Err(ApiError::invalid_params(
                        "path must be inside the repository",
                    ));
                }
                let full = root.join(rel_path);
                let meta = std::fs::symlink_metadata(&full)
                    .map_err(|_| ApiError::not_found(format!("{rel} not found")))?;
                if !meta.is_file() || meta.len() > MAX_ICON_BYTES {
                    return Err(ApiError::invalid_params(format!(
                        "{rel} is not a usable image"
                    )));
                }
                let png = to_png(&std::fs::read(&full)?, &rel)?;
                write_icon(&dest2, &png)
            })
            .await?;
            Some(RepoIcon {
                kind: RepoIconKind::Image,
                source: Some(RepoIconSource::Favicon),
                symbol: None,
                color: None,
                updated_at: now,
            })
        }
        RepoIconInput::Data { data_b64, mime } => {
            let dest2 = dest.clone();
            blocking(move || -> ApiResult<()> {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(data_b64.trim())
                    .map_err(|_| ApiError::invalid_params("dataB64 is not base64"))?;
                let png = to_png(&bytes, &mime)?;
                write_icon(&dest2, &png)
            })
            .await?;
            Some(RepoIcon {
                kind: RepoIconKind::Image,
                source: Some(RepoIconSource::Upload),
                symbol: None,
                color: None,
                updated_at: now,
            })
        }
    };
    let repo = d
        .store
        .write_async(move |w| {
            w.update_repo(
                &id,
                mx_store::RepoUpdate {
                    icon: Some(icon),
                    ..Default::default()
                },
            )
        })
        .await?;
    d.state_changed();
    Ok(repo)
}

fn write_icon(dest: &Path, png: &[u8]) -> ApiResult<()> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = dest.with_extension("png.tmp");
    std::fs::write(&tmp, png)?;
    std::fs::rename(&tmp, dest)?;
    Ok(())
}

/// `repo.iconData`: the stored image, or `None`.
pub async fn icon_data(d: &Arc<Daemon>, id: String) -> ApiResult<Option<RepoIconData>> {
    let rid = id.clone();
    let repo = d.store.read_async(move |r| r.get_repo(&rid)).await?;
    if !repo
        .icon
        .as_ref()
        .is_some_and(|i| i.kind == RepoIconKind::Image)
    {
        return Ok(None);
    }
    let path = icon_path(d, &id);
    match std::fs::read(&path) {
        Ok(b) => Ok(Some(RepoIconData {
            data_b64: base64::engine::general_purpose::STANDARD.encode(b),
            mime: "image/png".to_owned(),
        })),
        Err(_) => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_candidates() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("public")).unwrap();
        std::fs::write(dir.path().join("public/favicon.png"), b"x").unwrap();
        std::fs::write(dir.path().join("favicon.ico"), b"x").unwrap();
        assert_eq!(
            candidates(dir.path()),
            vec!["favicon.ico".to_owned(), "public/favicon.png".to_owned()]
        );
    }

    #[test]
    fn png_round_trip() {
        let img = image::RgbaImage::from_pixel(300, 150, image::Rgba([200, 10, 10, 255]));
        let mut src = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut src), image::ImageFormat::Png)
            .unwrap();
        let out = to_png(&src, "image/png").unwrap();
        let back = image::load_from_memory(&out).unwrap();
        assert_eq!((back.width(), back.height()), (128, 128));
        assert!(to_png(b"not an image", "image/png").is_err());
        assert!(valid_color("#A0b1C2"));
        assert!(!valid_color("red"));
    }
}
