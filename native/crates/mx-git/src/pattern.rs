//! gitignore-syntax patterns, used for "files to copy" (`.worktreeinclude`
//! and the repo's `filesToCopy` globs).
//!
//! Supported: comments, blank lines, trailing-space trimming (and `\ `),
//! `!` negation (`\!` and `\#` escapes), trailing `/` for directories only,
//! anchoring by a leading or inner `/`, `*`, `?`, `[...]` (with `!`/`^`
//! negation and ranges), `\` escapes, and `**` as a whole segment (`**/x`,
//! `x/**`, `a/**/b`). A pattern without a slash matches a name at any depth.
//! As in git, a path matches when it, or any directory above it, matches.

/// One parsed pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pattern {
    raw: String,
    negated: bool,
    dir_only: bool,
    /// Path segments; an unanchored pattern starts with `**`.
    segments: Vec<String>,
    anchored: bool,
}

impl Pattern {
    /// Parse one line. `None` for blank lines and comments.
    pub fn parse(line: &str) -> Option<Pattern> {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() || line.starts_with('#') {
            return None;
        }
        let line = trim_trailing_spaces(line);
        let (negated, body) = match line.strip_prefix('!') {
            Some(rest) => (true, rest),
            None => (false, line),
        };
        // `\!` and `\#` at the start mean the literal character; the matcher
        // already reads `\x` as a literal x, so nothing else to do.
        let (dir_only, body) = match body.strip_suffix('/') {
            Some(rest) => (true, rest),
            None => (false, body),
        };
        if body.is_empty() {
            return None;
        }
        let anchored = body.contains('/');
        let body = body.strip_prefix('/').unwrap_or(body);
        let mut segments: Vec<String> = body
            .split('/')
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        if segments.is_empty() {
            return None;
        }
        if !anchored {
            segments.insert(0, "**".to_string());
        }
        Some(Pattern {
            raw: line.to_string(),
            negated,
            dir_only,
            segments,
            anchored,
        })
    }

    pub fn raw(&self) -> &str {
        &self.raw
    }

    pub fn is_negated(&self) -> bool {
        self.negated
    }

    /// Whether the pattern matches `path` itself (not considering parents).
    fn matches_exact(&self, components: &[&str], is_dir: bool) -> bool {
        if self.dir_only && !is_dir {
            return false;
        }
        match_segments(&self.segments, components)
    }

    /// Whether this anchored pattern could match something strictly inside `dir`.
    fn could_match_inside(&self, dir: &[&str]) -> bool {
        self.anchored && !self.negated && prefix_could_match(&self.segments, dir)
    }
}

fn trim_trailing_spaces(line: &str) -> &str {
    let mut end = line.len();
    let bytes = line.as_bytes();
    while end > 0 && bytes[end - 1] == b' ' {
        // A backslash-escaped space is kept.
        if end >= 2 && bytes[end - 2] == b'\\' {
            break;
        }
        end -= 1;
    }
    &line[..end]
}

/// An ordered list of patterns; the last matching one decides.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PatternSet {
    patterns: Vec<Pattern>,
}

impl PatternSet {
    /// Parse a file in gitignore syntax.
    pub fn parse(text: &str) -> Self {
        PatternSet {
            patterns: text.lines().filter_map(Pattern::parse).collect(),
        }
    }

    /// One pattern per glob.
    pub fn from_globs<S: AsRef<str>>(globs: &[S]) -> Self {
        PatternSet {
            patterns: globs
                .iter()
                .filter_map(|g| Pattern::parse(g.as_ref()))
                .collect(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.patterns.is_empty()
    }

    pub fn patterns(&self) -> &[Pattern] {
        &self.patterns
    }

    fn decide(&self, components: &[&str], is_dir: bool) -> Option<bool> {
        self.patterns
            .iter()
            .rev()
            .find(|p| p.matches_exact(components, is_dir))
            .map(|p| !p.negated)
    }

    /// Whether `path` (relative, `/`-separated) is selected: it or a parent
    /// directory matches, with the last matching pattern deciding at each level.
    pub fn matches(&self, path: &str, is_dir: bool) -> bool {
        let components: Vec<&str> = path.split('/').filter(|c| !c.is_empty()).collect();
        if components.is_empty() {
            return false;
        }
        for depth in 1..components.len() {
            if self.decide(&components[..depth], true) == Some(true) {
                return true;
            }
        }
        self.decide(&components, is_dir) == Some(true)
    }

    /// Whether an anchored pattern (one containing a `/`) could select a path
    /// strictly inside `dir`. Patterns without a slash never ask us to look
    /// inside directories that are ignored as a whole (like `node_modules/`).
    pub fn could_match_inside(&self, dir: &str) -> bool {
        let components: Vec<&str> = dir.split('/').filter(|c| !c.is_empty()).collect();
        self.patterns
            .iter()
            .any(|p| p.could_match_inside(&components))
    }
}

fn match_segments(pat: &[String], path: &[&str]) -> bool {
    match pat.split_first() {
        None => path.is_empty(),
        Some((first, rest)) if first == "**" => {
            if rest.is_empty() {
                return !path.is_empty();
            }
            (0..=path.len()).any(|i| match_segments(rest, &path[i..]))
        }
        Some((first, rest)) => match path.split_first() {
            Some((name, path_rest)) => wildmatch(first, name) && match_segments(rest, path_rest),
            None => false,
        },
    }
}

fn prefix_could_match(pat: &[String], dir: &[&str]) -> bool {
    match (pat.split_first(), dir.split_first()) {
        (None, _) => false,
        (Some(_), None) => true,
        (Some((first, _)), _) if first == "**" => true,
        (Some((first, rest)), Some((name, dir_rest))) => {
            wildmatch(first, name) && prefix_could_match(rest, dir_rest)
        }
    }
}

/// Match one path segment against a glob segment (`*`, `?`, `[...]`, `\x`).
pub fn wildmatch(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let n: Vec<char> = name.chars().collect();
    wild(&p, &n)
}

fn wild(p: &[char], n: &[char]) -> bool {
    let (mut pi, mut ni) = (0usize, 0usize);
    // Backtracking point for the last `*`: (pattern index after it, name index).
    let mut star: Option<(usize, usize)> = None;
    while ni < n.len() {
        if pi < p.len() {
            match p[pi] {
                '*' => {
                    while pi < p.len() && p[pi] == '*' {
                        pi += 1;
                    }
                    star = Some((pi, ni));
                    continue;
                }
                '?' => {
                    pi += 1;
                    ni += 1;
                    continue;
                }
                '[' => match bracket(&p[pi..], n[ni]) {
                    Some((true, len)) => {
                        pi += len;
                        ni += 1;
                        continue;
                    }
                    Some((false, _)) => {}
                    // An unterminated `[` is a literal.
                    None if n[ni] == '[' => {
                        pi += 1;
                        ni += 1;
                        continue;
                    }
                    None => {}
                },
                '\\' if pi + 1 < p.len() => {
                    if p[pi + 1] == n[ni] {
                        pi += 2;
                        ni += 1;
                        continue;
                    }
                }
                c => {
                    if c == n[ni] {
                        pi += 1;
                        ni += 1;
                        continue;
                    }
                }
            }
        }
        match star {
            Some((sp, sn)) => {
                pi = sp;
                ni = sn + 1;
                star = Some((sp, sn + 1));
            }
            None => return false,
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

/// Match a `[...]` class at the start of `p` against `c`. Returns whether it
/// matched and the class's length, or `None` if the class is unterminated.
fn bracket(p: &[char], c: char) -> Option<(bool, usize)> {
    let mut i = 1;
    let negate = matches!(p.get(i), Some('!') | Some('^'));
    if negate {
        i += 1;
    }
    let mut matched = false;
    let mut first = true;
    while i < p.len() {
        let mut lo = p[i];
        if lo == ']' && !first {
            return Some((matched != negate, i + 1));
        }
        first = false;
        if lo == '\\' && i + 1 < p.len() {
            i += 1;
            lo = p[i];
        }
        if i + 2 < p.len() && p[i + 1] == '-' && p[i + 2] != ']' {
            let mut hi = p[i + 2];
            let mut step = 3;
            if hi == '\\' && i + 3 < p.len() {
                hi = p[i + 3];
                step = 4;
            }
            if lo <= c && c <= hi {
                matched = true;
            }
            i += step;
        } else {
            if lo == c {
                matched = true;
            }
            i += 1;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildmatch_basics() {
        assert!(wildmatch(".env*", ".env"));
        assert!(wildmatch(".env*", ".env.local"));
        assert!(!wildmatch(".env*", "x.env"));
        assert!(wildmatch("*.log", "a.log"));
        assert!(wildmatch("a?c", "abc"));
        assert!(!wildmatch("a?c", "ac"));
        assert!(wildmatch("[abc].txt", "b.txt"));
        assert!(!wildmatch("[!abc].txt", "b.txt"));
        assert!(wildmatch("[^abc].txt", "d.txt"));
        assert!(wildmatch("[a-c]x", "bx"));
        assert!(!wildmatch("[a-c]x", "dx"));
        assert!(wildmatch("[]]", "]"));
        assert!(wildmatch("\\*", "*"));
        assert!(!wildmatch("\\*", "a"));
        assert!(wildmatch("a*b*c", "aXXbYYc"));
        assert!(!wildmatch("a*b*c", "aXXbYY"));
        assert!(wildmatch("[", "["));
        assert!(wildmatch("**", "anything"));
        assert!(wildmatch("é*", "étoile"));
    }

    #[test]
    fn unanchored_matches_at_any_depth() {
        let s = PatternSet::from_globs(&[".env*"]);
        assert!(s.matches(".env", false));
        assert!(s.matches("packages/api/.env.local", false));
        assert!(!s.matches("src/env.ts", false));
        assert!(!s.could_match_inside("node_modules"));
    }

    #[test]
    fn anchored_patterns() {
        let s = PatternSet::parse("/config/*.json\nlocal/settings.yml\n");
        assert!(s.matches("config/app.json", false));
        assert!(!s.matches("x/config/app.json", false));
        assert!(!s.matches("config/sub/app.json", false));
        assert!(s.matches("local/settings.yml", false));
        assert!(s.could_match_inside("config"));
        assert!(s.could_match_inside("local"));
        assert!(!s.could_match_inside("other"));
        assert!(!s.could_match_inside("config/sub"));
    }

    #[test]
    fn double_star() {
        let s = PatternSet::parse("**/secrets.txt\nassets/**\na/**/z\n");
        assert!(s.matches("secrets.txt", false));
        assert!(s.matches("deep/er/secrets.txt", false));
        assert!(s.matches("assets/img/logo.png", false));
        assert!(!s.matches("assets", true));
        assert!(s.matches("a/z", false));
        assert!(s.matches("a/b/c/z", false));
        assert!(s.could_match_inside("anything"));
    }

    #[test]
    fn directories_negation_and_parents() {
        let s = PatternSet::parse("# comment\n\n.cache/\n*.key\n!public.key\nbuild\n");
        assert!(s.matches(".cache", true));
        assert!(!s.matches(".cache", false));
        assert!(s.matches(".cache/data/x.bin", false), "parent dir matched");
        assert!(s.matches("a.key", false));
        assert!(!s.matches("public.key", false));
        assert!(
            s.matches("build/out/public.key", false),
            "a matched parent wins over negation"
        );
        assert!(!s.matches("src/main.rs", false));
    }

    #[test]
    fn parsing_edge_cases() {
        assert!(Pattern::parse("").is_none());
        assert!(Pattern::parse("# c").is_none());
        assert!(Pattern::parse("/").is_none());
        let p = Pattern::parse("\\#hash").unwrap();
        assert!(PatternSet { patterns: vec![p] }.matches("#hash", false));
        let p = Pattern::parse("\\!bang").unwrap();
        assert!(!p.is_negated());
        assert!(PatternSet { patterns: vec![p] }.matches("!bang", false));
        let s = PatternSet::parse("trail   \nkeep\\ \r\n");
        assert!(s.matches("trail", false));
        assert!(s.matches("keep ", false));
        assert_eq!(s.patterns().len(), 2);
    }
}
