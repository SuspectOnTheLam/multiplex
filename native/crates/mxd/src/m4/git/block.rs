//! Managed blocks in PR bodies (protocols §6.4.2): text between two HTML
//! comment markers that Multiplex rewrites, leaving everything outside the
//! markers as the author wrote it.

use std::path::Path;

/// `body` with the block between `start` and `end` replaced by `content`
/// (appended after a blank line when the body has no block yet). A body
/// whose start marker has no end marker gets the block replaced from the
/// start marker to the end of the body.
pub fn upsert(body: &str, start: &str, end: &str, content: &str) -> String {
    let block = format!("{start}\n{}\n{end}", content.trim_end());
    if let Some(i) = body.find(start) {
        let after = &body[i + start.len()..];
        let rest = match after.find(end) {
            Some(j) => &after[j + end.len()..],
            None => "",
        };
        return format!("{}{block}{rest}", &body[..i]);
    }
    let head = body.trim_end();
    if head.is_empty() {
        block
    } else {
        format!("{head}\n\n{block}")
    }
}

/// The text between the markers, when the body has the block.
pub fn extract<'a>(body: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let i = body.find(start)?;
    let after = &body[i + start.len()..];
    let j = after.find(end)?;
    Some(after[..j].trim())
}

/// The body of PR `number` (gh).
pub fn pr_body(cwd: &Path, number: u64, gh: &mx_git::GhConfig) -> mx_git::Result<String> {
    mx_git::gh::pr_body(cwd, number, gh)
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: &str = "<!-- s -->";
    const E: &str = "<!-- /s -->";

    #[test]
    fn appends_then_replaces_keeping_user_text() {
        let b = upsert("", S, E, "one");
        assert_eq!(b, "<!-- s -->\none\n<!-- /s -->");
        let b = upsert("Fixes the thing.\n", S, E, "one");
        assert_eq!(b, "Fixes the thing.\n\n<!-- s -->\none\n<!-- /s -->");
        let edited = format!("Intro\n\n{}\n\nTrailer", upsert("", S, E, "old"));
        let b = upsert(&edited, S, E, "new");
        assert_eq!(b, "Intro\n\n<!-- s -->\nnew\n<!-- /s -->\n\nTrailer");
        assert_eq!(extract(&b, S, E), Some("new"));
        // Idempotent.
        assert_eq!(upsert(&b, S, E, "new"), b);
    }

    #[test]
    fn unterminated_block_is_replaced_to_the_end() {
        let b = upsert("Text\n<!-- s -->\nbroken", S, E, "x");
        assert_eq!(b, "Text\n<!-- s -->\nx\n<!-- /s -->");
        assert_eq!(extract("no block", S, E), None);
    }
}
