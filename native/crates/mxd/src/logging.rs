//! Logging: `logs/multiplexd.log` (size-rotated) plus stderr, via tracing.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// Rotate a log once it reaches this size.
pub const MAX_LOG_BYTES: u64 = 8 * 1024 * 1024;
/// Rotated copies kept (`.1` is the newest).
pub const KEEP_LOGS: usize = 3;

/// An append-only log file that rotates itself by size:
/// `name.log` → `name.log.1` → ... → `name.log.<keep>`.
#[derive(Clone)]
pub struct RotatingFile {
    inner: Arc<Mutex<RotInner>>,
}

struct RotInner {
    path: PathBuf,
    max_bytes: u64,
    keep: usize,
    file: Option<File>,
    size: u64,
}

impl RotatingFile {
    pub fn open(path: impl Into<PathBuf>, max_bytes: u64, keep: usize) -> io::Result<Self> {
        let path = path.into();
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let file = open_append(&path)?;
        let size = file.metadata().map(|m| m.len()).unwrap_or(0);
        Ok(RotatingFile {
            inner: Arc::new(Mutex::new(RotInner {
                path,
                max_bytes,
                keep,
                file: Some(file),
                size,
            })),
        })
    }

    pub fn path(&self) -> PathBuf {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .path
            .clone()
    }
}

fn open_append(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
}

impl RotInner {
    fn rotate(&mut self) -> io::Result<()> {
        self.file = None;
        for i in (1..self.keep).rev() {
            let from = rotated(&self.path, i);
            if from.exists() {
                let _ = fs::rename(&from, rotated(&self.path, i + 1));
            }
        }
        if self.keep > 0 {
            let _ = fs::rename(&self.path, rotated(&self.path, 1));
        } else {
            let _ = fs::remove_file(&self.path);
        }
        self.file = Some(open_append(&self.path)?);
        self.size = 0;
        Ok(())
    }
}

fn rotated(path: &Path, i: usize) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(format!(".{i}"));
    PathBuf::from(s)
}

impl Write for RotatingFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.size + buf.len() as u64 > inner.max_bytes && inner.size > 0 {
            inner.rotate()?;
        }
        if inner.file.is_none() {
            let path = inner.path.clone();
            inner.file = Some(open_append(&path)?);
        }
        let n = inner.file.as_mut().expect("file").write(buf)?;
        inner.size += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match inner.file.as_mut() {
            Some(f) => f.flush(),
            None => Ok(()),
        }
    }
}

impl<'a> MakeWriter<'a> for RotatingFile {
    type Writer = RotatingFile;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Installs the global subscriber: the rotating `logs/multiplexd.log` and
/// stderr. `RUST_LOG` / `MULTIPLEX_LOG` override the default `info` filter.
pub fn init(logs_dir: &Path) -> io::Result<()> {
    let file = RotatingFile::open(logs_dir.join("multiplexd.log"), MAX_LOG_BYTES, KEEP_LOGS)?;
    let filter = || {
        std::env::var("MULTIPLEX_LOG")
            .ok()
            .and_then(|s| EnvFilter::try_new(s).ok())
            .or_else(|| EnvFilter::try_from_default_env().ok())
            .unwrap_or_else(|| EnvFilter::new("info"))
    };
    let file_layer = tracing_subscriber::fmt::layer()
        .with_writer(file)
        .with_ansi(false)
        .with_target(true)
        .with_filter(filter());
    let stderr_layer = tracing_subscriber::fmt::layer()
        .with_writer(io::stderr)
        .with_target(false)
        .with_filter(filter());
    let _ = tracing_subscriber::registry()
        .with(file_layer)
        .with(stderr_layer)
        .try_init();
    Ok(())
}

use tracing_subscriber::Layer;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotates_by_size() {
        let dir = tempfile::tempdir().unwrap();
        let mut f = RotatingFile::open(dir.path().join("x.log"), 10, 2).unwrap();
        f.write_all(b"12345678").unwrap();
        f.write_all(b"abcdefgh").unwrap();
        f.write_all(b"ABCDEFGH").unwrap();
        f.flush().unwrap();
        assert_eq!(fs::read(dir.path().join("x.log")).unwrap(), b"ABCDEFGH");
        assert_eq!(fs::read(dir.path().join("x.log.1")).unwrap(), b"abcdefgh");
        assert_eq!(fs::read(dir.path().join("x.log.2")).unwrap(), b"12345678");
        assert!(!dir.path().join("x.log.3").exists());
    }
}
