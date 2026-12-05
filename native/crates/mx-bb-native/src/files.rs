//! File index, fuzzy match and content search (hot path H6).
//!
//! Target seams: the host daemon's `host.list_files` / `list_paths`
//! (`apps/host-daemon/src/command-handlers/file-list.ts`) and
//! `@bb/fuzzy-match` (`fuzzyMatchPaths`: `{ item, score, positions }`).
//! Content search is net-new (mxd `search_blocking` lineage).
//!
//! JS API:
//! - `filesListPaths(root, options?): string[]` (gitignore-aware walk,
//!   `/`-separated paths relative to `root`)
//! - `filesFuzzyMatch(query, candidates, limit): FuzzyMatch[]` (nucleo; the
//!   owner must reconcile scores and `positions` with `@bb/fuzzy-match`)
//! - `filesSearchContent(root, pattern, options?): Promise<ContentMatch[]>`
//! - `filesWalkPaths(root, options): Promise<FilesPathList>`: the host
//!   daemon's `listPathsRecursively` walk ([`index`]), optionally watched
//! - `FilesPathList.candidates(query, limit)` / `filesPathCandidates(paths,
//!   query, limit)`: items `fuzzyMatchPaths` can return ([`rank`])

use grep_regex::RegexMatcherBuilder;
use grep_searcher::{SearcherBuilder, sinks};
use ignore::WalkBuilder;
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use std::path::Path;

#[derive(Debug, Clone, Default)]
pub struct ListOptions {
    pub limit: Option<usize>,
    pub include_hidden: bool,
    pub respect_gitignore: bool,
}

fn relative_slash_path(root: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(root).ok()?;
    let text = relative.to_str()?;
    if text.is_empty() {
        return None;
    }
    Some(if std::path::MAIN_SEPARATOR == '/' {
        text.to_string()
    } else {
        text.replace(std::path::MAIN_SEPARATOR, "/")
    })
}

fn walker(root: &Path, include_hidden: bool, respect_gitignore: bool) -> WalkBuilder {
    let mut builder = WalkBuilder::new(root);
    builder
        .hidden(!include_hidden)
        .git_ignore(respect_gitignore)
        .git_exclude(respect_gitignore)
        .git_global(respect_gitignore)
        .ignore(respect_gitignore)
        .parents(respect_gitignore)
        .require_git(false)
        .filter_entry(|entry| entry.file_name() != ".git");
    builder
}

/// Files under `root` (not directories), relative, `/`-separated.
pub fn list_paths(root: &Path, options: &ListOptions) -> Vec<String> {
    let limit = options.limit.unwrap_or(usize::MAX);
    let mut out = Vec::new();
    for entry in walker(root, options.include_hidden, options.respect_gitignore).build() {
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        if let Some(rel) = relative_slash_path(root, entry.path()) {
            out.push(rel);
            if out.len() >= limit {
                break;
            }
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FuzzyHit {
    pub index: usize,
    pub score: u32,
    /// Matched character indexes (Unicode scalar values), ascending.
    pub positions: Vec<u32>,
}

/// Best `limit` candidates for `query`, best first; ties keep input order.
/// An empty query returns the first `limit` candidates with score 0.
pub fn fuzzy_match(query: &str, candidates: &[String], limit: usize) -> Vec<FuzzyHit> {
    if limit == 0 {
        return Vec::new();
    }
    if query.is_empty() {
        return (0..candidates.len().min(limit))
            .map(|index| FuzzyHit {
                index,
                score: 0,
                positions: Vec::new(),
            })
            .collect();
    }
    let mut config = Config::DEFAULT;
    config.set_match_paths();
    let mut matcher = Matcher::new(config);
    let pattern = Pattern::parse(query, CaseMatching::Smart, Normalization::Smart);
    let mut buf = Vec::new();
    let mut hits: Vec<FuzzyHit> = Vec::new();
    for (index, candidate) in candidates.iter().enumerate() {
        let haystack = Utf32Str::new(candidate, &mut buf);
        if pattern.score(haystack, &mut matcher).is_none() {
            continue;
        }
        let mut positions = Vec::new();
        let haystack = Utf32Str::new(candidate, &mut buf);
        if let Some(score) = pattern.indices(haystack, &mut matcher, &mut positions) {
            positions.sort_unstable();
            positions.dedup();
            hits.push(FuzzyHit {
                index,
                score,
                positions,
            });
        }
    }
    hits.sort_by(|a, b| b.score.cmp(&a.score).then(a.index.cmp(&b.index)));
    hits.truncate(limit);
    hits
}

#[derive(Debug, Clone, Default)]
pub struct SearchOptions {
    pub limit: Option<usize>,
    pub case_insensitive: bool,
    pub include_hidden: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentHit {
    pub path: String,
    pub line_number: u64,
    pub line: String,
}

/// Regex content search over the gitignore-aware walk of `root`. Binary
/// files are skipped; lines are returned without their terminator.
pub fn search_content(
    root: &Path,
    pattern: &str,
    options: &SearchOptions,
) -> Result<Vec<ContentHit>, String> {
    let matcher = RegexMatcherBuilder::new()
        .case_insensitive(options.case_insensitive)
        .build(pattern)
        .map_err(|e| e.to_string())?;
    let limit = options.limit.unwrap_or(1000);
    let mut searcher = SearcherBuilder::new()
        .line_number(true)
        .binary_detection(grep_searcher::BinaryDetection::quit(0))
        .build();
    let mut hits = Vec::new();
    for entry in walker(root, options.include_hidden, true).build() {
        if hits.len() >= limit {
            break;
        }
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let Some(rel) = relative_slash_path(root, entry.path()) else {
            continue;
        };
        let _ = searcher.search_path(
            &matcher,
            entry.path(),
            sinks::UTF8(|line_number, line| {
                hits.push(ContentHit {
                    path: rel.clone(),
                    line_number,
                    line: line.trim_end_matches(['\n', '\r']).to_string(),
                });
                Ok(hits.len() < limit)
            }),
        );
    }
    hits.truncate(limit);
    Ok(hits)
}

/// Candidate selection for `@bb/fuzzy-match` `fuzzyMatchPaths`.
///
/// A port of bb's path ranking (path intent tiers + relevance bonus) over a
/// port of fzf-js 0.5.2's `fuzzyMatchV2` / `fuzzyMatchV1` (smart case,
/// forward, start/length tiebreakers), for ASCII paths and queries. It
/// computes the same scores and order as the JS code and returns the best
/// `limit` item indexes. The host daemon then runs the JS `fuzzyMatchPaths`
/// on those candidates only, so returned scores and `positions` always come
/// from bb's own code; this module only has to keep the right items.
///
/// Differences that can only change which item wins an exact tie at the
/// cut-off (callers ask for a margin above the real limit):
/// - fzf-js reuses one module-level scratch slab without clearing it; one
///   read in the V2 backtrace can see stale cells. Here cells start at 0.
/// - Paths with non-ASCII characters are not ranked here; they are always
///   returned as candidates and ranked by the JS code.
pub mod rank {
    use std::cmp::Ordering;

    const SCORE_MATCH: i32 = 16;
    const SCORE_GAP_START: i32 = -3;
    const SCORE_GAP_EXTENSION: i32 = -1;
    const BONUS_BOUNDARY: i32 = SCORE_MATCH / 2;
    const BONUS_NON_WORD: i32 = SCORE_MATCH / 2;
    const BONUS_CAMEL_123: i32 = BONUS_BOUNDARY + SCORE_GAP_EXTENSION;
    const BONUS_CONSECUTIVE: i32 = -(SCORE_GAP_START + SCORE_GAP_EXTENSION);
    const BONUS_FIRST_CHAR_MULTIPLIER: i32 = 2;
    const SLAB_16_SIZE: usize = 100 * 1024;

    pub const QUERY_MAX_LENGTH: usize = 256;
    const STRUCTURED_QUERY_SEGMENT_MAX_COUNT: usize = 8;
    const IMPLICIT_DIRECTORY_QUERY_MIN_LENGTH: usize = 2;
    const FZF_MAX_SCORE_PER_QUERY_CHAR: i64 = 32;

    const RANK_UNIT: i64 = 1_000_000;
    const RANK_PLAIN: i64 = 0;
    const RANK_DIRECTORY_SEGMENT_PREFIX: i64 = 1;
    const RANK_STRUCTURED: i64 = 2;
    const RANK_EXACT_DIRECTORY_PREFIX: i64 = 3;

    const DIRECTORY_SEGMENT_EXACT: i64 = 30_000;
    const DIRECTORY_SEGMENT_PREFIX: i64 = 25_000;
    const ROOT_DIRECTORY_SEGMENT: i64 = 5_000;
    const CONSECUTIVE_SEGMENT: i64 = 5_000;
    const LEAF_SEGMENT: i64 = 50_000;

    const BASE_NAME_CONTAINS: i64 = 10_000;
    const BASE_NAME_SUBSEQUENCE: i64 = 5_000;
    const PATH_CONTAINS: i64 = 1_000;
    const REPEATED_PATH_HIT: i64 = 500;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct FzfResult {
        pub start: usize,
        pub end: usize,
        pub score: i32,
    }

    fn char_class(c: u8) -> u8 {
        if c.is_ascii_lowercase() {
            1
        } else if c.is_ascii_uppercase() {
            2
        } else if c.is_ascii_digit() {
            4
        } else {
            0
        }
    }

    fn bonus_for(prev: u8, curr: u8) -> i32 {
        if prev == 0 && curr != 0 {
            BONUS_BOUNDARY
        } else if (prev == 1 && curr == 2) || (prev != 4 && curr == 4) {
            BONUS_CAMEL_123
        } else if curr == 0 {
            BONUS_NON_WORD
        } else {
            0
        }
    }

    fn position(haystack: &[u8], needle: u8) -> Option<usize> {
        haystack.iter().position(|&c| c == needle)
    }

    fn try_skip(input: &[u8], case_sensitive: bool, c: u8, from: usize) -> Option<usize> {
        let rest = input.get(from..).unwrap_or(&[]);
        let mut idx = position(rest, c);
        if idx == Some(0) {
            return Some(from);
        }
        if !case_sensitive && c.is_ascii_lowercase() {
            let scope = match idx {
                Some(i) => &rest[..i],
                None => rest,
            };
            if let Some(u) = position(scope, c - 32) {
                idx = Some(u);
            }
        }
        idx.map(|i| from + i)
    }

    fn ascii_fuzzy_index(input: &[u8], pattern: &[u8], case_sensitive: bool) -> Option<usize> {
        let mut first = 0;
        let mut idx = 0;
        for (pidx, &p) in pattern.iter().enumerate() {
            idx = try_skip(input, case_sensitive, p, idx)?;
            if pidx == 0 && idx > 0 {
                first = idx - 1;
            }
            idx += 1;
        }
        Some(first)
    }

    fn lower(c: u8, case_sensitive: bool) -> u8 {
        if !case_sensitive && c.is_ascii_uppercase() {
            c + 32
        } else {
            c
        }
    }

    fn calculate_score(
        case_sensitive: bool,
        text: &[u8],
        pattern: &[u8],
        sidx: usize,
        eidx: usize,
        positions: Option<&mut Vec<usize>>,
    ) -> i32 {
        let mut pidx = 0;
        let mut score = 0;
        let mut in_gap = false;
        let mut consecutive = 0;
        let mut first_bonus = 0;
        let mut prev_class = if sidx > 0 {
            char_class(text[sidx - 1])
        } else {
            0
        };
        let mut positions = positions;
        for (idx, &raw) in text.iter().enumerate().take(eidx).skip(sidx) {
            let class = char_class(raw);
            let rune = lower(raw, case_sensitive);
            if pattern.get(pidx) == Some(&rune) {
                if let Some(p) = positions.as_deref_mut() {
                    p.push(idx);
                }
                score += SCORE_MATCH;
                let mut bonus = bonus_for(prev_class, class);
                if consecutive == 0 {
                    first_bonus = bonus;
                } else {
                    if bonus == BONUS_BOUNDARY {
                        first_bonus = bonus;
                    }
                    bonus = bonus.max(first_bonus).max(BONUS_CONSECUTIVE);
                }
                score += if pidx == 0 {
                    bonus * BONUS_FIRST_CHAR_MULTIPLIER
                } else {
                    bonus
                };
                in_gap = false;
                consecutive += 1;
                pidx += 1;
            } else {
                score += if in_gap {
                    SCORE_GAP_EXTENSION
                } else {
                    SCORE_GAP_START
                };
                in_gap = true;
                consecutive = 0;
                first_bonus = 0;
            }
            prev_class = class;
        }
        score
    }

    fn fuzzy_v1(
        case_sensitive: bool,
        text: &[u8],
        pattern: &[u8],
        positions: Option<&mut Vec<usize>>,
    ) -> Option<FzfResult> {
        if pattern.is_empty() {
            return Some(FzfResult {
                start: 0,
                end: 0,
                score: 0,
            });
        }
        ascii_fuzzy_index(text, pattern, case_sensitive)?;
        let mut pidx = 0;
        let mut sidx: Option<usize> = None;
        let mut eidx: Option<usize> = None;
        for (index, &raw) in text.iter().enumerate() {
            if lower(raw, case_sensitive) == pattern[pidx] {
                if sidx.is_none() {
                    sidx = Some(index);
                }
                pidx += 1;
                if pidx == pattern.len() {
                    eidx = Some(index + 1);
                    break;
                }
            }
        }
        let (mut sidx, eidx) = (sidx?, eidx?);
        let mut p = pidx as isize - 1;
        for index in (sidx..eidx).rev() {
            if lower(text[index], case_sensitive) == pattern[p as usize] {
                p -= 1;
                if p < 0 {
                    sidx = index;
                    break;
                }
            }
        }
        let score = calculate_score(case_sensitive, text, pattern, sidx, eidx, positions);
        Some(FzfResult {
            start: sidx,
            end: eidx,
            score,
        })
    }

    /// fzf-js `fuzzyMatchV2` (forward, normalize irrelevant for ASCII).
    /// `positions` receives the matched indexes in descending order.
    pub fn fuzzy_v2(
        case_sensitive: bool,
        input: &[u8],
        pattern: &[u8],
        positions: Option<&mut Vec<usize>>,
    ) -> Option<FzfResult> {
        let m = pattern.len();
        if m == 0 {
            return Some(FzfResult {
                start: 0,
                end: 0,
                score: 0,
            });
        }
        let n = input.len();
        if n * m > SLAB_16_SIZE {
            return fuzzy_v1(case_sensitive, input, pattern, positions);
        }
        let idx = ascii_fuzzy_index(input, pattern, case_sensitive)?;
        SCRATCH.with(|scratch| {
            let mut scratch = scratch.borrow_mut();
            fuzzy_v2_dp(case_sensitive, input, pattern, idx, positions, &mut scratch)
        })
    }

    #[derive(Default)]
    struct Scratch {
        h0: Vec<i32>,
        c0: Vec<i32>,
        b: Vec<i32>,
        f: Vec<usize>,
        t: Vec<u8>,
        h: Vec<i32>,
        cc: Vec<i32>,
    }

    thread_local! {
        static SCRATCH: std::cell::RefCell<Scratch> = std::cell::RefCell::new(Scratch::default());
    }

    fn reset<T: Copy + Default>(buffer: &mut Vec<T>, len: usize) {
        buffer.clear();
        buffer.resize(len, T::default());
    }

    fn fuzzy_v2_dp(
        case_sensitive: bool,
        input: &[u8],
        pattern: &[u8],
        idx: usize,
        positions: Option<&mut Vec<usize>>,
        scratch: &mut Scratch,
    ) -> Option<FzfResult> {
        let m = pattern.len();
        let n = input.len();
        let Scratch {
            h0,
            c0,
            b,
            f,
            t,
            h,
            cc,
        } = scratch;
        reset(h0, n);
        reset(c0, n);
        reset(b, n);
        reset(f, m);
        t.clear();
        t.extend_from_slice(input);
        let mut max_score = 0i32;
        let mut max_pos = 0usize;
        let mut pidx = 0usize;
        let mut last_idx = 0usize;
        let pchar0 = pattern[0];
        let mut pchar = pattern[0];
        let mut prev_h0 = 0i32;
        let mut prev_class = 0u8;
        let mut in_gap = false;
        for col in idx..n {
            let class = char_class(t[col]);
            let c = if !case_sensitive && class == 2 {
                t[col] + 32
            } else {
                t[col]
            };
            t[col] = c;
            let bonus = bonus_for(prev_class, class);
            b[col] = bonus;
            prev_class = class;
            if c == pchar {
                if pidx < m {
                    f[pidx] = col;
                    pidx += 1;
                    pchar = pattern[pidx.min(m - 1)];
                }
                last_idx = col;
            }
            if c == pchar0 {
                let score = SCORE_MATCH + bonus * BONUS_FIRST_CHAR_MULTIPLIER;
                h0[col] = score;
                c0[col] = 1;
                if m == 1 && score > max_score {
                    max_score = score;
                    max_pos = col;
                    if bonus == BONUS_BOUNDARY {
                        break;
                    }
                }
                in_gap = false;
            } else {
                let gap = if in_gap {
                    SCORE_GAP_EXTENSION
                } else {
                    SCORE_GAP_START
                };
                h0[col] = (prev_h0 + gap).max(0);
                c0[col] = 0;
                in_gap = true;
            }
            prev_h0 = h0[col];
        }
        if pidx != m {
            return None;
        }
        if m == 1 {
            if let Some(p) = positions {
                p.push(max_pos);
            }
            return Some(FzfResult {
                start: max_pos,
                end: max_pos + 1,
                score: max_score,
            });
        }
        let f0 = f[0];
        let width = last_idx - f0 + 1;
        reset(h, width * m);
        h[..width].copy_from_slice(&h0[f0..=last_idx]);
        reset(cc, width * m);
        cc[..width].copy_from_slice(&c0[f0..=last_idx]);
        for (pidx2, &fcol) in f.iter().enumerate().skip(1) {
            let pchar2 = pattern[pidx2];
            let row = pidx2 * width;
            let base = row + fcol - f0;
            let mut in_gap2 = false;
            h[base - 1] = 0;
            for col in fcol..=last_idx {
                let off2 = col - fcol;
                let gap = if in_gap2 {
                    SCORE_GAP_EXTENSION
                } else {
                    SCORE_GAP_START
                };
                let s2 = h[base - 1 + off2] + gap;
                let mut s1 = 0;
                let mut consecutive = 0;
                if pchar2 == t[col] {
                    let diag = base - 1 - width + off2;
                    s1 = h[diag] + SCORE_MATCH;
                    let mut bb = b[col];
                    consecutive = cc[diag] + 1;
                    if bb == BONUS_BOUNDARY {
                        consecutive = 1;
                    } else if consecutive > 1 {
                        let back = (col + 1).checked_sub(consecutive as usize);
                        let earlier = back.and_then(|i| b.get(i)).copied().unwrap_or(0);
                        bb = bb.max(BONUS_CONSECUTIVE.max(earlier));
                    }
                    if s1 + bb < s2 {
                        s1 += b[col];
                        consecutive = 0;
                    } else {
                        s1 += bb;
                    }
                }
                cc[base + off2] = consecutive;
                in_gap2 = s1 < s2;
                let score = s1.max(s2).max(0);
                if pidx2 == m - 1 && score > max_score {
                    max_score = score;
                    max_pos = col;
                }
                h[base + off2] = score;
            }
        }
        let mut i = m - 1;
        let mut j = max_pos;
        let mut prefer_match = true;
        let mut positions = positions;
        loop {
            let ii = i * width;
            let j0 = j.checked_sub(f0)?;
            let s = *h.get(ii + j0)?;
            let mut s1 = 0;
            let mut s2 = 0;
            if i > 0 && j >= f[i] {
                s1 = *h.get((ii + j0).checked_sub(width + 1)?)?;
            }
            if j > f[i] {
                s2 = *h.get(ii + j0 - 1)?;
            }
            if s > s1 && (s > s2 || (s == s2 && prefer_match)) {
                if let Some(p) = positions.as_deref_mut() {
                    p.push(j);
                }
                if i == 0 {
                    break;
                }
                i -= 1;
            }
            let next = ii + width + j0 + 1;
            prefer_match = cc[ii + j0] > 1 || (next < cc.len() && cc[next] > 0);
            j = j.checked_sub(1)?;
        }
        Some(FzfResult {
            start: j,
            end: max_pos + 1,
            score: max_score,
        })
    }

    fn has_upper(s: &[u8]) -> bool {
        s.iter().any(u8::is_ascii_uppercase)
    }

    /// One fzf-js `Fzf.find` over `texts` with `forward: true`, smart case
    /// and the `[byStartAsc, byLengthAsc]` tiebreakers: the best match.
    fn fzf_best<'a>(
        texts: impl Iterator<Item = (usize, &'a [u8])>,
        query: &[u8],
    ) -> Option<(usize, FzfResult)> {
        let case_sensitive = has_upper(query);
        let mut best: Option<(usize, usize, FzfResult)> = None;
        for (key, text) in texts {
            if query.len() > text.len() {
                continue;
            }
            let Some(result) = fuzzy_v2(case_sensitive, text, query, None) else {
                continue;
            };
            let better = match &best {
                None => true,
                Some((_, len, current)) => {
                    result.score > current.score
                        || (result.score == current.score
                            && (result.start < current.start
                                || (result.start == current.start && text.len() < *len)))
                }
            };
            if better {
                best = Some((key, text.len(), result));
            }
        }
        best.map(|(key, _, result)| (key, result))
    }

    #[derive(Debug, Clone, Copy)]
    pub struct Ranked {
        pub index: usize,
        pub score: i64,
        pub start: i64,
    }

    pub struct Item<'a> {
        pub index: usize,
        pub path: &'a [u8],
        pub lower: &'a [u8],
    }

    fn compare(items: &[Item<'_>], a: &Ranked, b: &Ranked) -> Ordering {
        let pa = items[a.index].path;
        let pb = items[b.index].path;
        b.score
            .cmp(&a.score)
            .then(a.start.cmp(&b.start))
            .then(pa.len().cmp(&pb.len()))
            .then(pa.cmp(pb))
            .then(a.index.cmp(&b.index))
    }

    fn merge(items: &[Item<'_>], mut matches: Vec<Ranked>) -> Vec<Ranked> {
        matches.sort_by(|a, b| compare(items, a, b));
        let mut seen = vec![false; items.len()];
        matches.retain(|m| !std::mem::replace(&mut seen[m.index], true));
        matches
    }

    fn comparable<'a>(query: &[u8], item: &'a Item<'_>) -> &'a [u8] {
        if has_upper(query) {
            item.path
        } else {
            item.lower
        }
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        needle.is_empty() || haystack.windows(needle.len()).any(|w| w == needle)
    }

    fn count_occurrences(value: &[u8], query: &[u8]) -> i64 {
        if query.is_empty() {
            return 0;
        }
        let mut count = 0;
        let mut start = 0;
        while start + query.len() <= value.len() {
            match value[start..].windows(query.len()).position(|w| w == query) {
                Some(found) => {
                    count += 1;
                    start += found + query.len();
                }
                None => break,
            }
        }
        count
    }

    fn is_subsequence(query: &[u8], value: &[u8]) -> bool {
        let mut qi = 0;
        for &c in value {
            if query.get(qi) == Some(&c) {
                qi += 1;
            }
            if qi == query.len() {
                return true;
            }
        }
        query.is_empty()
    }

    fn base_name(path: &[u8]) -> &[u8] {
        match path.iter().rposition(|&c| c == b'/') {
            Some(i) => &path[i + 1..],
            None => path,
        }
    }

    fn relevance_bonus(value: &[u8], query: &[u8]) -> i64 {
        let base = base_name(value);
        let mut bonus = 0;
        if contains(base, query) {
            bonus += BASE_NAME_CONTAINS;
        }
        if is_subsequence(query, base) {
            bonus += BASE_NAME_SUBSEQUENCE;
        }
        if contains(value, query) {
            bonus += PATH_CONTAINS;
        }
        bonus + count_occurrences(value, query) * REPEATED_PATH_HIT
    }

    fn lowercase(bytes: &[u8]) -> Vec<u8> {
        bytes.to_ascii_lowercase()
    }

    fn path_relevance_bonus(path: &[u8], query: &[u8]) -> i64 {
        if has_upper(query) {
            relevance_bonus(path, query)
        } else {
            relevance_bonus(&lowercase(path), query)
        }
    }

    /// Offsets of every `/`: the ends of the directory segments.
    fn memchr_slashes(path: &[u8]) -> impl Iterator<Item = usize> + '_ {
        path.iter()
            .enumerate()
            .filter(|(_, c)| **c == b'/')
            .map(|(i, _)| i)
    }

    struct Segment<'a> {
        text: &'a [u8],
        start: usize,
        is_file_name: bool,
    }

    fn split_segments(path: &[u8]) -> Vec<Segment<'_>> {
        let parts: Vec<&[u8]> = path.split(|&c| c == b'/').collect();
        let count = parts.len();
        let mut start = 0;
        parts
            .into_iter()
            .enumerate()
            .map(|(i, text)| {
                let segment = Segment {
                    text,
                    start,
                    is_file_name: i + 1 == count,
                };
                start += text.len() + 1;
                segment
            })
            .collect()
    }

    struct SegmentMatch {
        segment_index: usize,
        score: i64,
        start: usize,
    }

    fn path_segment_match(
        query: &[u8],
        segments: &[Segment<'_>],
        start_segment_index: usize,
        skip_file_name: bool,
    ) -> Option<SegmentMatch> {
        let candidates = segments
            .iter()
            .enumerate()
            .filter(|(i, s)| *i >= start_segment_index && !(skip_file_name && s.is_file_name))
            .map(|(i, s)| (i, s.text));
        let (segment_index, result) = fzf_best(candidates, query)?;
        let segment = &segments[segment_index];
        Some(SegmentMatch {
            segment_index,
            score: result.score as i64,
            start: segment.start + result.start,
        })
    }

    fn directory_segment_prefix_match(item: &Item<'_>, query: &[u8]) -> Option<Ranked> {
        if query.len() < IMPLICIT_DIRECTORY_QUERY_MIN_LENGTH {
            return None;
        }
        let source = comparable(query, item);
        let mut best: Option<(i64, usize)> = None;
        let mut start = 0;
        for end in memchr_slashes(item.path) {
            let value = &source[start..end];
            let segment_start = start;
            start = end + 1;
            let mut score = if value == query {
                DIRECTORY_SEGMENT_EXACT
            } else if value.starts_with(query) {
                DIRECTORY_SEGMENT_PREFIX - value.len().saturating_sub(query.len()) as i64
            } else {
                continue;
            };
            if segment_start == 0 {
                score += ROOT_DIRECTORY_SEGMENT;
            }
            let better = match best {
                None => true,
                Some((s, best_start)) => score > s || (score == s && segment_start < best_start),
            };
            if better {
                best = Some((score, segment_start));
            }
        }
        best.map(|(score, start)| Ranked {
            index: item.index,
            score: RANK_DIRECTORY_SEGMENT_PREFIX * RANK_UNIT + score,
            start: start as i64,
        })
    }

    fn exact_directory_prefix_match(item: &Item<'_>, query: &[u8]) -> Option<Ranked> {
        let last_slash = query.iter().rposition(|&c| c == b'/')?;
        let prefix = &query[..=last_slash];
        let leaf = &query[last_slash + 1..];
        if prefix.is_empty() {
            return None;
        }
        let value = comparable(prefix, item);
        if !value.starts_with(prefix) {
            return None;
        }
        if leaf.is_empty() {
            return Some(Ranked {
                index: item.index,
                score: RANK_EXACT_DIRECTORY_PREFIX * RANK_UNIT,
                start: 0,
            });
        }
        let tail = &item.path[prefix.len()..];
        let (_, result) = fzf_best(std::iter::once((0, tail)), leaf)?;
        Some(Ranked {
            index: item.index,
            score: RANK_EXACT_DIRECTORY_PREFIX * RANK_UNIT
                + result.score as i64
                + path_relevance_bonus(tail, leaf),
            start: 0,
        })
    }

    fn structured_match(item: &Item<'_>, query: &[u8]) -> Option<Ranked> {
        let query_segments: Vec<&[u8]> = query
            .split(|&c| c == b'/')
            .filter(|s| !s.is_empty())
            .collect();
        if query_segments.is_empty() || query_segments.len() > STRUCTURED_QUERY_SEGMENT_MAX_COUNT {
            return None;
        }
        let trailing_slash = query.ends_with(b"/");
        let segments = split_segments(item.path);
        let mut score = 0i64;
        let mut first_start: Option<usize> = None;
        let mut next = 0;
        let last = query_segments.len() - 1;
        for (qi, query_segment) in query_segments.iter().enumerate() {
            let m =
                path_segment_match(query_segment, &segments, next, trailing_slash && qi == last)?;
            first_start = Some(first_start.map_or(m.start, |s| s.min(m.start)));
            score += m.score;
            if m.segment_index == next {
                score += CONSECUTIVE_SEGMENT;
            }
            next = m.segment_index + 1;
        }
        if let Some(leaf) = segments.last() {
            let leaf_query = query_segments[last];
            let leaf_only = [Segment {
                text: leaf.text,
                start: leaf.start,
                is_file_name: true,
            }];
            if let Some(m) = path_segment_match(leaf_query, &leaf_only, 0, false) {
                score += LEAF_SEGMENT + m.score
                    - leaf.text.len().saturating_sub(leaf_query.len()) as i64;
            }
        }
        Some(Ranked {
            index: item.index,
            score: RANK_STRUCTURED * RANK_UNIT + score,
            start: first_start.unwrap_or(0) as i64,
        })
    }

    fn max_fzf_score(query: &[u8]) -> i64 {
        query.len() as i64 * FZF_MAX_SCORE_PER_QUERY_CHAR
    }

    fn max_structured_score(query: &[u8]) -> i64 {
        RANK_STRUCTURED * RANK_UNIT
            + 2 * max_fzf_score(query)
            + STRUCTURED_QUERY_SEGMENT_MAX_COUNT as i64 * CONSECUTIVE_SEGMENT
            + LEAF_SEGMENT
    }

    fn ranked_above(matches: &[Ranked], limit: usize, score: i64) -> bool {
        limit > 0 && matches.get(limit - 1).is_some_and(|m| m.score > score)
    }

    fn rank_with_plain(
        items: &[Item<'_>],
        query: &[u8],
        limit: usize,
        higher: Vec<Ranked>,
    ) -> Vec<Ranked> {
        let case_sensitive = has_upper(query);
        let mut candidates: Vec<(i64, usize)> = items
            .iter()
            .enumerate()
            .map(|(pos, item)| (relevance_bonus(comparable(query, item), query), pos))
            .collect();
        candidates.sort_by_key(|c| std::cmp::Reverse(c.0));
        let max_fzf = max_fzf_score(query);
        let mut top = merge(items, higher);
        top.truncate(limit);
        let mut group_start = 0;
        while group_start < candidates.len() {
            let bonus = candidates[group_start].0;
            if ranked_above(&top, limit, bonus + max_fzf) {
                break;
            }
            let mut group_end = group_start + 1;
            while group_end < candidates.len() && candidates[group_end].0 == bonus {
                group_end += 1;
            }
            let mut group: Vec<Ranked> = candidates[group_start..group_end]
                .iter()
                .filter_map(|&(_, pos)| {
                    let item = &items[pos];
                    if query.len() > item.path.len() {
                        return None;
                    }
                    let result = fuzzy_v2(case_sensitive, item.path, query, None)?;
                    Some(Ranked {
                        index: pos,
                        score: RANK_PLAIN * RANK_UNIT + result.score as i64 + bonus,
                        start: result.start as i64,
                    })
                })
                .collect();
            group.extend(top);
            top = merge(items, group);
            top.truncate(limit);
            group_start = group_end;
        }
        top
    }

    fn rank_path_query(items: &[Item<'_>], query: &[u8], limit: usize) -> Vec<Ranked> {
        let only_separators = !query.is_empty() && query.iter().all(|&c| c == b'/');
        if only_separators {
            return Vec::new();
        }
        let indexed = |f: fn(&Item<'_>, &[u8]) -> Option<Ranked>| -> Vec<Ranked> {
            items
                .iter()
                .enumerate()
                .filter_map(|(pos, item)| f(item, query).map(|r| Ranked { index: pos, ..r }))
                .collect()
        };
        if query.contains(&b'/') {
            let exact = indexed(exact_directory_prefix_match);
            if !exact.is_empty() && query.ends_with(b"/") {
                return merge(items, exact);
            }
            if !exact.is_empty() {
                let ranked = merge(items, exact.clone());
                if ranked_above(&ranked, limit, max_structured_score(query)) {
                    return ranked;
                }
                let mut all = exact;
                all.extend(indexed(structured_match));
                return merge(items, all);
            }
            let structured = indexed(structured_match);
            return rank_with_plain(items, query, limit, structured);
        }
        let directory = indexed(directory_segment_prefix_match);
        rank_with_plain(items, query, limit, directory)
    }

    fn may_contain_needle(needle: &[u8], path: &[u8]) -> bool {
        let mut ni = 0;
        for &c in path {
            if ni >= needle.len() {
                break;
            }
            if c > 0x7f {
                return true;
            }
            if c.to_ascii_lowercase() == needle[ni] {
                ni += 1;
            }
        }
        ni == needle.len()
    }

    /// How `fuzzyMatchPaths` prepares a query: `\` to `/`, lowercased
    /// unless it has an uppercase letter. `None` when it is not ASCII.
    pub fn normalize_query(query: &str) -> Option<Vec<u8>> {
        if !query.is_ascii() {
            return None;
        }
        let path_query: Vec<u8> = query
            .bytes()
            .map(|c| if c == b'\\' { b'/' } else { c })
            .collect();
        Some(if has_upper(&path_query) {
            path_query
        } else {
            lowercase(&path_query)
        })
    }

    pub enum Candidates {
        /// The query is not ASCII: run the JS ranking on every item.
        Unsupported,
        /// Item indexes (ascending) to hand to the JS ranking.
        Items(Vec<usize>),
    }

    /// Indexes of the items `fuzzyMatchPaths(items, query, limit)` can
    /// return: the best `limit` ASCII paths in bb's order, plus every
    /// non-ASCII path that passes bb's candidate prefilter.
    pub fn path_candidates<'a>(
        paths: impl Iterator<Item = &'a str>,
        query: &str,
        limit: usize,
    ) -> Candidates {
        if query.is_empty() {
            return Candidates::Unsupported;
        }
        if limit == 0 {
            return Candidates::Items(Vec::new());
        }
        let Some(query) = normalize_query(query) else {
            return Candidates::Unsupported;
        };
        if query.len() > QUERY_MAX_LENGTH {
            return Candidates::Items(Vec::new());
        }
        let needle: Vec<u8> = query
            .iter()
            .filter(|&&c| c != b'/')
            .map(u8::to_ascii_lowercase)
            .collect();
        let mut owned: Vec<(usize, Vec<u8>)> = Vec::new();
        let mut borrowed: Vec<(usize, &[u8])> = Vec::new();
        let mut extra = Vec::new();
        for (index, path) in paths.enumerate() {
            let bytes = path.as_bytes();
            if !path.is_ascii() {
                extra.push(index);
                continue;
            }
            if !needle.is_empty() && !may_contain_needle(&needle, bytes) {
                continue;
            }
            if bytes.contains(&b'\\') {
                owned.push((
                    index,
                    bytes
                        .iter()
                        .map(|&c| if c == b'\\' { b'/' } else { c })
                        .collect(),
                ));
            } else {
                borrowed.push((index, bytes));
            }
        }
        let mut sources: Vec<(usize, &[u8])> = borrowed;
        sources.extend(owned.iter().map(|(i, p)| (*i, p.as_slice())));
        sources.sort_by_key(|(i, _)| *i);
        let lowered: Vec<Vec<u8>> = sources.iter().map(|(_, p)| lowercase(p)).collect();
        let items: Vec<Item<'_>> = sources
            .iter()
            .zip(lowered.iter())
            .enumerate()
            .map(|(pos, ((_, path), lower))| Item {
                index: pos,
                path,
                lower,
            })
            .collect();
        let ranked = rank_path_query(&items, &query, limit);
        let mut out: Vec<usize> = ranked
            .iter()
            .take(limit)
            .map(|r| sources[r.index].0)
            .collect();
        out.extend(extra);
        out.sort_unstable();
        out.dedup();
        Candidates::Items(out)
    }

    /// Full ranking for tests: `(item index, score, start)` best first.
    pub fn rank_paths(paths: &[&str], query: &str, limit: usize) -> Option<Vec<(usize, i64, i64)>> {
        let query = normalize_query(query)?;
        let lowered: Vec<Vec<u8>> = paths.iter().map(|p| lowercase(p.as_bytes())).collect();
        let items: Vec<Item<'_>> = paths
            .iter()
            .zip(lowered.iter())
            .enumerate()
            .map(|(index, (path, lower))| Item {
                index,
                path: path.as_bytes(),
                lower,
            })
            .collect();
        Some(
            rank_path_query(&items, &query, limit)
                .into_iter()
                .take(limit)
                .map(|r| (r.index, r.score, r.start))
                .collect(),
        )
    }
}

/// The host daemon's workspace path walk (`listPathsRecursively` in
/// `apps/host-daemon/src/command-handlers/file-list.ts`), same entries in
/// the same order: depth-first, each directory's entries sorted by the
/// bytes of their names (libuv's `scandir` order, which `fs.readdir`
/// returns), `.git` always skipped, `excludeNames` matched against the entry
/// name and its `/`-separated relative path, hidden names skipped unless
/// asked for, symlinks skipped, `ignoredPaths` (relative, from
/// `git ls-files --others --ignored --directory`) skipped without descending.
pub mod index {
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum EntryKind {
        File,
        Directory,
    }

    impl EntryKind {
        pub fn as_str(self) -> &'static str {
            match self {
                EntryKind::File => "file",
                EntryKind::Directory => "directory",
            }
        }
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct PathEntry {
        pub kind: EntryKind,
        pub path: String,
    }

    impl PathEntry {
        pub fn name(&self) -> &str {
            match self.path.rfind('/') {
                Some(i) => &self.path[i + 1..],
                None => &self.path,
            }
        }
    }

    #[derive(Debug, Clone, Default)]
    pub struct WalkOptions {
        pub include_hidden: bool,
        pub include_files: bool,
        pub include_directories: bool,
        pub exclude_names: HashSet<String>,
        pub ignored_paths: HashSet<String>,
        pub max_paths: Option<usize>,
    }

    /// A walk failure in Node's shape: `code` (`ENOENT`, ...) and a message
    /// like `ENOENT: no such file or directory, scandir '/x'`.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct WalkError {
        pub code: String,
        pub message: String,
    }

    fn errno_name(error: &std::io::Error) -> (&'static str, &'static str) {
        use std::io::ErrorKind;
        match error.kind() {
            ErrorKind::NotFound => ("ENOENT", "no such file or directory"),
            ErrorKind::PermissionDenied => ("EACCES", "permission denied"),
            ErrorKind::NotADirectory => ("ENOTDIR", "not a directory"),
            ErrorKind::InvalidFilename => ("ENAMETOOLONG", "name too long"),
            _ => ("EIO", "i/o error"),
        }
    }

    fn walk_error(error: &std::io::Error, dir: &Path) -> WalkError {
        let (code, text) = errno_name(error);
        WalkError {
            code: code.to_string(),
            message: format!("{code}: {text}, scandir '{}'", dir.display()),
        }
    }

    struct Walker<'a> {
        options: &'a WalkOptions,
        max: usize,
        results: Vec<PathEntry>,
        cancelled: Option<&'a AtomicBool>,
    }

    impl Walker<'_> {
        fn walk(&mut self, dir: &Path, prefix: &str) -> Result<(), WalkError> {
            if self.results.len() >= self.max {
                return Ok(());
            }
            if self.cancelled.is_some_and(|c| c.load(Ordering::Relaxed)) {
                return Err(WalkError {
                    code: "ECANCELED".to_string(),
                    message: "path walk was cancelled".to_string(),
                });
            }
            for child in read_children(dir, prefix, self.options)? {
                if self.results.len() >= self.max {
                    return Ok(());
                }
                if child.is_dir {
                    if self.options.include_directories {
                        self.results.push(PathEntry {
                            kind: EntryKind::Directory,
                            path: child.relative.clone(),
                        });
                    }
                    let name = child.relative.rsplit('/').next().unwrap_or(&child.relative);
                    self.walk(&dir.join(name), &child.relative)?;
                } else if self.options.include_files {
                    self.results.push(PathEntry {
                        kind: EntryKind::File,
                        path: child.relative,
                    });
                }
            }
            Ok(())
        }
    }

    pub fn walk_paths(
        root: &Path,
        options: &WalkOptions,
        cancelled: Option<&AtomicBool>,
    ) -> Result<Vec<PathEntry>, WalkError> {
        if options.max_paths.is_none() {
            let threads = std::thread::available_parallelism()
                .map(|n| n.get().min(8))
                .unwrap_or(1);
            if threads > 1 {
                return walk_paths_parallel(root, options, threads);
            }
        }
        let mut walker = Walker {
            options,
            max: options.max_paths.unwrap_or(usize::MAX),
            results: Vec::new(),
            cancelled,
        };
        walker.walk(root, "")?;
        Ok(walker.results)
    }

    struct Child {
        relative: String,
        is_dir: bool,
    }

    /// The children of `dir` that the walk keeps, in walk order.
    fn read_children(
        dir: &Path,
        prefix: &str,
        options: &WalkOptions,
    ) -> Result<Vec<Child>, WalkError> {
        let mut entries: Vec<(Vec<u8>, String, std::fs::FileType)> = Vec::new();
        for entry in std::fs::read_dir(dir).map_err(|e| walk_error(&e, dir))? {
            let entry = entry.map_err(|e| walk_error(&e, dir))?;
            let file_type = entry.file_type().map_err(|e| walk_error(&e, dir))?;
            let os_name = entry.file_name();
            let bytes = os_name.as_encoded_bytes().to_vec();
            let name = os_name.to_string_lossy().into_owned();
            entries.push((bytes, name, file_type));
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        let mut children = Vec::with_capacity(entries.len());
        for (_, name, file_type) in entries {
            if name == ".git" || options.exclude_names.contains(&name) {
                continue;
            }
            if !options.include_hidden && name.starts_with('.') {
                continue;
            }
            if file_type.is_symlink() {
                continue;
            }
            let relative = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            if options.exclude_names.contains(&relative)
                || options.ignored_paths.contains(&relative)
            {
                continue;
            }
            children.push(Child {
                relative,
                is_dir: file_type.is_dir(),
            });
        }
        Ok(children)
    }

    struct Shared {
        queue: Vec<String>,
        pending: usize,
        failed: Option<WalkError>,
        tree: std::collections::HashMap<String, Vec<Child>>,
    }

    /// The full walk with every directory read on a pool of threads, then
    /// assembled in the sequential walk's order.
    fn walk_paths_parallel(
        root: &Path,
        options: &WalkOptions,
        threads: usize,
    ) -> Result<Vec<PathEntry>, WalkError> {
        use std::sync::{Condvar, Mutex};
        let shared = Mutex::new(Shared {
            queue: vec![String::new()],
            pending: 1,
            failed: None,
            tree: std::collections::HashMap::new(),
        });
        let ready = Condvar::new();
        std::thread::scope(|scope| {
            for _ in 0..threads {
                scope.spawn(|| {
                    loop {
                        let relative = {
                            let mut state = shared.lock().unwrap();
                            loop {
                                if state.pending == 0 || state.failed.is_some() {
                                    return;
                                }
                                if let Some(next) = state.queue.pop() {
                                    break next;
                                }
                                state = ready.wait(state).unwrap();
                            }
                        };
                        let dir = if relative.is_empty() {
                            root.to_path_buf()
                        } else {
                            root.join(&relative)
                        };
                        let result = read_children(&dir, &relative, options);
                        let mut state = shared.lock().unwrap();
                        match result {
                            Ok(children) => {
                                for child in children.iter().filter(|c| c.is_dir) {
                                    state.queue.push(child.relative.clone());
                                    state.pending += 1;
                                }
                                state.tree.insert(relative, children);
                            }
                            Err(error) => {
                                if state.failed.is_none() {
                                    state.failed = Some(error);
                                }
                            }
                        }
                        state.pending -= 1;
                        ready.notify_all();
                    }
                });
            }
        });
        let mut state = shared.into_inner().unwrap();
        if let Some(error) = state.failed.take() {
            return Err(error);
        }
        let mut results = Vec::new();
        assemble(&mut state.tree, "", options, &mut results);
        Ok(results)
    }

    fn assemble(
        tree: &mut std::collections::HashMap<String, Vec<Child>>,
        relative: &str,
        options: &WalkOptions,
        results: &mut Vec<PathEntry>,
    ) {
        let Some(children) = tree.remove(relative) else {
            return;
        };
        for child in children {
            if child.is_dir {
                if options.include_directories {
                    results.push(PathEntry {
                        kind: EntryKind::Directory,
                        path: child.relative.clone(),
                    });
                }
                assemble(tree, &child.relative, options, results);
            } else if options.include_files {
                results.push(PathEntry {
                    kind: EntryKind::File,
                    path: child.relative,
                });
            }
        }
    }

    /// Whether a change at `relative` (`/`-separated, below the walk root)
    /// can change a walk with `options`. Changes inside skipped trees
    /// (`.git`, excluded names, hidden names when hidden entries are
    /// skipped, git-ignored paths) cannot; a `.gitignore` always can.
    pub fn affects_walk(relative: &str, options: &WalkOptions) -> bool {
        if relative.is_empty() {
            return true;
        }
        let segments: Vec<&str> = relative.split('/').collect();
        if segments.last() == Some(&".gitignore") && !segments.contains(&".git") {
            return true;
        }
        let mut prefix = String::new();
        for segment in segments {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(segment);
            if segment == ".git"
                || options.exclude_names.contains(segment)
                || options.exclude_names.contains(&prefix)
                || (!options.include_hidden && segment.starts_with('.'))
                || options.ignored_paths.contains(&prefix)
            {
                return false;
            }
        }
        true
    }

    /// A walk result kept in memory, with an optional file watcher that
    /// marks it stale when something that can change the walk changes.
    pub struct PathIndex {
        pub root: PathBuf,
        pub entries: Vec<PathEntry>,
        pub stale: Arc<AtomicBool>,
    }

    #[cfg(target_os = "macos")]
    pub fn watch_for_changes(
        root: &Path,
        options: &WalkOptions,
        stale: Arc<AtomicBool>,
    ) -> Option<notify::RecommendedWatcher> {
        use notify::{EventKind, RecursiveMode, Watcher};
        let watched_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        let options = options.clone();
        let handler = move |event: notify::Result<notify::Event>| {
            if stale.load(Ordering::Relaxed) {
                return;
            }
            let Ok(event) = event else {
                stale.store(true, Ordering::Relaxed);
                return;
            };
            if event.need_rescan() {
                stale.store(true, Ordering::Relaxed);
                return;
            }
            if matches!(event.kind, EventKind::Access(_)) {
                return;
            }
            for path in &event.paths {
                let relevant = match path.strip_prefix(&watched_root) {
                    Ok(relative) if relative.as_os_str().is_empty() => !watched_root.is_dir(),
                    Ok(relative) => {
                        let relative = relative.to_string_lossy();
                        affects_walk(&relative, &options)
                    }
                    Err(_) => true,
                };
                if relevant {
                    stale.store(true, Ordering::Relaxed);
                    return;
                }
            }
        };
        let mut watcher = notify::recommended_watcher(handler).ok()?;
        watcher.watch(root, RecursiveMode::Recursive).ok()?;
        Some(watcher)
    }

    #[cfg(not(target_os = "macos"))]
    pub fn watch_for_changes(
        _root: &Path,
        _options: &WalkOptions,
        _stale: Arc<AtomicBool>,
    ) -> Option<notify::RecommendedWatcher> {
        None
    }
}

/// Content search over a [`index::PathIndex`]: the same files quick open
/// lists (bb's walk rules and git-ignored paths), searched on a thread
/// pool. Results are the first `limit` matches in walk order, so they do
/// not depend on thread timing. Binary files (a NUL byte) and files over
/// `max_file_bytes` are skipped; lines are cut at `MAX_LINE_BYTES`.
pub mod search {
    use super::ContentHit;
    use super::index::{EntryKind, PathEntry};
    use grep_regex::RegexMatcherBuilder;
    use grep_searcher::{BinaryDetection, SearcherBuilder, sinks};
    use std::path::Path;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    pub const MAX_LINE_BYTES: usize = 2_000;

    #[derive(Debug, Clone)]
    pub struct ContentSearchOptions {
        pub case_insensitive: bool,
        pub regex: bool,
        pub limit: usize,
        pub max_file_bytes: u64,
    }

    fn escape(literal: &str) -> String {
        let mut out = String::with_capacity(literal.len());
        for c in literal.chars() {
            if "\\.+*?()|[]{}^$#&-~".contains(c) {
                out.push('\\');
            }
            out.push(c);
        }
        out
    }

    fn cut_line(line: &str) -> String {
        let line = line.trim_end_matches(['\n', '\r']);
        if line.len() <= MAX_LINE_BYTES {
            return line.to_string();
        }
        let mut end = MAX_LINE_BYTES;
        while !line.is_char_boundary(end) {
            end -= 1;
        }
        line[..end].to_string()
    }

    pub fn search_entries(
        root: &Path,
        entries: &[PathEntry],
        pattern: &str,
        options: &ContentSearchOptions,
    ) -> Result<Vec<ContentHit>, String> {
        let source = if options.regex {
            pattern.to_string()
        } else {
            escape(pattern)
        };
        let matcher = RegexMatcherBuilder::new()
            .case_insensitive(options.case_insensitive)
            .line_terminator(Some(b'\n'))
            .build(&source)
            .map_err(|e| e.to_string())?;
        let files: Vec<&PathEntry> = entries
            .iter()
            .filter(|e| e.kind == EntryKind::File)
            .collect();
        if options.limit == 0 || files.is_empty() {
            return Ok(Vec::new());
        }
        let next = AtomicUsize::new(0);
        let found = AtomicUsize::new(0);
        let results: Mutex<Vec<(usize, Vec<ContentHit>)>> = Mutex::new(Vec::new());
        let threads = std::thread::available_parallelism()
            .map(|n| n.get().min(8))
            .unwrap_or(1);
        std::thread::scope(|scope| {
            for _ in 0..threads {
                scope.spawn(|| {
                    let mut searcher = SearcherBuilder::new()
                        .line_number(true)
                        .binary_detection(BinaryDetection::quit(0))
                        .build();
                    loop {
                        if found.load(Ordering::Acquire) >= options.limit {
                            return;
                        }
                        let index = next.fetch_add(1, Ordering::AcqRel);
                        let Some(entry) = files.get(index) else {
                            return;
                        };
                        let path = root.join(&entry.path);
                        let too_big = std::fs::metadata(&path)
                            .map(|m| !m.is_file() || m.len() > options.max_file_bytes)
                            .unwrap_or(true);
                        let mut hits = Vec::new();
                        if !too_big {
                            let _ = searcher.search_path(
                                &matcher,
                                &path,
                                sinks::Lossy(|line_number, line| {
                                    hits.push(ContentHit {
                                        path: entry.path.clone(),
                                        line_number,
                                        line: cut_line(line),
                                    });
                                    Ok(hits.len() < options.limit)
                                }),
                            );
                        }
                        let count = hits.len();
                        results.lock().unwrap().push((index, hits));
                        found.fetch_add(count, Ordering::AcqRel);
                    }
                });
            }
        });
        let mut results = results.into_inner().unwrap();
        results.sort_by_key(|(index, _)| *index);
        let mut out: Vec<ContentHit> = results.into_iter().flat_map(|(_, hits)| hits).collect();
        out.truncate(options.limit);
        Ok(out)
    }
}

#[cfg(feature = "napi-bindings")]
mod bindings {
    use napi::bindgen_prelude::*;
    use napi_derive::napi;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[napi(object)]
    pub struct ListPathsOptions {
        pub limit: Option<u32>,
        pub include_hidden: Option<bool>,
        pub respect_gitignore: Option<bool>,
    }

    #[napi(object)]
    pub struct FuzzyMatch {
        pub index: u32,
        pub score: u32,
        pub positions: Vec<u32>,
    }

    #[napi(object)]
    pub struct SearchContentOptions {
        pub limit: Option<u32>,
        pub case_insensitive: Option<bool>,
        pub include_hidden: Option<bool>,
    }

    #[napi(object)]
    pub struct ContentMatch {
        pub path: String,
        pub line_number: u32,
        pub line: String,
    }

    #[napi]
    pub fn files_list_paths(root: String, options: Option<ListPathsOptions>) -> Vec<String> {
        let options = options
            .map(|o| super::ListOptions {
                limit: o.limit.map(|l| l as usize),
                include_hidden: o.include_hidden.unwrap_or(false),
                respect_gitignore: o.respect_gitignore.unwrap_or(true),
            })
            .unwrap_or(super::ListOptions {
                respect_gitignore: true,
                ..Default::default()
            });
        super::list_paths(Path::new(&root), &options)
    }

    #[napi]
    pub fn files_fuzzy_match(
        query: String,
        candidates: Vec<String>,
        limit: u32,
    ) -> Vec<FuzzyMatch> {
        super::fuzzy_match(&query, &candidates, limit as usize)
            .into_iter()
            .map(|h| FuzzyMatch {
                index: h.index as u32,
                score: h.score,
                positions: h.positions,
            })
            .collect()
    }

    pub struct SearchTask {
        root: PathBuf,
        pattern: String,
        options: super::SearchOptions,
    }

    impl Task for SearchTask {
        type Output = Vec<super::ContentHit>;
        type JsValue = Vec<ContentMatch>;

        fn compute(&mut self) -> Result<Self::Output> {
            super::search_content(&self.root, &self.pattern, &self.options)
                .map_err(Error::from_reason)
        }

        fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
            Ok(output
                .into_iter()
                .map(|h| ContentMatch {
                    path: h.path,
                    line_number: h.line_number.min(u32::MAX as u64) as u32,
                    line: h.line,
                })
                .collect())
        }
    }

    #[napi(ts_return_type = "Promise<ContentMatch[]>")]
    pub fn files_search_content(
        root: String,
        pattern: String,
        options: Option<SearchContentOptions>,
    ) -> AsyncTask<SearchTask> {
        let options = options
            .map(|o| super::SearchOptions {
                limit: o.limit.map(|l| l as usize),
                case_insensitive: o.case_insensitive.unwrap_or(false),
                include_hidden: o.include_hidden.unwrap_or(false),
            })
            .unwrap_or_default();
        AsyncTask::new(SearchTask {
            root: PathBuf::from(root),
            pattern,
            options,
        })
    }

    #[napi(object)]
    pub struct FilesWalkOptions {
        pub include_hidden: bool,
        pub include_files: bool,
        pub include_directories: bool,
        pub exclude_names: Vec<String>,
        pub ignored_paths: Vec<String>,
        pub max_paths: Option<u32>,
        pub watch: Option<bool>,
    }

    #[napi(object)]
    pub struct FilesPathEntry {
        pub kind: String,
        pub path: String,
        pub name: String,
    }

    fn to_entry(entry: &super::index::PathEntry) -> FilesPathEntry {
        FilesPathEntry {
            kind: entry.kind.as_str().to_string(),
            name: entry.name().to_string(),
            path: entry.path.clone(),
        }
    }

    /// A workspace path walk held in Rust (`filesWalkPaths`), ranked with
    /// `candidates` without copying the paths into JS.
    #[napi]
    pub struct FilesPathList {
        index: Arc<super::index::PathIndex>,
        watcher: Option<notify::RecommendedWatcher>,
    }

    #[napi]
    impl FilesPathList {
        #[napi(getter)]
        pub fn length(&self) -> u32 {
            self.index.entries.len() as u32
        }

        /// True once a watched change may have changed the walk.
        #[napi(getter)]
        pub fn stale(&self) -> bool {
            self.index.stale.load(Ordering::Relaxed)
        }

        #[napi(getter)]
        pub fn watching(&self) -> bool {
            self.watcher.is_some()
        }

        #[napi]
        pub fn slice(&self, start: u32, end: u32) -> Vec<FilesPathEntry> {
            let entries = &self.index.entries;
            let end = (end as usize).min(entries.len());
            let start = (start as usize).min(end);
            entries[start..end].iter().map(to_entry).collect()
        }

        #[napi]
        pub fn pick(&self, indices: Vec<u32>) -> Vec<FilesPathEntry> {
            indices
                .into_iter()
                .filter_map(|i| self.index.entries.get(i as usize))
                .map(to_entry)
                .collect()
        }

        /// Indexes `@bb/fuzzy-match` `fuzzyMatchPaths(entries, query, limit)`
        /// can return (see `rank::path_candidates`), or `null` when the
        /// query needs the JS ranking over every entry.
        #[napi(ts_return_type = "Promise<number[] | null>")]
        pub fn candidates(&self, query: String, limit: u32) -> AsyncTask<CandidatesTask> {
            AsyncTask::new(CandidatesTask {
                index: self.index.clone(),
                query,
                limit: limit as usize,
            })
        }

        /// Search the listed files' contents: the first `limit` matching
        /// lines in walk order (see `search::search_entries`).
        #[napi(ts_return_type = "Promise<ContentMatch[]>")]
        pub fn search_content(
            &self,
            pattern: String,
            options: FilesContentSearchOptions,
        ) -> AsyncTask<IndexSearchTask> {
            AsyncTask::new(IndexSearchTask {
                index: self.index.clone(),
                pattern,
                options: super::search::ContentSearchOptions {
                    case_insensitive: options.case_insensitive.unwrap_or(false),
                    regex: options.regex.unwrap_or(false),
                    limit: options.limit.unwrap_or(1_000) as usize,
                    max_file_bytes: options.max_file_bytes.map_or(10 << 20, |b| b as u64),
                },
            })
        }

        /// Stop the watcher. The entries stay readable.
        #[napi]
        pub fn close(&mut self) {
            self.index.stale.store(true, Ordering::Relaxed);
            if let Some(watcher) = self.watcher.take() {
                std::thread::spawn(move || drop(watcher));
            }
        }
    }

    #[napi(object)]
    pub struct FilesContentSearchOptions {
        pub case_insensitive: Option<bool>,
        pub regex: Option<bool>,
        pub limit: Option<u32>,
        pub max_file_bytes: Option<f64>,
    }

    pub struct IndexSearchTask {
        index: Arc<super::index::PathIndex>,
        pattern: String,
        options: super::search::ContentSearchOptions,
    }

    impl Task for IndexSearchTask {
        type Output = Vec<super::ContentHit>;
        type JsValue = Vec<ContentMatch>;

        fn compute(&mut self) -> Result<Self::Output> {
            super::search::search_entries(
                &self.index.root,
                &self.index.entries,
                &self.pattern,
                &self.options,
            )
            .map_err(Error::from_reason)
        }

        fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
            Ok(output
                .into_iter()
                .map(|h| ContentMatch {
                    path: h.path,
                    line_number: h.line_number.min(u32::MAX as u64) as u32,
                    line: h.line,
                })
                .collect())
        }
    }

    pub struct CandidatesTask {
        index: Arc<super::index::PathIndex>,
        query: String,
        limit: usize,
    }

    impl Task for CandidatesTask {
        type Output = Option<Vec<u32>>;
        type JsValue = Option<Vec<u32>>;

        fn compute(&mut self) -> Result<Self::Output> {
            let index = self.index.clone();
            let query = self.query.clone();
            let limit = self.limit;
            let ranked = std::panic::catch_unwind(move || {
                super::rank::path_candidates(
                    index.entries.iter().map(|e| e.path.as_str()),
                    &query,
                    limit,
                )
            });
            Ok(match ranked {
                Ok(super::rank::Candidates::Items(items)) => {
                    Some(items.into_iter().map(|i| i as u32).collect())
                }
                _ => None,
            })
        }

        fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
            Ok(output)
        }
    }

    pub struct WalkTask {
        root: PathBuf,
        options: super::index::WalkOptions,
        watch: bool,
    }

    impl Task for WalkTask {
        type Output = (super::index::PathIndex, Option<notify::RecommendedWatcher>);
        type JsValue = FilesPathList;

        fn compute(&mut self) -> Result<Self::Output> {
            let stale = Arc::new(AtomicBool::new(false));
            let watcher = if self.watch {
                super::index::watch_for_changes(&self.root, &self.options, stale.clone())
            } else {
                None
            };
            let entries = super::index::walk_paths(&self.root, &self.options, None)
                .map_err(|e| Error::from_reason(e.message))?;
            Ok((
                super::index::PathIndex {
                    root: self.root.clone(),
                    entries,
                    stale,
                },
                watcher,
            ))
        }

        fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
            Ok(FilesPathList {
                index: Arc::new(output.0),
                watcher: output.1,
            })
        }
    }

    /// bb's workspace path walk off the JS thread. Rejects with Node's
    /// `CODE: message, scandir 'dir'` message on a read error.
    #[napi(ts_return_type = "Promise<FilesPathList>")]
    pub fn files_walk_paths(root: String, options: FilesWalkOptions) -> AsyncTask<WalkTask> {
        AsyncTask::new(WalkTask {
            root: PathBuf::from(root),
            watch: options.watch.unwrap_or(false),
            options: super::index::WalkOptions {
                include_hidden: options.include_hidden,
                include_files: options.include_files,
                include_directories: options.include_directories,
                exclude_names: options.exclude_names.into_iter().collect(),
                ignored_paths: options.ignored_paths.into_iter().collect(),
                max_paths: options.max_paths.map(|m| m as usize),
            },
        })
    }

    /// Candidate indexes for `fuzzyMatchPaths(paths, query, limit)` over a
    /// list passed from JS; `null` when the JS ranking must see every path.
    #[napi(ts_return_type = "Promise<number[] | null>")]
    pub fn files_path_candidates(
        paths: Vec<String>,
        query: String,
        limit: u32,
    ) -> AsyncTask<CandidatesTask> {
        AsyncTask::new(CandidatesTask {
            index: Arc::new(super::index::PathIndex {
                root: PathBuf::new(),
                entries: paths
                    .into_iter()
                    .map(|path| super::index::PathEntry {
                        kind: super::index::EntryKind::File,
                        path,
                    })
                    .collect(),
                stale: Arc::new(AtomicBool::new(false)),
            }),
            query,
            limit: limit as usize,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn fixture() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("src/components")).unwrap();
        fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::write(root.join(".gitignore"), "node_modules/\n").unwrap();
        fs::write(
            root.join("src/main.rs"),
            "fn main() {\n    println!(\"hello\");\n}\n",
        )
        .unwrap();
        fs::write(
            root.join("src/components/Button.tsx"),
            "export const Button = 1;\nHELLO\n",
        )
        .unwrap();
        fs::write(root.join("node_modules/pkg/index.js"), "hello\n").unwrap();
        fs::write(root.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        dir
    }

    #[test]
    fn lists_paths_respecting_gitignore() {
        let dir = fixture();
        let mut paths = list_paths(
            dir.path(),
            &ListOptions {
                respect_gitignore: true,
                ..Default::default()
            },
        );
        paths.sort();
        assert_eq!(paths, vec!["src/components/Button.tsx", "src/main.rs"]);
        let limited = list_paths(
            dir.path(),
            &ListOptions {
                limit: Some(1),
                respect_gitignore: true,
                ..Default::default()
            },
        );
        assert_eq!(limited.len(), 1);
    }

    #[test]
    fn fuzzy_ranks_and_reports_positions() {
        let candidates: Vec<String> = ["src/main.rs", "src/components/Button.tsx", "README.md"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let hits = fuzzy_match("btn", &candidates, 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].index, 1);
        assert_eq!(hits[0].positions.len(), 3);
        let all = fuzzy_match("", &candidates, 2);
        assert_eq!(all.iter().map(|h| h.index).collect::<Vec<_>>(), vec![0, 1]);
        assert!(fuzzy_match("x", &candidates, 0).is_empty());
    }

    #[test]
    fn searches_content() {
        let dir = fixture();
        let hits = search_content(
            dir.path(),
            "hello",
            &SearchOptions {
                case_insensitive: true,
                ..Default::default()
            },
        )
        .unwrap();
        let mut found: Vec<(String, u64)> = hits
            .iter()
            .map(|h| (h.path.clone(), h.line_number))
            .collect();
        found.sort();
        assert_eq!(
            found,
            vec![
                ("src/components/Button.tsx".to_string(), 2),
                ("src/main.rs".to_string(), 2)
            ]
        );
        assert!(search_content(dir.path(), "(", &SearchOptions::default()).is_err());
    }

    type FzfCase = (&'static str, &'static str, Option<(i32, usize, Vec<usize>)>);

    #[test]
    fn fzf_scores_match_fzf_js() {
        let cases: [FzfCase; 6] = [
            (
                "src/components/Button.tsx",
                "btn",
                Some((57, 15, vec![15, 17, 20])),
            ),
            ("src/main.rs", "smr", Some((69, 0, vec![0, 4, 9]))),
            ("FooBarBaz", "fbb", Some((70, 0, vec![0, 3, 6]))),
            ("fooBarBaz", "FBB", None),
            ("a_b_c", "abc", Some((74, 0, vec![0, 2, 4]))),
            ("abcabc", "cab", Some((56, 2, vec![2, 3, 4]))),
        ];
        for (text, query, expected) in cases {
            let case_sensitive = query.bytes().any(|c| c.is_ascii_uppercase());
            let mut positions = Vec::new();
            let result = rank::fuzzy_v2(
                case_sensitive,
                text.as_bytes(),
                query.as_bytes(),
                Some(&mut positions),
            );
            positions.sort_unstable();
            assert_eq!(
                result.map(|r| (r.score, r.start, positions)),
                expected,
                "{text} / {query}"
            );
        }
        let long = format!(
            "{}Hello_World_Foo_Bar_Baz_Qux_Quux_Corge_Grault_Garply_Waldo_Fred",
            "x".repeat(3000)
        );
        let result = rank::fuzzy_v2(
            false,
            long.as_bytes(),
            b"helloworldfoobarbazquxquuxcorgegraultgarply",
            None,
        )
        .unwrap();
        assert_eq!((result.score, result.start, result.end), (1007, 3000, 3052));
    }

    #[test]
    fn path_candidates_follow_bb_tiers() {
        let paths = [
            "src/vs/base/common/strings.ts",
            "src/vs/base/browser/dom.ts",
            "docs/strings.md",
            "test/strings/fixture.txt",
            "naïve/strings.ts",
        ];
        let ranked = rank::rank_paths(&paths[..4], "strings", 10).unwrap();
        let order: Vec<usize> = ranked.iter().map(|r| r.0).collect();
        assert_eq!(order, vec![3, 2, 0]);
        let rank::Candidates::Items(items) =
            rank::path_candidates(paths.iter().copied(), "strings", 1)
        else {
            panic!("ascii query is supported");
        };
        assert_eq!(items, vec![3, 4]);
        assert!(matches!(
            rank::path_candidates(paths.iter().copied(), "naï", 5),
            rank::Candidates::Unsupported
        ));
        let rank::Candidates::Items(prefix) =
            rank::path_candidates(paths.iter().copied(), "src/vs/base/", 10)
        else {
            panic!("supported");
        };
        assert_eq!(prefix, vec![0, 1, 4]);
    }

    #[test]
    fn walk_matches_bb_rules_and_parallel_equals_sequential() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for file in [
            "b.txt",
            "C.txt",
            "a/z.ts",
            "a/A.ts",
            "_u/x",
            ".hidden/h.txt",
            "node_modules/p/i.js",
            ".claude/worktrees/w/f.ts",
            ".claude/keep.json",
            "ignored/deep/f.js",
            "keep/drop.log",
            "keep/kept.txt",
        ] {
            let path = root.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "x").unwrap();
        }
        fs::create_dir_all(root.join(".git")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("a"), root.join("link")).unwrap();
        let options = index::WalkOptions {
            include_hidden: true,
            include_files: true,
            include_directories: true,
            exclude_names: ["node_modules", ".claude/worktrees"]
                .map(String::from)
                .into_iter()
                .collect(),
            ignored_paths: ["ignored", "keep/drop.log"]
                .map(String::from)
                .into_iter()
                .collect(),
            max_paths: None,
        };
        let parallel = index::walk_paths(root, &options, None).unwrap();
        let paths: Vec<&str> = parallel.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(
            paths,
            vec![
                ".claude",
                ".claude/keep.json",
                ".hidden",
                ".hidden/h.txt",
                "C.txt",
                "_u",
                "_u/x",
                "a",
                "a/A.ts",
                "a/z.ts",
                "b.txt",
                "keep",
                "keep/kept.txt",
            ]
        );
        for max in [0, 1, 5, 13, 50] {
            let limited = index::walk_paths(
                root,
                &index::WalkOptions {
                    max_paths: Some(max),
                    ..options.clone()
                },
                None,
            )
            .unwrap();
            assert_eq!(limited, parallel[..max.min(parallel.len())].to_vec());
        }
        let error = index::walk_paths(&root.join("missing"), &options, None).unwrap_err();
        assert_eq!(error.code, "ENOENT");
        assert!(
            error
                .message
                .starts_with("ENOENT: no such file or directory, scandir '")
        );
    }

    #[test]
    fn only_relevant_changes_mark_a_walk_stale() {
        let options = index::WalkOptions {
            include_hidden: false,
            exclude_names: ["node_modules", ".claude/worktrees"]
                .map(String::from)
                .into_iter()
                .collect(),
            ignored_paths: ["dist"].map(String::from).into_iter().collect(),
            ..Default::default()
        };
        for (relative, expected) in [
            ("src/a.ts", true),
            ("", true),
            (".gitignore", true),
            ("sub/.gitignore", true),
            (".git/index", false),
            ("sub/.git/HEAD", false),
            ("node_modules/x/y.js", false),
            ("a/node_modules", false),
            (".claude/worktrees/w/f", false),
            (".hidden/x", false),
            ("dist", false),
            ("dist/bundle.js", false),
            ("distribution/x", true),
        ] {
            assert_eq!(
                index::affects_walk(relative, &options),
                expected,
                "{relative}"
            );
        }
    }

    #[test]
    fn index_content_search_is_ordered_and_limited() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut entries = Vec::new();
        for i in 0..30 {
            let name = format!("f{i:02}.txt");
            fs::write(root.join(&name), "needle\nother\nNeedle again\n").unwrap();
            entries.push(index::PathEntry {
                kind: index::EntryKind::File,
                path: name,
            });
        }
        fs::write(root.join("bin.dat"), b"needle\0\x01").unwrap();
        entries.insert(
            0,
            index::PathEntry {
                kind: index::EntryKind::File,
                path: "bin.dat".to_string(),
            },
        );
        let options = search::ContentSearchOptions {
            case_insensitive: true,
            regex: false,
            limit: 7,
            max_file_bytes: 1 << 20,
        };
        let hits = search::search_entries(root, &entries, "needle", &options).unwrap();
        let found: Vec<(String, u64)> = hits
            .iter()
            .map(|h| (h.path.clone(), h.line_number))
            .collect();
        assert_eq!(
            found,
            vec![
                ("f00.txt".to_string(), 1),
                ("f00.txt".to_string(), 3),
                ("f01.txt".to_string(), 1),
                ("f01.txt".to_string(), 3),
                ("f02.txt".to_string(), 1),
                ("f02.txt".to_string(), 3),
                ("f03.txt".to_string(), 1),
            ]
        );
        let literal = search::search_entries(
            root,
            &entries,
            "e.d",
            &search::ContentSearchOptions {
                limit: 10,
                ..options.clone()
            },
        )
        .unwrap();
        assert!(literal.is_empty());
    }
}
