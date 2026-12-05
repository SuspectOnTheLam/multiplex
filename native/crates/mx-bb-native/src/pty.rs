//! Terminals (hot path H4), reusing `native/crates/mx-pty`.
//!
//! Seam: `TerminalPtyAdapter` (`apps/host-daemon/src/terminals/
//! terminal-manager.ts`). bb's `TerminalManager` keeps its batching,
//! scrollback, sequence numbers, 1 MiB / 512 KiB flow control, DA-query
//! answers and exit retention; the addon replaces node-pty underneath it.
//! Unix only (POSIX sessions and process groups); Windows keeps node-pty.
//!
//! JS API:
//! - `ptySpawn({ file, args, env, cwd, cols, rows }, onReady)` ->
//!   `NativePty` over [`mx_pty::raw::RawPty`]: node-pty's spawn, termios,
//!   exit codes and exit timing, without a helper binary or a fork of the
//!   host. `env` is the complete environment as `KEY=VALUE` strings.
//!   `onReady()` runs on the JS thread when output or the exit is ready; the
//!   caller then pulls with `takeOutput(maxBytes)` until it returns `null`
//!   (which re-arms `onReady`) and checks `takeExit()`. Output is UTF-8,
//!   sanitized exactly like node-pty's `StringDecoder` + `Buffer.from` round
//!   trip, as `Buffer`s that never split a character.
//! - `class Utf8Sanitizer`: the same sanitizer on its own (`push(bytes)`,
//!   `finish()`), for differential tests against `StringDecoder`.
//! - `class TerminalMirror(cols, rows, scrollback)`: the mx-pty vt100
//!   headless mirror (`process(bytes)`, `screenText()`, `tailText(n)`,
//!   `snapshot(maxHistory)`, `resize`, `title`).

pub const SUPPORTED: bool = cfg!(unix);

#[cfg(unix)]
pub use mx_pty::Mirror;
#[cfg(unix)]
pub use mx_pty::raw::{RawExit, RawPty, RawSpawnOptions};
#[cfg(unix)]
pub use mx_pty::utf8::Utf8Sanitizer;

#[cfg(all(unix, feature = "napi-bindings"))]
mod bindings {
    use napi::bindgen_prelude::*;
    use napi::threadsafe_function::ThreadsafeFunctionCallMode;
    use napi_derive::napi;

    fn size(cols: u32, rows: u32) -> Result<(u16, u16)> {
        let fits = |v: u32, max: u16| v >= 1 && v <= u32::from(max);
        if !fits(cols, mx_pty::MAX_COLS) || !fits(rows, mx_pty::MAX_ROWS) {
            return Err(Error::new(
                Status::InvalidArg,
                format!("invalid terminal size {cols}x{rows}"),
            ));
        }
        Ok((cols as u16, rows as u16))
    }

    #[napi(object)]
    pub struct PtySpawnOptions {
        pub file: String,
        pub args: Vec<String>,
        pub env: Vec<String>,
        pub cwd: String,
        pub cols: u32,
        pub rows: u32,
    }

    #[napi(object)]
    pub struct PtyExit {
        pub exit_code: i32,
        pub signal: i32,
    }

    #[napi]
    pub struct NativePty {
        inner: mx_pty::raw::RawPty,
    }

    #[napi]
    pub fn pty_spawn(options: PtySpawnOptions, on_ready: Function<(), ()>) -> Result<NativePty> {
        let (cols, rows) = size(options.cols, options.rows)?;
        let tsfn = on_ready
            .build_threadsafe_function::<()>()
            .callee_handled::<false>()
            .build()?;
        let notify: mx_pty::raw::Notify = Box::new(move || {
            tsfn.call((), ThreadsafeFunctionCallMode::NonBlocking);
        });
        let inner = mx_pty::raw::RawPty::spawn(
            mx_pty::raw::RawSpawnOptions {
                file: options.file,
                args: options.args,
                env: options.env,
                cwd: options.cwd.into(),
                cols,
                rows,
            },
            notify,
        )
        .map_err(|e| Error::new(Status::GenericFailure, e.to_string()))?;
        Ok(NativePty { inner })
    }

    #[napi]
    impl NativePty {
        #[napi(getter)]
        pub fn pid(&self) -> i32 {
            self.inner.pid()
        }

        #[napi]
        pub fn take_output(&self, max_bytes: u32) -> Option<Buffer> {
            self.inner.take_output(max_bytes as usize).map(Buffer::from)
        }

        #[napi]
        pub fn take_exit(&self) -> Option<PtyExit> {
            self.inner.take_exit().map(|exit| PtyExit {
                exit_code: exit.exit_code,
                signal: exit.signal,
            })
        }

        #[napi]
        pub fn write(&self, data: &[u8]) {
            self.inner.write(data);
        }

        #[napi]
        pub fn resize(&self, cols: u32, rows: u32) -> Result<()> {
            let (cols, rows) = size(cols, rows)?;
            self.inner
                .resize(cols, rows)
                .map_err(|e| Error::new(Status::GenericFailure, e.to_string()))
        }

        #[napi]
        pub fn pause(&self) {
            self.inner.pause();
        }

        #[napi]
        pub fn resume(&self) {
            self.inner.resume();
        }

        #[napi]
        pub fn has_exited(&self) -> bool {
            self.inner.has_exited()
        }

        #[napi]
        pub fn kill(&self, signal: i32) -> bool {
            self.inner.kill(signal)
        }

        #[napi]
        pub fn close(&self) {
            self.inner.close();
        }
    }

    #[napi(js_name = "Utf8Sanitizer")]
    pub struct JsUtf8Sanitizer {
        inner: mx_pty::utf8::Utf8Sanitizer,
    }

    impl Default for JsUtf8Sanitizer {
        fn default() -> Self {
            Self::new()
        }
    }

    #[napi]
    impl JsUtf8Sanitizer {
        #[napi(constructor)]
        pub fn new() -> Self {
            JsUtf8Sanitizer {
                inner: mx_pty::utf8::Utf8Sanitizer::new(),
            }
        }

        #[napi]
        pub fn push(&mut self, data: &[u8]) -> Buffer {
            let mut out = Vec::with_capacity(data.len());
            self.inner.push(data, &mut out);
            out.into()
        }

        #[napi]
        pub fn finish(&mut self) -> Buffer {
            let mut out = Vec::new();
            self.inner.finish(&mut out);
            out.into()
        }
    }

    #[napi]
    pub struct TerminalMirror {
        inner: mx_pty::Mirror,
    }

    #[napi]
    impl TerminalMirror {
        #[napi(constructor)]
        pub fn new(cols: u32, rows: u32, scrollback: Option<u32>) -> Self {
            TerminalMirror {
                inner: mx_pty::Mirror::new(
                    cols.clamp(1, mx_pty::MAX_COLS as u32) as u16,
                    rows.clamp(1, mx_pty::MAX_ROWS as u32) as u16,
                    scrollback.unwrap_or(1000) as usize,
                ),
            }
        }

        #[napi]
        pub fn process(&mut self, data: Buffer) {
            self.inner.process(&data);
        }

        #[napi]
        pub fn resize(&mut self, cols: u32, rows: u32) {
            self.inner.resize(
                cols.clamp(1, mx_pty::MAX_COLS as u32) as u16,
                rows.clamp(1, mx_pty::MAX_ROWS as u32) as u16,
            );
        }

        #[napi]
        pub fn screen_text(&self) -> String {
            self.inner.screen_text()
        }

        #[napi]
        pub fn tail_text(&mut self, lines: u32) -> String {
            self.inner.tail_text(lines as usize)
        }

        #[napi]
        pub fn snapshot(&mut self, max_history: u32) -> Buffer {
            self.inner.snapshot(max_history as usize).into()
        }

        #[napi(getter)]
        pub fn title(&self) -> Option<String> {
            self.inner.title().map(str::to_string)
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::{Mirror, RawPty, RawSpawnOptions, Utf8Sanitizer};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    #[test]
    fn mirror_renders_text_and_title() {
        let mut m = Mirror::new(20, 4, 100);
        m.process(b"\x1b]0;build\x07hello\r\nworld");
        assert_eq!(m.screen_text(), "hello\nworld");
        assert_eq!(m.title(), Some("build"));
        assert_eq!(m.tail_text(1), "world");
        let snapshot = m.snapshot(10);
        let mut replay = Mirror::new(20, 4, 100);
        replay.process(&snapshot);
        assert_eq!(replay.screen_text(), "hello\nworld");
    }

    #[test]
    fn sanitizer_matches_lossy_decoding() {
        let mut s = Utf8Sanitizer::new();
        let mut out = Vec::new();
        s.push(b"ok \xff \xe2\x82", &mut out);
        s.push(b"\xac.", &mut out);
        s.finish(&mut out);
        assert_eq!(out, "ok \u{FFFD} €.".as_bytes());
    }

    #[test]
    fn raw_pty_runs_through_the_addon_reexport() {
        let notified = Arc::new(Mutex::new(0));
        let counter = Arc::clone(&notified);
        let pty = RawPty::spawn(
            RawSpawnOptions {
                file: "/bin/sh".into(),
                args: vec!["-c".into(), "printf addon".into()],
                env: vec!["PATH=/usr/bin:/bin".into()],
                cwd: "/".into(),
                cols: 80,
                rows: 24,
            },
            Box::new(move || *counter.lock().unwrap() += 1),
        )
        .unwrap();
        let mut output = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        let exit = loop {
            while let Some(chunk) = pty.take_output(1024) {
                output.extend_from_slice(&chunk);
            }
            if let Some(exit) = pty.take_exit() {
                break exit;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(output, b"addon");
        assert_eq!(exit.exit_code, 0);
        assert!(*notified.lock().unwrap() >= 1);
    }
}
