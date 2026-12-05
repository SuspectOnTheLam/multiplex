//! Names: workspace folder names (cities), branch slugs, titles, plan slugs.

use std::collections::HashSet;

use rand::seq::SliceRandom;

use crate::cities::CITIES;

/// Longest branch slug (§2.3).
pub const MAX_SLUG_CHARS: usize = 40;
/// Most words in a branch slug (§2.3).
pub const MAX_SLUG_WORDS: usize = 5;
/// Longest plan file slug (§2.8).
pub const MAX_PLAN_SLUG_CHARS: usize = 50;
/// Longest derived workspace title.
pub const MAX_TITLE_CHARS: usize = 80;

const STOPWORDS: &[&str] = &[
    "a", "an", "the", "and", "or", "but", "to", "of", "for", "in", "on", "at", "by", "with",
    "from", "into", "onto", "about", "as", "is", "are", "was", "were", "be", "been", "it", "its",
    "this", "that", "these", "those", "please", "can", "could", "would", "should", "you", "your",
    "i", "me", "my", "we", "our", "us", "so", "then", "there", "here", "some", "any", "just",
    "also", "do", "does", "let", "lets", "let's", "hey", "hi", "kindly", "maybe", "will",
];

/// Picks a folder name: a city not in `taken`, drawn by rarity tier (see
/// [`crate::cities`]); when every city is taken, a city with `-v2`,
/// `-v3`... (§2.3).
pub fn pick_dir_name(taken: &HashSet<String>) -> String {
    let mut rng = rand::thread_rng();
    if let Some(c) = crate::cities::pick_free(taken, &mut rng) {
        return c.to_owned();
    }
    let mut free = CITIES.to_vec();
    free.shuffle(&mut rng);
    for n in 2.. {
        for c in &free {
            let candidate = format!("{c}-v{n}");
            if !taken.contains(&candidate) {
                return candidate;
            }
        }
    }
    unreachable!()
}

/// The branch slug of a task: up to 5 meaningful words, lowercase and
/// hyphenated, at most 40 characters. Empty when the text has no usable word.
pub fn branch_slug(text: &str) -> String {
    let lower = text.to_lowercase();
    let words: Vec<String> = lower
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '\'')
        .map(|w| w.trim_matches('\'').to_owned())
        .filter(|w| !w.is_empty())
        .filter(|w| !STOPWORDS.contains(&w.as_str()))
        .filter(|w| w.len() > 1 || w.chars().all(|c| c.is_ascii_digit()))
        .map(|w| w.replace('\'', ""))
        .filter(|w| !w.is_empty())
        .take(MAX_SLUG_WORDS)
        .collect();
    let mut slug = String::new();
    for w in words {
        let extra = if slug.is_empty() {
            w.len()
        } else {
            w.len() + 1
        };
        if slug.len() + extra > MAX_SLUG_CHARS {
            if slug.is_empty() {
                slug = w[..MAX_SLUG_CHARS].to_owned();
            }
            break;
        }
        if !slug.is_empty() {
            slug.push('-');
        }
        slug.push_str(&w);
    }
    slug.trim_matches('-').to_owned()
}

/// Adds `-2`, `-3`... to `base` until `is_taken` says no.
pub fn dedupe(base: &str, mut is_taken: impl FnMut(&str) -> bool) -> String {
    if !is_taken(base) {
        return base.to_owned();
    }
    for n in 2.. {
        let candidate = format!("{base}-{n}");
        if !is_taken(&candidate) {
            return candidate;
        }
    }
    unreachable!()
}

/// A display title for a task: its first non-blank line, at most 80 characters.
pub fn title_from_task(task: &str) -> Option<String> {
    let line = task.lines().map(str::trim).find(|l| !l.is_empty())?;
    Some(mx_proto::chat::truncate_chars(line, MAX_TITLE_CHARS))
}

/// Longest title a client may set explicitly (`workspace.create`,
/// `session.create`).
pub const MAX_EXPLICIT_TITLE_CHARS: usize = 200;

/// An explicit title as stored: whitespace runs (newlines included) become
/// one space, trimmed, at most [`MAX_EXPLICIT_TITLE_CHARS`]. `None` when blank.
pub fn clean_title(title: &str) -> Option<String> {
    let joined = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.is_empty() {
        return None;
    }
    Some(mx_proto::chat::truncate_chars(
        &joined,
        MAX_EXPLICIT_TITLE_CHARS,
    ))
}

/// "lisbon" → "Lisbon", "new-york" → "New York".
pub fn display_city(dir_name: &str) -> String {
    dir_name
        .split('-')
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The plan file slug (§2.8): from the plan's first markdown heading (else
/// its first line), lowercase and hyphenated, at most 50 characters.
pub fn plan_slug(plan: &str) -> String {
    let heading = plan
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with('#'))
        .map(|l| l.trim_start_matches('#').trim())
        .or_else(|| plan.lines().map(str::trim).find(|l| !l.is_empty()))
        .unwrap_or("plan");
    let mut slug = String::new();
    let mut dash = false;
    for c in heading.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            if dash && !slug.is_empty() {
                slug.push('-');
            }
            dash = false;
            slug.push(c);
        } else {
            dash = true;
        }
        if slug.len() >= MAX_PLAN_SLUG_CHARS {
            break;
        }
    }
    slug.truncate(MAX_PLAN_SLUG_CHARS);
    let slug = slug.trim_matches('-').to_owned();
    if slug.is_empty() {
        "plan".to_owned()
    } else {
        slug
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs() {
        assert_eq!(
            branch_slug("Fix the login redirect bug"),
            "fix-login-redirect-bug"
        );
        assert_eq!(
            branch_slug("Please add a dark mode toggle to the settings page and docs"),
            "add-dark-mode-toggle-settings"
        );
        assert_eq!(branch_slug("!!!"), "");
        assert_eq!(
            branch_slug("Don't crash on empty input"),
            "dont-crash-empty-input"
        );
        let long = branch_slug("internationalization localization accessibility performance");
        assert!(long.len() <= MAX_SLUG_CHARS, "{long}");
        assert_eq!(long, "internationalization-localization");
        let one = branch_slug(&"x".repeat(60));
        assert_eq!(one.len(), MAX_SLUG_CHARS);
        assert_eq!(branch_slug("Bump to v2 and 3"), "bump-v2-3");
    }

    #[test]
    fn dedupe_adds_numbers() {
        let taken = ["a", "a-2"];
        assert_eq!(dedupe("a", |s| taken.contains(&s)), "a-3");
        assert_eq!(dedupe("b", |s| taken.contains(&s)), "b");
    }

    #[test]
    fn dir_names() {
        let mut taken = HashSet::new();
        for _ in 0..CITIES.len() {
            let n = pick_dir_name(&taken);
            assert!(CITIES.contains(&n.as_str()));
            assert!(taken.insert(n));
        }
        let n = pick_dir_name(&taken);
        assert!(n.ends_with("-v2"), "{n}");
        assert!(!taken.contains(&n));
    }

    #[test]
    fn titles_and_plans() {
        assert_eq!(
            title_from_task("\n  Fix it \nmore").as_deref(),
            Some("Fix it")
        );
        assert_eq!(title_from_task("  \n"), None);
        assert_eq!(clean_title(" a\n\tb  c ").as_deref(), Some("a b c"));
        assert_eq!(clean_title(" \n "), None);
        let long = clean_title(&"x".repeat(100_000)).unwrap();
        assert!(long.chars().count() <= MAX_EXPLICIT_TITLE_CHARS);
        assert_eq!(display_city("new-york"), "New York");
        assert_eq!(plan_slug("# Add a feature!\n\n1. x"), "add-a-feature");
        assert_eq!(plan_slug("No heading here\nmore"), "no-heading-here");
        assert_eq!(plan_slug(""), "plan");
        assert!(plan_slug(&format!("# {}", "word ".repeat(30))).len() <= MAX_PLAN_SLUG_CHARS);
    }
}
