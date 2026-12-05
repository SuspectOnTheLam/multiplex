//! A small Markdown → HTML renderer for publishing `.md` artifacts
//! (`artifact.publish`). It covers what agents write in plans and notes:
//! ATX headings, paragraphs, fenced code, block quotes, bullet, numbered and
//! task lists, rules, pipe tables, and inline code, emphasis, strong, strike
//! and links. Every piece of text is HTML-escaped; links keep only
//! `http(s)`, `mailto` and `#` targets. The page is served under a strict
//! CSP, so this renderer only has to produce well-formed, inert markup.

/// Escapes text for HTML element content and attribute values.
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

fn safe_href(url: &str) -> Option<&str> {
    let u = url.trim();
    let lower = u.to_ascii_lowercase();
    (lower.starts_with("https://")
        || lower.starts_with("http://")
        || lower.starts_with("mailto:")
        || u.starts_with('#'))
    .then_some(u)
}

/// Inline markup of one line or paragraph (already split into blocks).
pub fn inline(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    let text = |a: usize, b: usize| -> String { chars[a..b].iter().collect() };
    let find = |from: usize, pat: &[char]| -> Option<usize> {
        (from..chars.len().saturating_sub(pat.len() - 1)).find(|&j| chars[j..].starts_with(pat))
    };
    while i < chars.len() {
        let c = chars[i];
        // Backslash escapes.
        if c == '\\' && i + 1 < chars.len() && chars[i + 1].is_ascii_punctuation() {
            out.push_str(&escape(&chars[i + 1].to_string()));
            i += 2;
            continue;
        }
        // Code spans.
        if c == '`'
            && let Some(end) = find(i + 1, &['`'])
        {
            out.push_str("<code>");
            out.push_str(&escape(&text(i + 1, end)));
            out.push_str("</code>");
            i = end + 1;
            continue;
        }
        // Links and images: [text](url), ![alt](url).
        let img = c == '!' && chars.get(i + 1) == Some(&'[');
        if c == '[' || img {
            let open = if img { i + 1 } else { i };
            if let Some(close) = find(open + 1, &[']'])
                && chars.get(close + 1) == Some(&'(')
                && let Some(paren) = find(close + 2, &[')'])
            {
                let label = text(open + 1, close);
                let url = text(close + 2, paren);
                if img {
                    // Remote images can't load under the artifact CSP; keep the alt text.
                    out.push_str(&format!("<span class=\"img\">{}</span>", escape(&label)));
                } else if let Some(href) = safe_href(&url) {
                    out.push_str(&format!(
                        "<a href=\"{}\" rel=\"noopener noreferrer\">{}</a>",
                        escape(href),
                        inline(&label)
                    ));
                } else {
                    out.push_str(&inline(&label));
                }
                i = paren + 1;
                continue;
            }
        }
        // Strong, emphasis, strike.
        let mut matched = false;
        for (pat, tag) in [
            (&['*', '*'][..], "strong"),
            (&['_', '_'][..], "strong"),
            (&['~', '~'][..], "del"),
            (&['*'][..], "em"),
            (&['_'][..], "em"),
        ] {
            if !chars[i..].starts_with(pat) {
                continue;
            }
            // Intra-word underscores (snake_case) stay literal.
            if pat[0] == '_' && i > 0 && chars[i - 1].is_alphanumeric() {
                break;
            }
            let start = i + pat.len();
            if start < chars.len()
                && !chars[start].is_whitespace()
                && let Some(end) = find(start, pat)
                && end > start
                && !chars[end - 1].is_whitespace()
            {
                out.push_str(&format!("<{tag}>{}</{tag}>", inline(&text(start, end))));
                i = end + pat.len();
                matched = true;
                break;
            }
        }
        if matched {
            continue;
        }
        out.push_str(&escape(&c.to_string()));
        i += 1;
    }
    out
}

fn heading(line: &str) -> Option<(usize, &str)> {
    let t = line.trim_start();
    let level = t.chars().take_while(|&c| c == '#').count();
    if (1..=6).contains(&level) {
        let rest = &t[level..];
        if rest.is_empty() || rest.starts_with(' ') {
            return Some((level, rest.trim().trim_end_matches('#').trim_end()));
        }
    }
    None
}

fn is_rule(line: &str) -> bool {
    let t: String = line.chars().filter(|c| !c.is_whitespace()).collect();
    t.len() >= 3
        && (t.chars().all(|c| c == '-')
            || t.chars().all(|c| c == '*')
            || t.chars().all(|c| c == '_'))
}

/// A list item: (ordered, content).
fn list_item(line: &str) -> Option<(bool, &str)> {
    let t = line.trim_start();
    for b in ["- ", "* ", "+ "] {
        if let Some(rest) = t.strip_prefix(b) {
            return Some((false, rest));
        }
    }
    let digits = t.chars().take_while(char::is_ascii_digit).count();
    if (1..=9).contains(&digits) {
        let rest = &t[digits..];
        if let Some(r) = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")) {
            return Some((true, r));
        }
    }
    None
}

fn table_cells(line: &str) -> Vec<String> {
    let t = line.trim().trim_start_matches('|').trim_end_matches('|');
    t.split('|').map(|c| c.trim().to_owned()).collect()
}

fn is_table_sep(line: &str) -> bool {
    let t = line.trim();
    t.contains('-') && t.contains('|') && t.chars().all(|c| matches!(c, '|' | '-' | ':' | ' '))
}

/// Renders Markdown to an HTML fragment.
pub fn to_html(md: &str) -> String {
    let lines: Vec<&str> = md.lines().collect();
    let mut out = String::new();
    let mut para: Vec<&str> = Vec::new();
    let flush = |para: &mut Vec<&str>, out: &mut String| {
        if !para.is_empty() {
            let joined = para.iter().map(|l| l.trim()).collect::<Vec<_>>().join("\n");
            out.push_str(&format!(
                "<p>{}</p>\n",
                inline(&joined).replace('\n', "<br>\n")
            ));
            para.clear();
        }
    };
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let t = line.trim_start();
        if t.is_empty() {
            flush(&mut para, &mut out);
            i += 1;
            continue;
        }
        // Fenced code.
        if t.starts_with("```") || t.starts_with("~~~") {
            flush(&mut para, &mut out);
            let fence = &t[..3];
            let lang = t[3..].trim();
            let mut code = Vec::new();
            i += 1;
            while i < lines.len() && !lines[i].trim_start().starts_with(fence) {
                code.push(lines[i]);
                i += 1;
            }
            i += 1;
            let class = if lang.is_empty() {
                String::new()
            } else {
                format!(
                    " class=\"language-{}\"",
                    escape(lang.split_whitespace().next().unwrap_or(""))
                )
            };
            out.push_str(&format!(
                "<pre><code{class}>{}</code></pre>\n",
                escape(&code.join("\n"))
            ));
            continue;
        }
        if let Some((level, text)) = heading(line) {
            flush(&mut para, &mut out);
            out.push_str(&format!("<h{level}>{}</h{level}>\n", inline(text)));
            i += 1;
            continue;
        }
        if is_rule(line) && para.is_empty() {
            out.push_str("<hr>\n");
            i += 1;
            continue;
        }
        if t.starts_with('>') {
            flush(&mut para, &mut out);
            let mut quote = Vec::new();
            while i < lines.len() && lines[i].trim_start().starts_with('>') {
                let l = lines[i].trim_start().trim_start_matches('>');
                quote.push(l.strip_prefix(' ').unwrap_or(l));
                i += 1;
            }
            out.push_str(&format!(
                "<blockquote>\n{}</blockquote>\n",
                to_html(&quote.join("\n"))
            ));
            continue;
        }
        if let Some((ordered, _)) = list_item(line) {
            flush(&mut para, &mut out);
            let tag = if ordered { "ol" } else { "ul" };
            out.push_str(&format!("<{tag}>\n"));
            while i < lines.len() {
                let Some((o, content)) = list_item(lines[i]) else {
                    break;
                };
                if o != ordered {
                    break;
                }
                let mut item = content.to_owned();
                i += 1;
                // Continuation lines (indented, not a new item).
                while i < lines.len()
                    && !lines[i].trim().is_empty()
                    && lines[i].starts_with("  ")
                    && list_item(lines[i]).is_none()
                {
                    item.push(' ');
                    item.push_str(lines[i].trim());
                    i += 1;
                }
                let (check, rest) = if let Some(r) = item.strip_prefix("[ ] ") {
                    ("<input type=\"checkbox\" disabled> ", r.to_owned())
                } else if let Some(r) = item
                    .strip_prefix("[x] ")
                    .or_else(|| item.strip_prefix("[X] "))
                {
                    ("<input type=\"checkbox\" checked disabled> ", r.to_owned())
                } else {
                    ("", item.clone())
                };
                out.push_str(&format!("<li>{check}{}</li>\n", inline(&rest)));
            }
            out.push_str(&format!("</{tag}>\n"));
            continue;
        }
        // Pipe tables: a header row, a separator row, then body rows.
        if t.contains('|') && i + 1 < lines.len() && is_table_sep(lines[i + 1]) {
            flush(&mut para, &mut out);
            let head = table_cells(line);
            out.push_str("<table>\n<thead><tr>");
            for h in &head {
                out.push_str(&format!("<th>{}</th>", inline(h)));
            }
            out.push_str("</tr></thead>\n<tbody>\n");
            i += 2;
            while i < lines.len() && lines[i].contains('|') && !lines[i].trim().is_empty() {
                out.push_str("<tr>");
                for c in table_cells(lines[i]) {
                    out.push_str(&format!("<td>{}</td>", inline(&c)));
                }
                out.push_str("</tr>\n");
                i += 1;
            }
            out.push_str("</tbody>\n</table>\n");
            continue;
        }
        para.push(line);
        i += 1;
    }
    flush(&mut para, &mut out);
    out
}

/// A complete, self-contained page for a Markdown artifact (inline styles
/// only: the artifact CSP allows nothing else), light and dark.
pub fn document(title: &str, md: &str) -> String {
    format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<title>{}</title>\n<style>\n{STYLE}</style>\n</head>\n<body>\n<main>\n{}</main>\n</body>\n</html>\n",
        escape(title),
        to_html(md)
    )
}

const STYLE: &str = r#":root { color-scheme: light dark; --fg: #1f1d1a; --muted: #6b665e; --line: #e6e2da; --code: #f4f1ec; --link: #2f5fbf; }
@media (prefers-color-scheme: dark) { :root { --fg: #ece9e4; --muted: #a39e96; --line: #3a3732; --code: #2a2825; --link: #8fb0f0; } }
body { margin: 0; font: 15px/1.6 -apple-system, BlinkMacSystemFont, "Segoe UI", Helvetica, Arial, sans-serif; color: var(--fg); }
main { max-width: 760px; margin: 0 auto; padding: 40px 24px 80px; }
h1, h2, h3, h4 { line-height: 1.25; margin: 1.6em 0 0.6em; }
h1 { font-size: 1.9em; } h2 { font-size: 1.45em; border-bottom: 1px solid var(--line); padding-bottom: 0.3em; }
p, ul, ol, pre, table, blockquote { margin: 0 0 1em; }
a { color: var(--link); }
code { font: 0.9em ui-monospace, SFMono-Regular, Menlo, monospace; background: var(--code); padding: 0.1em 0.35em; border-radius: 4px; }
pre { background: var(--code); padding: 12px 14px; border-radius: 8px; overflow: auto; }
pre code { background: none; padding: 0; }
blockquote { border-left: 3px solid var(--line); margin-left: 0; padding-left: 14px; color: var(--muted); }
table { border-collapse: collapse; } th, td { border: 1px solid var(--line); padding: 6px 10px; text-align: left; }
hr { border: 0; border-top: 1px solid var(--line); margin: 2em 0; }
li input { margin-right: 6px; }
.img { color: var(--muted); font-style: italic; }
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks() {
        let html = to_html(
            "# Plan\n\nIntro *text* and **bold** with `code`.\n\n- [ ] one\n- [x] two\n\n1. a\n2. b\n\n```rust\nfn x() {}\n```\n\n> quoted\n\n---\n\n| a | b |\n|---|---|\n| 1 | 2 |\n",
        );
        assert!(html.contains("<h1>Plan</h1>"), "{html}");
        assert!(
            html.contains(
                "<p>Intro <em>text</em> and <strong>bold</strong> with <code>code</code>.</p>"
            ),
            "{html}"
        );
        assert!(
            html.contains("<li><input type=\"checkbox\" disabled> one</li>"),
            "{html}"
        );
        assert!(
            html.contains("<li><input type=\"checkbox\" checked disabled> two</li>"),
            "{html}"
        );
        assert!(
            html.contains("<ol>\n<li>a</li>\n<li>b</li>\n</ol>"),
            "{html}"
        );
        assert!(
            html.contains("<pre><code class=\"language-rust\">fn x() {}</code></pre>"),
            "{html}"
        );
        assert!(
            html.contains("<blockquote>\n<p>quoted</p>\n</blockquote>"),
            "{html}"
        );
        assert!(html.contains("<hr>"), "{html}");
        assert!(
            html.contains("<th>a</th><th>b</th>") && html.contains("<td>1</td><td>2</td>"),
            "{html}"
        );
    }

    #[test]
    fn escapes_and_links() {
        let html = to_html(
            "<script>alert(1)</script> [ok](https://x.dev/?a=1&b=2) [bad](javascript:alert(1)) snake_case_name",
        );
        assert!(!html.contains("<script>"), "{html}");
        assert!(html.contains("&lt;script&gt;"), "{html}");
        assert!(
            html.contains(
                "<a href=\"https://x.dev/?a=1&amp;b=2\" rel=\"noopener noreferrer\">ok</a>"
            ),
            "{html}"
        );
        assert!(!html.contains("javascript:"), "{html}");
        assert!(html.contains("snake_case_name"), "{html}");
        let code = to_html("```\n<b>x</b>\n```");
        assert!(code.contains("&lt;b&gt;x&lt;/b&gt;"), "{code}");
    }

    #[test]
    fn page() {
        let page = document("A <title>", "# Hi");
        assert!(page.starts_with("<!doctype html>"));
        assert!(page.contains("<title>A &lt;title&gt;</title>"));
        assert!(page.contains("<h1>Hi</h1>"));
    }
}
