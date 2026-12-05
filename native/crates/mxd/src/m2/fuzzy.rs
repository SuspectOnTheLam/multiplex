//! The fuzzy path scorer behind `workspace.files` (protocols.md §2.5 M2):
//! smart case, bonuses for the start of a path segment, word starts after
//! `/ _ - .` and camelCase humps, characters in the basename and contiguous
//! runs; a small penalty per skipped character inside the match.

/// A scored match: higher is better; `indices` are the matched positions in
/// the path, in Unicode scalars, ascending.
#[derive(Debug, Clone, PartialEq)]
pub struct Match {
    pub score: f64,
    pub indices: Vec<u32>,
}

const MATCH: f32 = 16.0;
const SEGMENT_START: f32 = 30.0;
const WORD_START: f32 = 20.0;
const CAMEL: f32 = 20.0;
const BASENAME: f32 = 10.0;
const CONSECUTIVE: f32 = 18.0;
const GAP_OPEN: f32 = 3.0;
const GAP_EXTEND: f32 = 1.0;

/// A prepared query (whitespace removed; smart case).
#[derive(Debug, Clone)]
pub struct Query {
    chars: Vec<char>,
    case_sensitive: bool,
}

impl Query {
    /// `None` for an empty (or all-whitespace) query.
    pub fn new(q: &str) -> Option<Query> {
        let chars: Vec<char> = q.chars().filter(|c| !c.is_whitespace()).collect();
        if chars.is_empty() {
            return None;
        }
        let case_sensitive = chars.iter().any(|c| c.is_uppercase());
        Some(Query {
            chars,
            case_sensitive,
        })
    }

    fn eq(&self, q: char, p: char) -> bool {
        if self.case_sensitive {
            q == p
        } else {
            q == p || q.to_lowercase().eq(p.to_lowercase())
        }
    }

    /// Scores `path`; `None` when the query is not a subsequence of it.
    pub fn score(&self, path: &str) -> Option<Match> {
        let p: Vec<char> = path.chars().collect();
        let (n, m) = (self.chars.len(), p.len());
        if n > m {
            return None;
        }
        // Cheap subsequence check first.
        let mut qi = 0;
        for &c in &p {
            if qi < n && self.eq(self.chars[qi], c) {
                qi += 1;
            }
        }
        if qi < n {
            return None;
        }
        let base_start = path
            .trim_end_matches('/')
            .rfind('/')
            .map(|i| path[..=i].chars().count())
            .unwrap_or(0);
        let bonus = |j: usize| -> f32 {
            let mut b = if j >= base_start { BASENAME } else { 0.0 };
            if j == 0 {
                return b + SEGMENT_START;
            }
            let (prev, cur) = (p[j - 1], p[j]);
            b += if prev == '/' {
                SEGMENT_START
            } else if matches!(prev, '_' | '-' | '.' | ' ') {
                WORD_START
            } else if prev.is_lowercase() && cur.is_uppercase()
                || prev.is_alphabetic() && cur.is_ascii_digit()
            {
                CAMEL
            } else {
                0.0
            };
            b
        };
        const NONE: f32 = f32::NEG_INFINITY;
        // score[i][j]: best with query char i matched at path index j.
        let mut score = vec![NONE; n * m];
        // from[i][j]: where query char i-1 matched (usize::MAX for i == 0).
        let mut from = vec![usize::MAX; n * m];
        for i in 0..n {
            // Best of (score[i-1][k] + k) over k <= j-2, with its k.
            let mut run: (f32, usize) = (NONE, usize::MAX);
            for j in 0..m {
                if i > 0 && j >= 2 {
                    let k = j - 2;
                    let v = score[(i - 1) * m + k];
                    if v > NONE && v + k as f32 * GAP_EXTEND > run.0 {
                        run = (v + k as f32 * GAP_EXTEND, k);
                    }
                }
                if !self.eq(self.chars[i], p[j]) {
                    continue;
                }
                let here = MATCH + bonus(j);
                if i == 0 {
                    score[j] = here;
                    continue;
                }
                if j == 0 {
                    continue;
                }
                let mut best = NONE;
                let mut best_k = usize::MAX;
                let consec = score[(i - 1) * m + j - 1];
                if consec > NONE {
                    best = consec + CONSECUTIVE;
                    best_k = j - 1;
                }
                if run.0 > NONE {
                    // score[i-1][k] - (GAP_OPEN + (j-k-2) * GAP_EXTEND)
                    let gap = run.0 - GAP_OPEN - (j as f32 - 2.0) * GAP_EXTEND;
                    if gap > best {
                        best = gap;
                        best_k = run.1;
                    }
                }
                if best > NONE {
                    score[i * m + j] = best + here;
                    from[i * m + j] = best_k;
                }
            }
        }
        let last = (n - 1) * m;
        let (mut j, best) = (0..m)
            .map(|j| (j, score[last + j]))
            .filter(|(_, s)| *s > NONE)
            .max_by(|a, b| a.1.total_cmp(&b.1).then(b.0.cmp(&a.0)))?;
        let mut indices = vec![0u32; n];
        for i in (0..n).rev() {
            indices[i] = j as u32;
            if i > 0 {
                j = from[i * m + j];
            }
        }
        Some(Match {
            score: best as f64,
            indices,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rank<'a>(q: &str, paths: &[&'a str]) -> Vec<&'a str> {
        let q = Query::new(q).unwrap();
        let mut scored: Vec<(f64, &str)> = paths
            .iter()
            .filter_map(|p| q.score(p).map(|m| (m.score, *p)))
            .collect();
        scored.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.len().cmp(&b.1.len())));
        scored.into_iter().map(|(_, p)| p).collect()
    }

    #[test]
    fn appmod_prefers_the_camel_case_basename() {
        assert_eq!(
            rank(
                "appmod",
                &[
                    "docs/app-model.md",
                    "src/AppModel.swift",
                    "src/app/models.rs"
                ]
            ),
            vec![
                "src/AppModel.swift",
                "docs/app-model.md",
                "src/app/models.rs"
            ]
        );
    }

    #[test]
    fn indices_and_smart_case() {
        let m = Query::new("amd")
            .unwrap()
            .score("src/AppModel.swift")
            .unwrap();
        assert_eq!(m.indices, vec![4, 7, 9]);
        // Lowercase query matches any case; uppercase is exact.
        assert!(Query::new("appmodel").unwrap().score("AppModel").is_some());
        assert!(Query::new("APPmodel").unwrap().score("AppModel").is_none());
        assert!(Query::new("xyz").unwrap().score("AppModel").is_none());
        assert!(Query::new("   ").is_none());
        // Indices count Unicode scalars, not bytes.
        let m = Query::new("ü").unwrap().score("dïr/ü.txt").unwrap();
        assert_eq!(m.indices, vec![4]);
    }

    #[test]
    fn basename_and_contiguity_win() {
        assert_eq!(
            rank("main", &["m/a/i/n.rs", "src/main.rs", "domain/x.rs"])[0],
            "src/main.rs"
        );
        assert_eq!(
            rank("readme", &["docs/readme/index.md", "README.md"]),
            vec!["README.md", "docs/readme/index.md"]
        );
    }
}
