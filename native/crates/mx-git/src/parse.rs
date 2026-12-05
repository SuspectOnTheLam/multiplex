//! Parsing `git diff` output.
//!
//! Hardened port of the prototype's parser:
//! - hunks are read by their line counts, so content lines that look like
//!   headers (`--- x`, `diff --git`) are never misread;
//! - paths come from `rename to/from`, then `---`/`+++`, then the
//!   `diff --git` header, and handle C-quoting (`"a/tab\"q.txt"`, octal
//!   escapes for non-ASCII when `core.quotePath` is on), unquoted UTF-8, the
//!   trailing tab git adds to names containing spaces, and spaces in names
//!   in the header line (the prototype's bug);
//! - binary files, mode-only changes, `\ No newline at end of file`, and
//!   empty context lines (`diff.suppressBlankEmpty`) are handled.
//!
//! The diff must be produced with `--src-prefix=a/ --dst-prefix=b/`.

use mx_proto::{DiffFile, DiffFileStatus, DiffHunk, DiffLine, DiffLineKind, DiffStats};

/// Decode a C-style quoted string as git writes it (`"..."` with `\t`, `\n`,
/// `\"`, `\\`, `\ooo` octal bytes). `None` if `s` is not a complete quoted
/// string. Invalid UTF-8 is replaced.
pub fn c_unquote(s: &str) -> Option<String> {
    let (value, rest) = c_unquote_prefix(s)?;
    rest.is_empty().then_some(value)
}

/// Decode a quoted string at the start of `s`; returns it and what follows.
fn c_unquote_prefix(s: &str) -> Option<(String, &str)> {
    let bytes = s.as_bytes();
    if bytes.first() != Some(&b'"') {
        return None;
    }
    let mut out = Vec::new();
    let mut i = 1;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => return Some((String::from_utf8_lossy(&out).into_owned(), &s[i + 1..])),
            b'\\' => {
                let c = *bytes.get(i + 1)?;
                i += 2;
                match c {
                    b'a' => out.push(0x07),
                    b'b' => out.push(0x08),
                    b't' => out.push(b'\t'),
                    b'n' => out.push(b'\n'),
                    b'v' => out.push(0x0b),
                    b'f' => out.push(0x0c),
                    b'r' => out.push(b'\r'),
                    b'0'..=b'7' => {
                        let mut v = u32::from(c - b'0');
                        for _ in 0..2 {
                            match bytes.get(i) {
                                Some(d @ b'0'..=b'7') => {
                                    v = v * 8 + u32::from(d - b'0');
                                    i += 1;
                                }
                                _ => break,
                            }
                        }
                        out.push((v & 0xff) as u8);
                    }
                    other => out.push(other),
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    None
}

/// A path as written after `rename from`, `---` and so on: quoted, or raw
/// (with the tab git appends to names containing spaces removed).
fn unquote_path(raw: &str) -> String {
    if raw.starts_with('"')
        && let Some(p) = c_unquote(raw.trim_end_matches('\t'))
    {
        return p;
    }
    raw.strip_suffix('\t').unwrap_or(raw).to_string()
}

fn strip_side(path: String, prefix: &str) -> String {
    match path.strip_prefix(prefix) {
        Some(p) => p.to_string(),
        None => path,
    }
}

/// The two paths of a `diff --git a/x b/y` header (prefixes removed).
fn header_paths(rest: &str) -> Option<(String, String)> {
    if rest.starts_with('"') {
        let (a, tail) = c_unquote_prefix(rest)?;
        let tail = tail.strip_prefix(' ')?;
        let b = if tail.starts_with('"') {
            c_unquote(tail)?
        } else {
            tail.to_string()
        };
        return Some((strip_side(a, "a/"), strip_side(b, "b/")));
    }
    if let Some(idx) = rest.find(" \"b/") {
        let b = c_unquote(&rest[idx + 1..])?;
        return Some((
            strip_side(rest[..idx].to_string(), "a/"),
            strip_side(b, "b/"),
        ));
    }
    // Unquoted: "a/P b/P" has length 2|P| + 5, so try the symmetric split first.
    let n = rest.len();
    if n >= 5 && (n - 1).is_multiple_of(2) {
        let half = (n - 1) / 2;
        if rest.is_char_boundary(half) && rest.as_bytes()[half] == b' ' {
            let (a, b) = (&rest[..half], &rest[half + 1..]);
            if let (Some(pa), Some(pb)) = (a.strip_prefix("a/"), b.strip_prefix("b/"))
                && pa == pb
            {
                return Some((pa.to_string(), pb.to_string()));
            }
        }
    }
    let idx = rest.find(" b/")?;
    Some((
        strip_side(rest[..idx].to_string(), "a/"),
        rest[idx + 3..].to_string(),
    ))
}

/// Parse `@@ -a[,b] +c[,d] @@`: (old start, old count, new start, new count).
fn hunk_range(line: &str) -> Option<(u32, u32, u32, u32)> {
    let body = line.strip_prefix("@@ -")?;
    let end = body.find(" @@")?;
    let (old, new) = body[..end].split_once(" +")?;
    let range = |r: &str| -> Option<(u32, u32)> {
        match r.split_once(',') {
            Some((s, c)) => Some((s.parse().ok()?, c.parse().ok()?)),
            None => Some((r.parse().ok()?, 1)),
        }
    };
    let (os, oc) = range(old)?;
    let (ns, nc) = range(new)?;
    Some((os, oc, ns, nc))
}

#[derive(Default)]
struct Pending {
    header: Option<(String, String)>,
    minus: Option<Option<String>>,
    plus: Option<Option<String>>,
    rename_from: Option<String>,
    rename_to: Option<String>,
    copy: bool,
    added: bool,
    deleted: bool,
    binary: bool,
    additions: u32,
    deletions: u32,
    hunks: Vec<DiffHunk>,
}

impl Pending {
    fn finish(self) -> DiffFile {
        let header_old = self.header.as_ref().map(|h| h.0.clone());
        let header_new = self.header.as_ref().map(|h| h.1.clone());
        let minus = self.minus.flatten();
        let plus = self.plus.flatten();
        let status = if self.deleted {
            DiffFileStatus::Deleted
        } else if self.added || self.copy {
            DiffFileStatus::Added
        } else if self.rename_from.is_some() || self.rename_to.is_some() {
            DiffFileStatus::Renamed
        } else {
            DiffFileStatus::Modified
        };
        let path = if status == DiffFileStatus::Deleted {
            minus.clone().or(header_old.clone()).or(header_new.clone())
        } else {
            self.rename_to
                .clone()
                .or(plus.clone())
                .or(header_new.clone())
                .or(minus.clone())
        }
        .unwrap_or_default();
        let old_path = if self.rename_from.is_some() || self.rename_to.is_some() || self.copy {
            self.rename_from
                .or(minus)
                .or(header_old)
                .filter(|o| *o != path)
        } else {
            None
        };
        DiffFile {
            path,
            old_path,
            status,
            binary: self.binary,
            additions: self.additions,
            deletions: self.deletions,
            hunks: self.hunks,
        }
    }
}

/// Parse `git diff --src-prefix=a/ --dst-prefix=b/` output into files and hunks.
pub fn parse_unified_diff(text: &str) -> Vec<DiffFile> {
    let mut files = Vec::new();
    let mut cur: Option<Pending> = None;
    // Lines still expected in the current hunk (old side, new side).
    let mut remaining = (0u32, 0u32);
    let mut numbers = (0u32, 0u32);
    let mut lines = text.split('\n').peekable();
    while let Some(line) = lines.next() {
        if remaining.0 > 0 || remaining.1 > 0 {
            if let Some(file) = cur.as_mut()
                && let Some(hunk) = file.hunks.last_mut()
            {
                let (kind, text) = match line.as_bytes().first() {
                    Some(b' ') => (Some(DiffLineKind::Context), &line[1..]),
                    // diff.suppressBlankEmpty writes an empty context line as "".
                    None if lines.peek().is_some() => (Some(DiffLineKind::Context), ""),
                    Some(b'-') => (Some(DiffLineKind::Del), &line[1..]),
                    Some(b'+') => (Some(DiffLineKind::Add), &line[1..]),
                    Some(b'\\') => (None, ""),
                    _ => {
                        // Malformed: abandon the hunk and read this line as a header.
                        remaining = (0, 0);
                        (None, "")
                    }
                };
                match kind {
                    Some(DiffLineKind::Context) => {
                        hunk.lines.push(DiffLine {
                            kind: DiffLineKind::Context,
                            text: text.to_string(),
                            old_no: Some(numbers.0),
                            new_no: Some(numbers.1),
                        });
                        numbers = (numbers.0 + 1, numbers.1 + 1);
                        remaining = (remaining.0.saturating_sub(1), remaining.1.saturating_sub(1));
                        continue;
                    }
                    Some(DiffLineKind::Del) => {
                        hunk.lines.push(DiffLine {
                            kind: DiffLineKind::Del,
                            text: text.to_string(),
                            old_no: Some(numbers.0),
                            new_no: None,
                        });
                        numbers.0 += 1;
                        remaining.0 = remaining.0.saturating_sub(1);
                        file.deletions += 1;
                        continue;
                    }
                    Some(DiffLineKind::Add) => {
                        hunk.lines.push(DiffLine {
                            kind: DiffLineKind::Add,
                            text: text.to_string(),
                            old_no: None,
                            new_no: Some(numbers.1),
                        });
                        numbers.1 += 1;
                        remaining.1 = remaining.1.saturating_sub(1);
                        file.additions += 1;
                        continue;
                    }
                    None if remaining != (0, 0) => continue,
                    None => {}
                }
            } else {
                remaining = (0, 0);
            }
        }
        if line.starts_with('\\') {
            // "\ No newline at end of file" after a hunk's last line.
            continue;
        }
        if let Some(rest) = line.strip_prefix("diff --git ") {
            if let Some(done) = cur.take() {
                files.push(done.finish());
            }
            cur = Some(Pending {
                header: header_paths(rest),
                ..Default::default()
            });
            continue;
        }
        let Some(file) = cur.as_mut() else { continue };
        if line.starts_with("@@ ") {
            if let Some((os, oc, ns, nc)) = hunk_range(line) {
                remaining = (oc, nc);
                numbers = (os, ns);
                file.hunks.push(DiffHunk {
                    header: line.to_string(),
                    lines: Vec::new(),
                });
            }
            continue;
        }
        if !file.hunks.is_empty() {
            continue;
        }
        if line.starts_with("new file mode ") {
            file.added = true;
        } else if line.starts_with("deleted file mode ") {
            file.deleted = true;
        } else if let Some(p) = line.strip_prefix("rename from ") {
            file.rename_from = Some(unquote_path(p));
        } else if let Some(p) = line.strip_prefix("rename to ") {
            file.rename_to = Some(unquote_path(p));
        } else if let Some(p) = line.strip_prefix("copy from ") {
            file.copy = true;
            file.rename_from = Some(unquote_path(p));
        } else if let Some(p) = line.strip_prefix("copy to ") {
            file.copy = true;
            file.rename_to = Some(unquote_path(p));
        } else if let Some(p) = line.strip_prefix("--- ") {
            file.minus = Some(side_path(p, "a/"));
        } else if let Some(p) = line.strip_prefix("+++ ") {
            file.plus = Some(side_path(p, "b/"));
        } else if line.starts_with("Binary files ") || line == "GIT binary patch" {
            file.binary = true;
        }
    }
    if let Some(done) = cur.take() {
        files.push(done.finish());
    }
    files
}

fn side_path(raw: &str, prefix: &str) -> Option<String> {
    let raw = raw.strip_suffix('\t').unwrap_or(raw);
    if raw == "/dev/null" {
        return None;
    }
    Some(strip_side(unquote_path(raw), prefix))
}

/// Parse `git diff --numstat -z` output into totals. Binary files count as
/// a changed file with no lines.
pub fn parse_numstat_z(out: &[u8]) -> DiffStats {
    let mut stats = DiffStats::default();
    let mut tokens = out.split(|b| *b == 0);
    while let Some(tok) = tokens.next() {
        if tok.is_empty() {
            continue;
        }
        let tok = String::from_utf8_lossy(tok);
        let mut parts = tok.splitn(3, '\t');
        let (Some(add), Some(del), Some(path)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        if path.is_empty() {
            // A rename: the old and new paths follow as their own tokens.
            tokens.next();
            tokens.next();
        }
        stats.files += 1;
        stats.additions += add.parse::<u32>().unwrap_or(0);
        stats.deletions += del.parse::<u32>().unwrap_or(0);
    }
    stats
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unquote() {
        assert_eq!(
            c_unquote(r#""a/tab\"q.txt""#).as_deref(),
            Some("a/tab\"q.txt")
        );
        assert_eq!(c_unquote(r#""\303\251.txt""#).as_deref(), Some("é.txt"));
        assert_eq!(c_unquote(r#""a\tb\\c\n""#).as_deref(), Some("a\tb\\c\n"));
        assert_eq!(c_unquote(r#""unterminated"#), None);
        assert_eq!(c_unquote("plain"), None);
    }

    #[test]
    fn header_path_forms() {
        assert_eq!(header_paths("a/x b/x"), Some(("x".into(), "x".into())));
        assert_eq!(
            header_paths("a/my file.txt b/my file.txt"),
            Some(("my file.txt".into(), "my file.txt".into()))
        );
        // A name containing " b/" is still split correctly by symmetry.
        assert_eq!(
            header_paths("a/x b/y b/x b/y"),
            Some(("x b/y".into(), "x b/y".into()))
        );
        assert_eq!(
            header_paths("a/old b/new name"),
            Some(("old".into(), "new name".into()))
        );
        assert_eq!(
            header_paths(r#""a/tab\"q.txt" "b/tab\"q.txt""#),
            Some(("tab\"q.txt".into(), "tab\"q.txt".into()))
        );
        assert_eq!(
            header_paths(r#"a/plain "b/\303\251""#),
            Some(("plain".into(), "é".into()))
        );
    }

    #[test]
    fn hunk_ranges() {
        assert_eq!(hunk_range("@@ -1 +1,2 @@"), Some((1, 1, 1, 2)));
        assert_eq!(hunk_range("@@ -0,0 +1 @@"), Some((0, 0, 1, 1)));
        assert_eq!(
            hunk_range("@@ -10,7 +10,8 @@ fn main() {"),
            Some((10, 7, 10, 8))
        );
        assert_eq!(hunk_range("@@ bogus @@"), None);
    }

    const SAMPLE: &str = "diff --git a/bin.png b/bin.png
index f584f40..6bf43ff 100644
Binary files a/bin.png and b/bin.png differ
diff --git a/my file.txt b/my file.txt
index 7898192..0f7bc76 100644
--- a/my file.txt\t
+++ b/my file.txt\t
@@ -1 +1,2 @@
 a
+c
diff --git a/plain b/new name
similarity index 100%
rename from plain
rename to new name
diff --git \"a/tab\\\"q.txt\" \"b/tab\\\"q.txt\"
index 8ef7d92..f26b039 100644
--- \"a/tab\\\"q.txt\"
+++ \"b/tab\\\"q.txt\"
@@ -1 +1 @@
-x\ty
\\ No newline at end of file
+x\tyno newline
\\ No newline at end of file
diff --git \"a/\\303\\251.txt\" \"b/\\303\\251.txt\"
new file mode 100644
index 0000000..c600332
--- /dev/null
+++ \"b/\\303\\251.txt\"
@@ -0,0 +1 @@
+é
";

    #[test]
    fn parses_sample() {
        let files = parse_unified_diff(SAMPLE);
        let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(
            paths,
            ["bin.png", "my file.txt", "new name", "tab\"q.txt", "é.txt"]
        );

        assert!(files[0].binary);
        assert_eq!(files[0].status, DiffFileStatus::Modified);
        assert!(files[0].hunks.is_empty());

        assert_eq!(files[1].status, DiffFileStatus::Modified);
        assert_eq!((files[1].additions, files[1].deletions), (1, 0));
        let lines = &files[1].hunks[0].lines;
        assert_eq!(
            lines[0],
            DiffLine {
                kind: DiffLineKind::Context,
                text: "a".into(),
                old_no: Some(1),
                new_no: Some(1)
            }
        );
        assert_eq!(
            lines[1],
            DiffLine {
                kind: DiffLineKind::Add,
                text: "c".into(),
                old_no: None,
                new_no: Some(2)
            }
        );

        assert_eq!(files[2].status, DiffFileStatus::Renamed);
        assert_eq!(files[2].old_path.as_deref(), Some("plain"));

        assert_eq!((files[3].additions, files[3].deletions), (1, 1));
        assert_eq!(files[3].hunks[0].lines.len(), 2);
        assert_eq!(files[3].hunks[0].lines[1].text, "x\tyno newline");

        assert_eq!(files[4].status, DiffFileStatus::Added);
        assert_eq!(files[4].hunks[0].lines[0].new_no, Some(1));
    }

    #[test]
    fn content_that_looks_like_headers() {
        let diff = "diff --git a/notes.md b/notes.md
--- a/notes.md
+++ b/notes.md
@@ -1,3 +1,3 @@
--- a/fake
-diff --git a/x b/x
+++ b/fake
+@@ -1 +1 @@
 keep
";
        let files = parse_unified_diff(diff);
        assert_eq!(files.len(), 1);
        let f = &files[0];
        assert_eq!(f.path, "notes.md");
        assert_eq!((f.additions, f.deletions), (2, 2));
        let texts: Vec<&str> = f.hunks[0].lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "-- a/fake",
                "diff --git a/x b/x",
                "++ b/fake",
                "@@ -1 +1 @@",
                "keep"
            ]
        );
    }

    #[test]
    fn deleted_mode_only_and_blank_context() {
        let diff = "diff --git a/gone file.txt b/gone file.txt
deleted file mode 100644
index 1234567..0000000
--- a/gone file.txt\t
+++ /dev/null
@@ -1,2 +0,0 @@
-one
-two
diff --git a/run.sh b/run.sh
old mode 100644
new mode 100755
diff --git a/blank.txt b/blank.txt
--- a/blank.txt
+++ b/blank.txt
@@ -1,3 +1,3 @@
 a

-b
+c
diff --git a/gone.bin b/gone.bin
deleted file mode 100644
Binary files a/gone.bin and /dev/null differ
";
        let files = parse_unified_diff(diff);
        assert_eq!(files.len(), 4);
        assert_eq!(files[0].path, "gone file.txt");
        assert_eq!(files[0].status, DiffFileStatus::Deleted);
        assert_eq!(files[0].deletions, 2);
        assert_eq!(files[1].path, "run.sh");
        assert_eq!(files[1].status, DiffFileStatus::Modified);
        assert!(files[1].hunks.is_empty());
        let blank = &files[2].hunks[0].lines;
        assert_eq!(blank.len(), 4);
        assert_eq!(blank[1].text, "");
        assert_eq!(blank[1].kind, DiffLineKind::Context);
        assert_eq!(blank[3].new_no, Some(3));
        assert_eq!(files[3].path, "gone.bin");
        assert!(files[3].binary);
        assert_eq!(files[3].status, DiffFileStatus::Deleted);
    }

    #[test]
    fn rename_with_edits_and_quoted_rename_lines() {
        let diff = "diff --git a/old dir/a.txt b/new dir/a.txt
similarity index 80%
rename from old dir/a.txt
rename to new dir/a.txt
index 1..2 100644
--- a/old dir/a.txt\t
+++ b/new dir/a.txt\t
@@ -1 +1 @@
-x
+y
diff --git \"a/q\\\"1\" \"b/q\\\"2\"
similarity index 100%
rename from \"q\\\"1\"
rename to \"q\\\"2\"
";
        let files = parse_unified_diff(diff);
        assert_eq!(files[0].path, "new dir/a.txt");
        assert_eq!(files[0].old_path.as_deref(), Some("old dir/a.txt"));
        assert_eq!(files[0].status, DiffFileStatus::Renamed);
        assert_eq!(files[1].path, "q\"2");
        assert_eq!(files[1].old_path.as_deref(), Some("q\"1"));
    }

    #[test]
    fn numstat() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"1\t2\ta.txt\0-\t-\tbin.png\0");
        bytes.extend_from_slice(b"3\t0\t\0old name\0new name\0");
        let s = parse_numstat_z(&bytes);
        assert_eq!(
            s,
            DiffStats {
                files: 3,
                additions: 4,
                deletions: 2
            }
        );
        assert_eq!(parse_numstat_z(b""), DiffStats::default());
    }
}
