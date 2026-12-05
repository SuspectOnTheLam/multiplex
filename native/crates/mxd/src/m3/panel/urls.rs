//! Localhost URLs in terminal output (protocols §5.4.2 "URL detection"):
//! `https?://(localhost|127.0.0.1|0.0.0.0|[::1]):<2–5 digits>(/<non-space>*)?`,
//! with ANSI sequences stripped and `0.0.0.0` shown as `localhost`.

/// The most URLs kept per PTY (newest first).
pub const MAX_URLS: usize = 10;
/// The most bytes of an unfinished line carried to the next chunk.
const MAX_CARRY: usize = 4096;

/// Removes ANSI escape sequences (CSI, OSC, two-byte escapes) and other
/// control characters except newlines and tabs.
pub fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                Some('[') => {
                    // CSI: parameters and intermediates, then a final byte.
                    for c in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']') | Some('P') | Some('_') | Some('^') => {
                    // OSC / DCS / APC / PM: up to BEL or ST (ESC \).
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' {
                            break;
                        }
                        if c == '\u{1b}' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\n' | '\t' => out.push(c),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Every localhost URL in plain text, in order of appearance.
pub fn find_urls(text: &str) -> Vec<String> {
    const HOSTS: [(&str, &str); 4] = [
        ("localhost", "localhost"),
        ("127.0.0.1", "127.0.0.1"),
        ("0.0.0.0", "localhost"),
        ("[::1]", "[::1]"),
    ];
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while let Some(off) = text[i..].find("http") {
        let start = i + off;
        i = start + 4;
        let rest = &text[start..];
        let after_scheme = if let Some(r) = rest.strip_prefix("https://") {
            ("https", r)
        } else if let Some(r) = rest.strip_prefix("http://") {
            ("http", r)
        } else {
            continue;
        };
        let (scheme, r) = after_scheme;
        // Not part of a longer word ("xhttp://…").
        if start > 0 && (bytes[start - 1].is_ascii_alphanumeric()) {
            continue;
        }
        let Some((shown, r)) = HOSTS
            .iter()
            .find_map(|(h, shown)| r.strip_prefix(h).map(|r| (*shown, r)))
        else {
            continue;
        };
        let Some(r) = r.strip_prefix(':') else {
            continue;
        };
        let digits: String = r.chars().take_while(char::is_ascii_digit).collect();
        if !(2..=5).contains(&digits.len()) {
            continue;
        }
        let Ok(port) = digits.parse::<u32>() else {
            continue;
        };
        if port == 0 || port > 65535 {
            continue;
        }
        let r = &r[digits.len()..];
        let mut path = String::new();
        if r.starts_with('/') {
            path = r.chars().take_while(|c| !c.is_whitespace()).collect();
            // Punctuation that ends a sentence or wraps the URL.
            while path.len() > 1
                && path.ends_with(['.', ',', ';', ':', ')', ']', '}', '"', '\'', '>', '`'])
            {
                path.pop();
            }
        } else if r.starts_with(|c: char| c.is_ascii_alphanumeric()) {
            // ":30001x" is not a port.
            continue;
        }
        out.push(format!("{scheme}://{shown}:{port}{path}"));
    }
    out
}

/// Adds `found` (in order of appearance) to `urls` (newest first, unique,
/// at most [`MAX_URLS`]). Returns whether anything changed.
pub fn merge_newest(urls: &mut Vec<String>, found: &[String]) -> bool {
    let before = urls.clone();
    for u in found {
        urls.retain(|x| x != u);
        urls.insert(0, u.clone());
    }
    urls.truncate(MAX_URLS);
    *urls != before
}

/// Scans a PTY's output stream chunk by chunk: complete lines are scanned
/// at once, an unfinished line waits for the rest (up to 4 KiB).
#[derive(Debug, Default)]
pub struct LineScanner {
    carry: Vec<u8>,
}

impl LineScanner {
    /// The URLs completed by `chunk`.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        self.carry.extend_from_slice(chunk);
        let cut = match self.carry.iter().rposition(|b| *b == b'\n') {
            Some(i) => i + 1,
            None if self.carry.len() > MAX_CARRY => self.carry.len(),
            None => return Vec::new(),
        };
        let done: Vec<u8> = self.carry.drain(..cut).collect();
        find_urls(&strip_ansi(&String::from_utf8_lossy(&done)))
    }

    /// The URLs in what is left (the process ended).
    pub fn finish(&mut self) -> Vec<String> {
        let rest = std::mem::take(&mut self.carry);
        find_urls(&strip_ansi(&String::from_utf8_lossy(&rest)))
    }
}

/// Expands a preview URL template: `$MULTIPLEX_PORT+N`, `$MULTIPLEX_PORT`
/// (also `${MULTIPLEX_PORT}`) and `$MULTIPLEX_WORKSPACE_NAME`.
pub fn expand_preview(template: &str, port_base: u16, workspace_name: &str) -> String {
    let t = template
        .replace("${MULTIPLEX_PORT}", "$MULTIPLEX_PORT")
        .replace("${MULTIPLEX_WORKSPACE_NAME}", "$MULTIPLEX_WORKSPACE_NAME")
        .replace("$MULTIPLEX_WORKSPACE_NAME", workspace_name);
    let mut out = String::with_capacity(t.len());
    let mut rest = t.as_str();
    while let Some(i) = rest.find("$MULTIPLEX_PORT") {
        out.push_str(&rest[..i]);
        rest = &rest[i + "$MULTIPLEX_PORT".len()..];
        let mut port = u32::from(port_base);
        if let Some(r) = rest.strip_prefix('+') {
            let digits: String = r.chars().take_while(char::is_ascii_digit).collect();
            if let Ok(n) = digits.parse::<u32>() {
                port += n;
                rest = &r[digits.len()..];
            }
        }
        out.push_str(&port.to_string());
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_dev_server_urls() {
        let text = "  ➜  Local:   http://localhost:5173/\n  ➜  Network: use --host to expose\n";
        assert_eq!(find_urls(text), vec!["http://localhost:5173/"]);
        assert_eq!(
            find_urls("Listening on http://0.0.0.0:3000"),
            vec!["http://localhost:3000"]
        );
        assert_eq!(
            find_urls("at https://127.0.0.1:8443/app?x=1."),
            vec!["https://127.0.0.1:8443/app?x=1"]
        );
        assert_eq!(
            find_urls("(see http://[::1]:8080/docs)"),
            vec!["http://[::1]:8080/docs"]
        );
        assert_eq!(
            find_urls("a http://localhost:80 b http://localhost:9000/x"),
            vec!["http://localhost:80", "http://localhost:9000/x"]
        );
    }

    #[test]
    fn ignores_non_matches() {
        assert!(find_urls("http://example.com:3000/").is_empty());
        assert!(find_urls("http://localhost/").is_empty());
        assert!(find_urls("http://localhost:1/").is_empty());
        assert!(find_urls("http://localhost:123456/").is_empty());
        assert!(find_urls("http://localhost:99999").is_empty());
        assert!(find_urls("http://localhost:3000abc").is_empty());
        assert!(find_urls("xhttp://localhost:3000").is_empty());
        assert!(find_urls("ftp://localhost:3000").is_empty());
    }

    #[test]
    fn strips_ansi() {
        let colored = "\u{1b}[32m➜\u{1b}[39m  Local: \u{1b}[36mhttp://localhost:\u{1b}[1m5173\u{1b}[22m/\u{1b}[39m\r\n";
        let plain = strip_ansi(colored);
        assert_eq!(plain, "➜  Local: http://localhost:5173/\n");
        assert_eq!(find_urls(&plain), vec!["http://localhost:5173/"]);
        assert_eq!(strip_ansi("\u{1b}]0;title\u{7}ok"), "ok");
        assert_eq!(strip_ansi("\u{1b}]8;;http://x\u{1b}\\link"), "link");
    }

    #[test]
    fn scanner_joins_chunks() {
        let mut s = LineScanner::default();
        assert!(s.push(b"Server at http://local").is_empty());
        assert_eq!(
            s.push(b"host:4000/ ready\nmore"),
            vec!["http://localhost:4000/"]
        );
        assert!(s.push(b" text").is_empty());
        assert!(s.finish().is_empty());
        assert!(s.push(b"http://localhost:5000").is_empty());
        assert_eq!(s.finish(), vec!["http://localhost:5000"]);
    }

    #[test]
    fn merges_newest_first() {
        let mut urls = vec!["http://localhost:1000".to_owned()];
        assert!(merge_newest(
            &mut urls,
            &[
                "http://localhost:2000".into(),
                "http://localhost:1000".into()
            ]
        ));
        assert_eq!(urls, vec!["http://localhost:1000", "http://localhost:2000"]);
        assert!(!merge_newest(&mut urls, &["http://localhost:1000".into()]));
        let many: Vec<String> = (0..20)
            .map(|i| format!("http://localhost:{}", 3000 + i))
            .collect();
        merge_newest(&mut urls, &many);
        assert_eq!(urls.len(), MAX_URLS);
        assert_eq!(urls[0], "http://localhost:3019");
    }

    #[test]
    fn expands_preview_templates() {
        assert_eq!(
            expand_preview("http://localhost:$MULTIPLEX_PORT", 55020, "tacoma"),
            "http://localhost:55020"
        );
        assert_eq!(
            expand_preview("http://localhost:$MULTIPLEX_PORT+2/admin", 55020, "x"),
            "http://localhost:55022/admin"
        );
        assert_eq!(
            expand_preview(
                "http://${MULTIPLEX_WORKSPACE_NAME}.localhost:${MULTIPLEX_PORT}",
                100,
                "lima"
            ),
            "http://lima.localhost:100"
        );
    }
}
