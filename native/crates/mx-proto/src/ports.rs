//! Workspace ports (§2.3):
//! `portBase = 55000 + 10 * ((number - 1 + fnv1a32(repoKey)) mod 1000)`.

/// First port of the range.
pub const PORT_RANGE_START: u16 = 55000;
/// Ports per workspace (`portBase..portBase+9`).
pub const PORTS_PER_WORKSPACE: u16 = 10;
/// Number of distinct port slots.
pub const PORT_SLOTS: u64 = 1000;

const FNV_OFFSET_BASIS: u32 = 0x811c_9dc5;
const FNV_PRIME: u32 = 0x0100_0193;

/// 32-bit FNV-1a over `bytes`.
pub fn fnv1a32(bytes: &[u8]) -> u32 {
    bytes.iter().fold(FNV_OFFSET_BASIS, |h, &b| {
        (h ^ b as u32).wrapping_mul(FNV_PRIME)
    })
}

/// The first of a workspace's 10 ports.
///
/// `number` is the per-repo workspace counter (1-based). `repo_key` is the
/// lowercased `owner/name` (see [`repo_key`]); it is lowercased here too, so
/// callers cannot get the case wrong. The hash is over its UTF-8 bytes.
pub fn port_base(number: u32, repo_key: &str) -> u16 {
    let hash = fnv1a32(repo_key.to_lowercase().as_bytes()) as i64;
    let slot = (number as i64 - 1 + hash).rem_euclid(PORT_SLOTS as i64) as u16;
    PORT_RANGE_START + PORTS_PER_WORKSPACE * slot
}

/// The repo key used for ports: the lowercased `owner/name` from the origin
/// URL, or the lowercased repo name when there is no (parsable) remote.
///
/// Understands `https://host/owner/name(.git)`, `ssh://user@host:port/owner/name`,
/// scp-style `git@host:owner/name.git` and local paths. Nested groups
/// (`group/sub/name`) use the last two segments.
pub fn repo_key(remote_url: Option<&str>, repo_name: &str) -> String {
    remote_url
        .and_then(owner_and_name)
        .unwrap_or_else(|| repo_name.trim().to_lowercase())
}

fn owner_and_name(url: &str) -> Option<String> {
    let url = url.trim();
    if url.is_empty() {
        return None;
    }
    // Strip query/fragment.
    let url = url.split(['?', '#']).next().unwrap_or(url);
    let path = if let Some((_, rest)) = url.split_once("://") {
        // scheme://[user@]host[:port]/path
        let (_, path) = rest.split_once('/')?;
        path
    } else if let Some((before, after)) = url.split_once(':') {
        // scp-like `[user@]host:path`, unless it looks like a local path.
        if before.contains('/') { url } else { after }
    } else {
        url
    };
    let segments: Vec<&str> = path.split(['/', '\\']).filter(|s| !s.is_empty()).collect();
    let mut name = *segments.last()?;
    name = name.strip_suffix(".git").unwrap_or(name);
    if name.is_empty() {
        return None;
    }
    let key = match segments.len() {
        0 => return None,
        1 => name.to_owned(),
        n => format!("{}/{}", segments[n - 2], name),
    };
    Some(key.to_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnv_reference_vectors() {
        // Published FNV-1a 32-bit test vectors.
        assert_eq!(fnv1a32(b""), 0x811c9dc5);
        assert_eq!(fnv1a32(b"a"), 0xe40c292c);
        assert_eq!(fnv1a32(b"foobar"), 0xbf9cf968);
    }

    #[test]
    fn port_formula() {
        let key = "wilson/multiplex";
        let h = fnv1a32(key.as_bytes()) as u64;
        for number in [1u32, 2, 7, 999, 1000, 1001, 12345] {
            let expected = 55000 + 10 * ((number as u64 - 1 + h) % 1000);
            assert_eq!(port_base(number, key) as u64, expected, "number {number}");
        }
        // Consecutive workspaces get consecutive slots, wrapping at 1000.
        assert_eq!(port_base(1001, key), port_base(1, key));
        let a = port_base(1, key);
        let b = port_base(2, key);
        assert!(b == a + 10 || (a == 64990 && b == 55000));
        // Case-insensitive.
        assert_eq!(port_base(3, "Wilson/MultiPlex"), port_base(3, key));
        // Always in range and aligned.
        for n in 0..3000 {
            let p = port_base(n, "x/y");
            assert!((55000..=64990).contains(&p));
            assert_eq!(p % 10, 0);
        }
    }

    #[test]
    fn port_known_values() {
        // fnv1a32("") = 2166136261 → 2166136261 mod 1000 = 261 for number 1.
        assert_eq!(port_base(1, ""), 55000 + 10 * 261);
        // fnv1a32("a") = 0xe40c292c = 3826002220 → slot 220 for number 1, 221 for 2.
        assert_eq!(port_base(1, "a"), 57200);
        assert_eq!(port_base(2, "a"), 57210);
        // number 0 wraps backwards instead of underflowing.
        assert_eq!(port_base(0, "a"), 57190);
    }

    #[test]
    fn repo_keys() {
        let cases = [
            ("https://github.com/Owner/Name.git", "owner/name"),
            ("https://github.com/owner/name", "owner/name"),
            ("https://github.com/owner/name/", "owner/name"),
            (
                "http://user:pass@git.example.com:8080/Team/Repo.git",
                "team/repo",
            ),
            ("git@github.com:Owner/Name.git", "owner/name"),
            ("github.com:owner/name", "owner/name"),
            ("ssh://git@github.com:22/owner/name.git", "owner/name"),
            ("git://example.com/group/sub/proj.git", "sub/proj"),
            ("/srv/git/Upstream/thing.git", "upstream/thing"),
            ("file:///srv/git/a/b.git", "a/b"),
            ("https://github.com/owner/name.git?x=1", "owner/name"),
        ];
        for (url, want) in cases {
            assert_eq!(repo_key(Some(url), "fallback"), want, "{url}");
        }
        assert_eq!(repo_key(None, "MyRepo"), "myrepo");
        assert_eq!(repo_key(Some(""), "MyRepo"), "myrepo");
        assert_eq!(repo_key(Some("https://host"), "MyRepo"), "myrepo");
        assert_eq!(repo_key(Some("git@host:solo.git"), "x"), "solo");
    }
}
