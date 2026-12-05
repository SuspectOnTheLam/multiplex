//! Headless terminal mirror.
//!
//! Every chunk delivered to subscribers is also fed into a [`vt100`] parser,
//! so the daemon always knows what the terminal looks like. That gives:
//!
//! - a *rehydrate snapshot*: bytes that, fed into a freshly reset terminal of
//!   the same size, redraw recent scrollback plus the current screen (used by
//!   `pty.open` / `pty.attach`);
//! - plain text of the screen or of the last N lines, for agents
//!   ("read terminal") and for setup-failure messages;
//! - the window title set with OSC 0/2.

use std::num::NonZeroU16;

/// Upper bound on terminal width accepted anywhere in this crate.
pub const MAX_COLS: u16 = 1000;
/// Upper bound on terminal height accepted anywhere in this crate.
pub const MAX_ROWS: u16 = 500;
/// Titles longer than this many characters are truncated.
const MAX_TITLE_CHARS: usize = 256;

/// Tracks the callbacks we care about (window title, bell).
#[derive(Debug, Default)]
struct Hooks {
    title: Option<String>,
    title_changed: bool,
}

impl Hooks {
    fn set_title(&mut self, raw: &[u8]) {
        let title = sanitize_title(&String::from_utf8_lossy(raw));
        let title = if title.is_empty() { None } else { Some(title) };
        if title != self.title {
            self.title = title;
            self.title_changed = true;
        }
    }
}

impl vt100::Callbacks for Hooks {
    fn set_window_title(&mut self, _: &mut vt100::Screen, title: &[u8]) {
        self.set_title(title);
    }

    // vt100 only recognizes `OSC 0;title` / `OSC 2;title` when the title has
    // no ';' in it. Titles containing ';' arrive here, split on ';'.
    fn unhandled_osc(&mut self, _: &mut vt100::Screen, params: &[&[u8]]) {
        if let [kind, rest @ ..] = params
            && (*kind == b"0" || *kind == b"2")
            && !rest.is_empty()
        {
            self.set_title(&rest.join(&b';'));
        }
    }
}

/// Removes control characters and surrounding whitespace, caps the length.
pub(crate) fn sanitize_title(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_TITLE_CHARS)
        .collect();
    cleaned.trim().to_string()
}

fn nz(v: u16) -> NonZeroU16 {
    NonZeroU16::new(v.max(1)).expect("max(1) is non-zero")
}

/// A row of terminal text and whether it soft-wraps into the next row.
struct RowText {
    text: String,
    wrapped: bool,
}

/// The headless terminal mirror of one PTY.
pub struct Mirror {
    parser: vt100::Parser<Hooks>,
    /// History lines kept.
    scrollback: usize,
}

impl std::fmt::Debug for Mirror {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (rows, cols) = self.parser.screen().size();
        f.debug_struct("Mirror")
            .field("cols", &cols)
            .field("rows", &rows)
            .field("title", &self.parser.callbacks().title)
            .finish()
    }
}

impl Mirror {
    /// A blank mirror of `cols`×`rows` keeping up to `scrollback` lines of
    /// history.
    pub fn new(cols: u16, rows: u16, scrollback: usize) -> Self {
        Mirror {
            parser: vt100::Parser::new_with_callbacks(
                nz(rows),
                nz(cols),
                scrollback,
                Hooks::default(),
            ),
            scrollback,
        }
    }

    /// Drops the history; the screen, cursor, modes and title stay.
    pub fn clear_scrollback(&mut self) {
        let (cols, rows) = self.size();
        let screen = self.snapshot(0);
        let mut fresh = Mirror::new(cols, rows, self.scrollback);
        fresh.process(&screen);
        // The redraw itself is not a title change.
        fresh.take_title_change();
        *self = fresh;
    }

    /// Logical lines held: scrollback rows plus the screen's rows up to the
    /// last non-blank one.
    pub fn line_count(&mut self) -> usize {
        self.tail_text(usize::MAX).lines().count()
    }

    /// Feeds terminal output into the mirror.
    pub fn process(&mut self, bytes: &[u8]) {
        self.parser.process(bytes);
    }

    /// Resizes the mirror.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.parser.set_size(nz(rows), nz(cols));
    }

    /// `(cols, rows)`.
    pub fn size(&self) -> (u16, u16) {
        let (rows, cols) = self.parser.screen().size();
        (cols.get(), rows.get())
    }

    /// The last title set with OSC 0/2, if any.
    pub fn title(&self) -> Option<&str> {
        self.parser.callbacks().title.as_deref()
    }

    /// Returns `Some(new_title)` once after each title change.
    pub fn take_title_change(&mut self) -> Option<Option<String>> {
        let hooks = self.parser.callbacks_mut();
        if std::mem::take(&mut hooks.title_changed) {
            Some(hooks.title.clone())
        } else {
            None
        }
    }

    /// Whether the program switched to the alternate screen (vim, less...).
    pub fn alternate_screen(&self) -> bool {
        self.parser.screen().alternate_screen()
    }

    /// Number of history lines currently held.
    pub fn scrollback_len(&self) -> usize {
        self.parser.screen().scrollback_len()
    }

    /// Cursor position `(row, col)`, zero-based.
    pub fn cursor_position(&self) -> (u16, u16) {
        self.parser.screen().cursor_position()
    }

    /// Collects up to `max_history` rows of scrollback (oldest first), each
    /// rendered by `render`. Leaves the screen scrolled back to the live view.
    fn history_rows<F>(&mut self, max_history: usize, mut render: F) -> Vec<RowText>
    where
        F: FnMut(&vt100::Screen, u16) -> Vec<String>,
    {
        let screen = self.parser.screen_mut();
        let total = screen.scrollback_len().min(max_history);
        let (rows, _) = screen.size();
        let page = usize::from(rows.get());
        let mut out = Vec::with_capacity(total);
        let mut offset = total;
        while offset > 0 {
            screen.set_scrollback(offset);
            let take = offset.min(page);
            let texts = render(screen, rows.get());
            for (i, text) in texts.into_iter().take(take).enumerate() {
                // `i < take <= rows`, so it fits in a u16.
                let wrapped = screen.row_wrapped(i as u16);
                out.push(RowText { text, wrapped });
            }
            offset -= take;
        }
        screen.set_scrollback(0);
        out
    }

    fn screen_rows_plain(&self) -> Vec<RowText> {
        let screen = self.parser.screen();
        let (_, cols) = screen.size();
        screen
            .rows(0, cols.get())
            .enumerate()
            .map(|(i, text)| RowText {
                text,
                wrapped: screen.row_wrapped(i as u16),
            })
            .collect()
    }

    /// Bytes that redraw this terminal: up to `max_history` lines of
    /// scrollback (pushed into the receiving terminal's own scrollback), then
    /// the visible screen with colors, cursor position, input modes and the
    /// title.
    ///
    /// Feed it into a freshly reset terminal of the same size. When the
    /// program is on the alternate screen, the snapshot switches to it and
    /// carries no history.
    pub fn snapshot(&mut self, max_history: usize) -> Vec<u8> {
        let mut out = String::new();
        out.push_str("\x1b[m");
        if self.alternate_screen() {
            out.push_str("\x1b[?1049h");
        } else {
            let history = self.history_rows(max_history, |screen, _| {
                let (_, cols) = screen.size();
                screen.rows_formatted(0, cols.get()).collect()
            });
            if !history.is_empty() {
                for row in &history {
                    out.push_str(&row.text);
                    // Reset attributes so colors never bleed across rows, and
                    // end every row with a hard newline (reflow is lost, the
                    // picture is not).
                    out.push_str("\x1b[m\r\n");
                }
                // Scroll the history lines still on screen into the
                // receiving terminal's scrollback; the screen redraw below
                // starts with a clear that would otherwise erase them.
                let (_, rows) = self.size();
                for _ in 1..rows {
                    out.push('\n');
                }
            }
        }
        out.push_str(&self.parser.screen().state_formatted());
        if let Some(title) = self.title() {
            out.push_str("\x1b]2;");
            out.push_str(title);
            out.push('\x07');
        }
        out.into_bytes()
    }

    /// Plain text of the visible screen. Soft-wrapped rows are joined,
    /// trailing spaces and trailing blank lines are removed.
    pub fn screen_text(&self) -> String {
        join_lines(self.screen_rows_plain(), usize::MAX)
    }

    /// Plain text of the last `lines` logical lines (scrollback + screen),
    /// joined with '\n'. Trailing blank lines are not counted.
    pub fn tail_text(&mut self, lines: usize) -> String {
        if lines == 0 {
            return String::new();
        }
        let mut rows = self.history_rows(usize::MAX, |screen, _| {
            let (_, cols) = screen.size();
            screen.rows(0, cols.get()).collect()
        });
        rows.extend(self.screen_rows_plain());
        join_lines(rows, lines)
    }
}

/// Joins soft-wrapped rows into logical lines, trims each line's trailing
/// whitespace, drops trailing blank lines and keeps the last `max` lines.
fn join_lines(rows: Vec<RowText>, max: usize) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    for row in rows {
        current.push_str(&row.text);
        if !row.wrapped {
            lines.push(std::mem::take(&mut current).trim_end().to_string());
        }
    }
    if !current.is_empty() {
        lines.push(current.trim_end().to_string());
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    let start = lines.len().saturating_sub(max);
    lines[start..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn replay(snapshot: &[u8], cols: u16, rows: u16) -> Mirror {
        let mut m = Mirror::new(cols, rows, 5000);
        m.process(snapshot);
        m
    }

    #[test]
    fn screen_text_trims() {
        let mut m = Mirror::new(20, 5, 100);
        m.process(b"hello   \r\nworld\r\n\r\n");
        assert_eq!(m.screen_text(), "hello\nworld");
    }

    #[test]
    fn wrapped_rows_join() {
        let mut m = Mirror::new(10, 5, 100);
        m.process(b"abcdefghijKLMNO\r\nnext");
        assert_eq!(m.screen_text(), "abcdefghijKLMNO\nnext");
        assert_eq!(m.tail_text(1), "next");
    }

    #[test]
    fn tail_text_spans_scrollback() {
        let mut m = Mirror::new(20, 4, 100);
        for i in 1..=30 {
            m.process(format!("line {i}\r\n").as_bytes());
        }
        assert!(m.scrollback_len() > 0);
        assert_eq!(m.tail_text(3), "line 28\nline 29\nline 30");
        let all = m.tail_text(1000);
        assert!(all.starts_with("line 1\nline 2\n"), "{all}");
        assert!(all.ends_with("line 30"));
        assert_eq!(all.lines().count(), 30);
        assert_eq!(m.tail_text(0), "");
    }

    #[test]
    fn snapshot_round_trips_screen_and_history() {
        let mut m = Mirror::new(30, 6, 1000);
        for i in 1..=50 {
            m.process(format!("\x1b[3{}mrow {i}\x1b[0m\r\n", i % 8).as_bytes());
        }
        m.process(b"prompt> \x1b[1mbold");
        let snap = m.snapshot(1000);
        let r = replay(&snap, 30, 6);
        assert_eq!(r.screen_text(), m.screen_text());
        assert_eq!(r.cursor_position(), m.cursor_position());
        let mut r = r;
        assert_eq!(r.tail_text(1000), m.tail_text(1000));
        // Colors survive.
        let text = String::from_utf8_lossy(&snap);
        assert!(text.contains("\x1b[31m"), "{text:?}");
    }

    #[test]
    fn snapshot_limits_history() {
        let mut m = Mirror::new(20, 4, 1000);
        for i in 1..=100 {
            m.process(format!("l{i}\r\n").as_bytes());
        }
        let snap = m.snapshot(10);
        let mut r = replay(&snap, 20, 4);
        let all = r.tail_text(1000);
        assert!(!all.contains("l80\n"), "{all}");
        assert!(all.contains("l90"), "{all}");
        assert_eq!(r.screen_text(), m.screen_text());
    }

    #[test]
    fn snapshot_of_short_history() {
        let mut m = Mirror::new(20, 10, 1000);
        m.process(b"one\r\ntwo\r\nthree");
        assert_eq!(m.scrollback_len(), 0);
        let snap = m.snapshot(1000);
        let mut r = replay(&snap, 20, 10);
        assert_eq!(r.screen_text(), "one\ntwo\nthree");
        assert_eq!(r.scrollback_len(), 0);
        assert_eq!(r.tail_text(10), "one\ntwo\nthree");
    }

    #[test]
    fn snapshot_alternate_screen() {
        let mut m = Mirror::new(20, 5, 1000);
        m.process(b"shell line\r\n\x1b[?1049h\x1b[Hfull screen app");
        assert!(m.alternate_screen());
        let snap = m.snapshot(1000);
        let r = replay(&snap, 20, 5);
        assert!(r.alternate_screen());
        assert_eq!(r.screen_text(), "full screen app");
    }

    #[test]
    fn snapshot_keeps_input_modes() {
        let mut m = Mirror::new(20, 5, 100);
        m.process(b"\x1b[?2004h\x1b[?1hx");
        let snap = String::from_utf8(m.snapshot(100)).unwrap();
        assert!(snap.contains("\x1b[?2004h"), "{snap:?}");
        assert!(snap.contains("\x1b[?1h"), "{snap:?}");
    }

    #[test]
    fn titles() {
        let mut m = Mirror::new(20, 5, 100);
        assert_eq!(m.title(), None);
        assert_eq!(m.take_title_change(), None);
        m.process(b"\x1b]2;hello world\x07");
        assert_eq!(m.title(), Some("hello world"));
        assert_eq!(m.take_title_change(), Some(Some("hello world".into())));
        assert_eq!(m.take_title_change(), None);
        // Same title again: no change reported.
        m.process(b"\x1b]0;hello world\x1b\\");
        assert_eq!(m.take_title_change(), None);
        // Titles with ';' and control characters.
        m.process(b"\x1b]0;a;b\tc\x07");
        assert_eq!(m.title(), Some("a;bc"));
        let snap = String::from_utf8(m.snapshot(10)).unwrap();
        assert!(snap.ends_with("\x1b]2;a;bc\x07"));
        m.process(b"\x1b]2;\x07");
        assert_eq!(m.title(), None);
    }

    #[test]
    fn clear_scrollback_keeps_screen() {
        let mut m = Mirror::new(20, 4, 100);
        for i in 1..=30 {
            m.process(format!("line {i}\r\n").as_bytes());
        }
        m.process(b"\x1b]2;t\x07$ ");
        m.take_title_change();
        let screen = m.screen_text();
        assert!(m.scrollback_len() > 0);
        assert_eq!(m.line_count(), 31);
        m.clear_scrollback();
        assert_eq!(m.scrollback_len(), 0);
        assert_eq!(m.screen_text(), screen);
        assert_eq!(m.title(), Some("t"));
        assert_eq!(m.take_title_change(), None);
        assert_eq!(m.line_count(), 4);
    }

    #[test]
    fn resize_changes_size() {
        let mut m = Mirror::new(80, 24, 100);
        m.resize(100, 30);
        assert_eq!(m.size(), (100, 30));
        m.resize(0, 0);
        assert_eq!(m.size(), (1, 1));
    }
}
