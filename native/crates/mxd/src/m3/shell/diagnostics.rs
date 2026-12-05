//! `daemon.diagnostics` (protocols §5.4.5): what the daemon sees of the
//! machine, for the Diagnostics page and bug reports. Every probe has a
//! timeout and none fails the whole report: a probe that can't run reports
//! why in its value.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mx_proto::m3::shell::{DiagnosticsItem, DiagnosticsResult, DiagnosticsSection};
use tokio::process::Command;

use crate::daemon::Daemon;

/// How long one command probe may take.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the login-shell timing probe may take.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(10);

/// Builds the report. With `redact`, the home folder becomes `~`, and the
/// user name, host name and e-mail addresses are replaced.
pub async fn collect(d: &Arc<Daemon>, redact: bool) -> DiagnosticsResult {
    let shell_env = d.shell_env().await;
    let login_path = shell_env.get("PATH").unwrap_or("").to_owned();
    let process_path = std::env::var("PATH").unwrap_or_default();
    let login_captured = shell_env.captured;
    let shell = std::env::var("SHELL")
        .ok()
        .filter(|s| s.starts_with('/'))
        .unwrap_or_else(|| "/bin/zsh".to_owned());

    let (login_timing, git, gh, gh_auth, sw, arch, sip, disk, agent) = tokio::join!(
        time_login_shell(&shell),
        probe(&login_path, "git", &["--version"]),
        probe(&login_path, "gh", &["--version"]),
        probe(&login_path, "gh", &["auth", "status"]),
        probe(&process_path, "/usr/bin/sw_vers", &["-productVersion"]),
        probe(&process_path, "/usr/bin/uname", &["-m"]),
        probe(&process_path, "/usr/bin/csrutil", &["status"]),
        disk_free(&d.paths.data_dir),
        crate::m2::agent::status(d, false),
    );
    let sidecar = d.sidecar.health(Duration::from_secs(2)).await;

    let mut sections = Vec::new();

    sections.push(section(
        "Multiplex",
        vec![
            item("multiplexd", crate::VERSION, None),
            item("Build", crate::BUILD_ID, None),
            item(
                "Data folder",
                &d.paths.data_dir.to_string_lossy(),
                Some(d.paths.data_dir.is_dir()),
            ),
            item(
                "Agent sidecar",
                if sidecar.ok { "running" } else { "not running" },
                Some(sidecar.ok),
            ),
            item(
                "Agent SDK",
                sidecar
                    .sdk_version
                    .as_deref()
                    .or(agent.sdk_version.as_deref())
                    .unwrap_or("unknown"),
                None,
            ),
        ],
    ));

    let mut shell_items = vec![
        item("Shell", &shell, Some(Path::new(&shell).exists())),
        item(
            "Login environment",
            if login_captured {
                "captured"
            } else {
                "not captured (using the daemon's own environment)"
            },
            Some(login_captured),
        ),
    ];
    shell_items.push(match login_timing {
        Ok(ms) => item(
            "Login shell start time",
            &format!("{ms} ms"),
            Some(ms < 3_000),
        ),
        Err(e) => item("Login shell start time", &e, Some(false)),
    });
    sections.push(section("Shell", shell_items));

    let mut path_items = vec![
        item("Login shell PATH", &or_none(&login_path), None),
        item("multiplexd PATH", &or_none(&process_path), None),
    ];
    for tool in ["git", "gh", "claude"] {
        let found = which(&login_path, tool);
        path_items.push(item(
            &format!("{tool} on the login PATH"),
            found.as_deref().unwrap_or("not found"),
            Some(found.is_some()),
        ));
    }
    sections.push(section("PATH", path_items));

    let claude = match (&agent.claude_version, &agent.claude_path) {
        (Some(v), Some(p)) => format!("{v} ({p})"),
        (Some(v), None) => v.clone(),
        (None, Some(p)) => p.clone(),
        (None, None) => agent
            .error
            .clone()
            .unwrap_or_else(|| "not found".to_owned()),
    };
    sections.push(section(
        "Tools",
        vec![
            probe_item("git", &git),
            probe_item("GitHub CLI (gh)", &gh),
            match &gh_auth {
                Ok(_) => item("gh sign-in", "signed in", Some(true)),
                Err(e) => item("gh sign-in", e, Some(false)),
            },
            item(
                "Claude Code",
                &claude,
                Some(agent.claude_version.is_some() || agent.claude_path.is_some()),
            ),
            item(
                "Claude sign-in",
                if agent.auth.logged_in {
                    "signed in"
                } else {
                    "not signed in"
                },
                Some(agent.auth.logged_in),
            ),
        ],
    ));

    sections.push(section(
        "System",
        vec![
            probe_item("macOS", &sw),
            probe_item("Architecture", &arch),
            match &disk {
                Ok(bytes) => item(
                    "Free disk space",
                    &format_bytes(*bytes),
                    Some(*bytes > 5 * 1024 * 1024 * 1024),
                ),
                Err(e) => item("Free disk space", e, Some(false)),
            },
            match &sip {
                Ok(s) => item(
                    "System Integrity Protection",
                    s.trim_start_matches("System Integrity Protection status:")
                        .trim()
                        .trim_end_matches('.'),
                    None,
                ),
                Err(e) => item("System Integrity Protection", e, None),
            },
        ],
    ));

    if redact {
        let mut r = Redactor::current();
        let gh_text = match &gh_auth {
            Ok(t) | Err(t) => t.as_str(),
        };
        if let Some(login) = gh_login(gh_text) {
            r.add(&login, "<github-user>");
        }
        for s in &mut sections {
            for i in &mut s.items {
                i.value = r.apply(&i.value);
            }
        }
    }
    let text = render(&sections);
    DiagnosticsResult {
        generated_at: crate::now_ms(),
        sections,
        text,
    }
}

fn section(title: &str, items: Vec<DiagnosticsItem>) -> DiagnosticsSection {
    DiagnosticsSection {
        title: title.to_owned(),
        items,
    }
}

fn item(label: &str, value: &str, ok: Option<bool>) -> DiagnosticsItem {
    DiagnosticsItem {
        label: label.to_owned(),
        value: value.to_owned(),
        ok,
    }
}

fn probe_item(label: &str, r: &Result<String, String>) -> DiagnosticsItem {
    match r {
        Ok(v) => item(label, v, Some(true)),
        Err(e) => item(label, e, Some(false)),
    }
}

fn or_none(s: &str) -> String {
    if s.is_empty() {
        "(empty)".to_owned()
    } else {
        s.to_owned()
    }
}

/// The plain-text report: one block per section.
pub fn render(sections: &[DiagnosticsSection]) -> String {
    let mut out = String::from("Multiplex diagnostics\n");
    for s in sections {
        out.push('\n');
        out.push_str(&s.title);
        out.push('\n');
        for i in &s.items {
            let mark = match i.ok {
                Some(true) => "ok  ",
                Some(false) => "FAIL",
                None => "    ",
            };
            out.push_str(&format!("  {mark} {}: {}\n", i.label, i.value));
        }
    }
    out
}

/// The first line of a command's output (stdout, else stderr), run with
/// `path` as its PATH. A non-zero exit is an error carrying that line.
async fn probe(path: &str, program: &str, args: &[&str]) -> Result<String, String> {
    let resolved = if program.starts_with('/') {
        Some(program.to_owned())
    } else {
        which(path, program)
    };
    let Some(exe) = resolved else {
        return Err("not found".to_owned());
    };
    let mut cmd = Command::new(&exe);
    cmd.args(args)
        .env("PATH", path)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    match tokio::time::timeout(PROBE_TIMEOUT, cmd.output()).await {
        Err(_) => Err(format!("timed out after {}s", PROBE_TIMEOUT.as_secs())),
        Ok(Err(e)) => Err(e.to_string()),
        Ok(Ok(out)) => {
            let text = first_line(&out.stdout).or_else(|| first_line(&out.stderr));
            let line = text.unwrap_or_default();
            if out.status.success() {
                Ok(line)
            } else if line.is_empty() {
                Err(format!("exited with {}", out.status))
            } else {
                Err(line)
            }
        }
    }
}

fn first_line(bytes: &[u8]) -> Option<String> {
    String::from_utf8_lossy(bytes)
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(str::to_owned)
}

/// Where `program` resolves on `path`, if anywhere.
pub fn which(path: &str, program: &str) -> Option<String> {
    use std::os::unix::fs::PermissionsExt;
    path.split(':').filter(|d| !d.is_empty()).find_map(|dir| {
        let p = Path::new(dir).join(program);
        let meta = std::fs::metadata(&p).ok()?;
        (meta.is_file() && meta.permissions().mode() & 0o111 != 0)
            .then(|| p.to_string_lossy().into_owned())
    })
}

/// How long an interactive login shell takes to start and exit.
async fn time_login_shell(shell: &str) -> Result<u128, String> {
    let start = Instant::now();
    let mut cmd = Command::new(shell);
    cmd.args(["-ilc", "true"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .env("DISABLE_AUTO_UPDATE", "true")
        .kill_on_drop(true);
    match tokio::time::timeout(LOGIN_TIMEOUT, cmd.status()).await {
        Err(_) => Err(format!(
            "did not finish within {}s",
            LOGIN_TIMEOUT.as_secs()
        )),
        Ok(Err(e)) => Err(e.to_string()),
        Ok(Ok(_)) => Ok(start.elapsed().as_millis()),
    }
}

/// Free bytes on the volume holding `dir`.
async fn disk_free(dir: &Path) -> Result<u64, String> {
    let dir = dir.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let c =
            std::ffi::CString::new(dir.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
        // SAFETY: statvfs fills a zeroed struct for a NUL-terminated path.
        let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(s.f_bavail as u64 * s.f_frsize as u64)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// "12.3 GB".
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1000.0 && u < UNITS.len() - 1 {
        v /= 1000.0;
        u += 1;
    }
    if u == 0 {
        format!("{bytes} bytes")
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

/// Replaces personal details in report values. The home folder is
/// replaced anywhere; names (user, host, computer name, GitHub login) only
/// as whole words, so a short login like `dev` leaves `/dev/null` and
/// `Installed` alone.
pub struct Redactor {
    home: Option<String>,
    replacements: BTreeMap<String, String>,
}

impl Redactor {
    /// For this machine and user.
    pub fn current() -> Redactor {
        let home = crate::paths::home_dir().to_string_lossy().into_owned();
        let user = std::env::var("USER").unwrap_or_default();
        let host = hostname();
        let mut r = Redactor::new(&home, &user, &host);
        if let Some(name) = computer_name() {
            r.add(&name, "<host>");
        }
        r
    }

    /// For `home`, `user` and `host`; the host is also redacted without
    /// its `.local` suffix.
    pub fn new(home: &str, user: &str, host: &str) -> Redactor {
        let mut r = Redactor {
            home: (home.len() > 1).then(|| home.trim_end_matches('/').to_owned()),
            replacements: BTreeMap::new(),
        };
        r.add(user, "<user>");
        r.add(host, "<host>");
        if let Some(short) = host.strip_suffix(".local") {
            r.add(short, "<host>");
        }
        r
    }

    /// Also replaces `value` (as a whole word) with `label`.
    pub fn add(&mut self, value: &str, label: &str) {
        let value = value.trim();
        if value.chars().count() > 1 {
            self.replacements.insert(value.to_owned(), label.to_owned());
        }
    }

    pub fn apply(&self, text: &str) -> String {
        let mut out = match &self.home {
            Some(home) => text.replace(home.as_str(), "~"),
            None => text.to_owned(),
        };
        // Longest first, so "adas-mac.local" wins over "adas-mac".
        let mut keys: Vec<&String> = self.replacements.keys().collect();
        keys.sort_by_key(|k| std::cmp::Reverse(k.len()));
        for k in keys {
            out = replace_word(&out, k, &self.replacements[k]);
        }
        redact_emails(&out)
    }
}

/// A character that continues a name or path component: an occurrence
/// next to one isn't the whole name (`dev` in `/dev/null`, `Inst-al-led`).
fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | '/')
}

/// Replaces `needle` where it stands as a whole word.
fn replace_word(text: &str, needle: &str, with: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find(needle) {
        let before = rest[..i]
            .chars()
            .next_back()
            .or_else(|| out.chars().next_back());
        let after = rest[i + needle.len()..].chars().next();
        let whole = !before.is_some_and(is_word_char) && !after.is_some_and(is_word_char);
        out.push_str(&rest[..i]);
        out.push_str(if whole { with } else { needle });
        rest = &rest[i + needle.len()..];
    }
    out.push_str(rest);
    out
}

/// The GitHub login in `gh auth status` output ("… account <login> …" or,
/// from older gh, "… as <login> …").
fn gh_login(text: &str) -> Option<String> {
    let words: Vec<&str> = text.split_whitespace().collect();
    words.windows(2).find_map(|w| {
        if w[0] == "account" || w[0] == "as" {
            let login = w[1].trim_matches(|c: char| !(c.is_alphanumeric() || c == '-'));
            (!login.is_empty()).then(|| login.to_owned())
        } else {
            None
        }
    })
}

/// The Mac's name in Sharing settings ("Ada's MacBook Air").
fn computer_name() -> Option<String> {
    let out = std::process::Command::new("/usr/sbin/scutil")
        .args(["--get", "ComputerName"])
        .output()
        .ok()?;
    let name = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success() && !name.is_empty()).then_some(name)
}

/// Replaces anything shaped like an e-mail address with `<email>`.
fn redact_emails(text: &str) -> String {
    text.split(' ')
        .map(|word| {
            let at = word.find('@');
            match at {
                Some(i)
                    if i > 0
                        && word[i + 1..].contains('.')
                        && !word[i + 1..].starts_with('.')
                        && word.len() > i + 3 =>
                {
                    let trail: String = word
                        .chars()
                        .rev()
                        .take_while(|c| matches!(c, ')' | ',' | '.' | ';'))
                        .collect();
                    format!("<email>{}", trail.chars().rev().collect::<String>())
                }
                _ => word.to_owned(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn hostname() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: gethostname writes at most `len` bytes into `buf`.
    let r = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
    if r != 0 {
        return String::new();
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_home_user_host_and_emails() {
        let r = Redactor::new("/Users/ada", "ada", "adas-mac.local");
        assert_eq!(
            r.apply("/Users/ada/Library/Multiplex on adas-mac.local"),
            "~/Library/Multiplex on <host>"
        );
        assert_eq!(r.apply("user ada"), "user <user>");
        assert_eq!(
            r.apply("signed in as ada.l@example.com (Pro)."),
            "signed in as <email> (Pro)."
        );
        assert_eq!(r.apply("no @ here"), "no @ here");
        assert_eq!(r.apply("ssh adas-mac"), "ssh <host>");
    }

    #[test]
    fn short_user_names_only_match_whole_words() {
        let mut r = Redactor::new("/Users/dev", "dev", "box.local");
        assert_eq!(r.apply("/dev/null"), "/dev/null");
        assert_eq!(r.apply("Installed devtools"), "Installed devtools");
        assert_eq!(
            r.apply("user dev, home /Users/dev/x"),
            "user <user>, home ~/x"
        );
        let r2 = Redactor::new("/Users/al", "al", "h");
        assert_eq!(r2.apply("Installed al."), "Installed <user>.");
        r.add("octo-cat", "<github-user>");
        assert_eq!(
            r.apply("Logged in to github.com account octo-cat (keyring)"),
            "Logged in to github.com account <github-user> (keyring)"
        );
    }

    #[test]
    fn finds_the_gh_login() {
        assert_eq!(
            gh_login("✓ Logged in to github.com account octo-cat (keyring)").as_deref(),
            Some("octo-cat")
        );
        assert_eq!(
            gh_login("Logged in to github.com as octo (oauth_token)").as_deref(),
            Some("octo")
        );
        assert_eq!(gh_login("You are not logged into any GitHub hosts."), None);
    }

    #[test]
    fn which_finds_executables() {
        assert!(which("/usr/bin:/bin", "env").is_some());
        assert!(which("/nonexistent", "env").is_none());
        assert!(which("", "env").is_none());
    }

    #[test]
    fn formats_bytes() {
        assert_eq!(format_bytes(512), "512 bytes");
        assert_eq!(format_bytes(12_300_000_000), "12.3 GB");
    }

    #[test]
    fn renders_text() {
        let s = vec![section(
            "Tools",
            vec![item("git", "2.4", Some(true)), item("gh", "x", Some(false))],
        )];
        let t = render(&s);
        assert!(t.contains("Tools\n  ok   git: 2.4\n  FAIL gh: x\n"));
    }
}
