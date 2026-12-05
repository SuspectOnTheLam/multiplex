//! Shell integration (m3-parity `terminal-shell-integration`, protocols
//! §5.4.2): interactive shells start zsh with a `ZDOTDIR` shim that puts the
//! user's own `ZDOTDIR` back, sources their `.zshenv`, and in interactive
//! shells adds `precmd`/`preexec` hooks emitting OSC 133 marks:
//!
//! - `ESC ] 133 ; A BEL` before each prompt,
//! - `ESC ] 133 ; C BEL` when a command starts,
//! - `ESC ] 133 ; D ; <status> BEL` when it ends (before the next prompt).
//!
//! The rest of zsh's startup (`.zprofile`, `.zshrc`, `.zlogin`) reads the
//! user's files as usual because `ZDOTDIR` is already restored. The daemon
//! scans PTY output for the marks ([`MarkScanner`]) and reports
//! `PtyInfo.shellState` / `lastExitCode`. Multiplex starts every PTY with
//! zsh, so the integration applies to every interactive shell; a user who
//! runs another shell inside it simply gets no marks.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use mx_proto::m3::panel::PtyShellState;

/// The shim's `.zshenv`.
pub const ZSHENV: &str = r#"# Multiplex shell integration (generated; rewritten by multiplexd).
# Put the user's ZDOTDIR back so zsh reads their own startup files next.
if [[ -n "${MULTIPLEX_USER_ZDOTDIR+x}" ]]; then
  ZDOTDIR="$MULTIPLEX_USER_ZDOTDIR"
else
  builtin unset ZDOTDIR
fi
builtin unset MULTIPLEX_USER_ZDOTDIR
if [[ -f "${ZDOTDIR:-$HOME}/.zshenv" ]]; then
  builtin source "${ZDOTDIR:-$HOME}/.zshenv"
fi
if [[ -o interactive && -z "${__multiplex_hooked-}" ]]; then
  typeset -g __multiplex_hooked=1
  typeset -gi __multiplex_cmd=0
  __multiplex_precmd() {
    builtin local -i ret=$?
    if (( __multiplex_cmd )); then
      builtin printf '\e]133;D;%d\a' "$ret"
      __multiplex_cmd=0
    fi
    builtin printf '\e]133;A\a'
  }
  __multiplex_preexec() {
    builtin printf '\e]133;C\a'
    __multiplex_cmd=1
  }
  builtin autoload -Uz add-zsh-hook
  add-zsh-hook precmd __multiplex_precmd
  add-zsh-hook preexec __multiplex_preexec
fi
"#;

/// `<dataDir>/shell-integration/zsh`, with the shim written (idempotent).
pub fn ensure_zdotdir(data_dir: &Path) -> std::io::Result<PathBuf> {
    let dir = data_dir.join("shell-integration").join("zsh");
    let file = dir.join(".zshenv");
    if std::fs::read_to_string(&file).ok().as_deref() != Some(ZSHENV) {
        std::fs::create_dir_all(&dir)?;
        let tmp = dir.join(".zshenv.tmp");
        std::fs::write(&tmp, ZSHENV)?;
        std::fs::rename(&tmp, &file)?;
    }
    Ok(dir)
}

/// Points an interactive shell's environment at the shim. Returns false
/// (and leaves `env` alone) when the shim can't be written.
pub fn apply(data_dir: &Path, env: &mut BTreeMap<String, String>) -> bool {
    let dir = match ensure_zdotdir(data_dir) {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!("shell integration: {e}");
            return false;
        }
    };
    if let Some(user) = env.get("ZDOTDIR").cloned() {
        env.insert("MULTIPLEX_USER_ZDOTDIR".to_owned(), user);
    } else {
        env.remove("MULTIPLEX_USER_ZDOTDIR");
    }
    env.insert("ZDOTDIR".to_owned(), dir.to_string_lossy().into_owned());
    true
}

/// An OSC 133 mark.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// A: a prompt is about to be drawn.
    Prompt,
    /// C: a command started.
    CommandStart,
    /// D: the command ended, with its status when given.
    CommandEnd(Option<i32>),
}

/// Finds OSC 133 marks in a byte stream that arrives in chunks.
#[derive(Debug, Default)]
pub struct MarkScanner {
    /// The tail of the last chunk when it ended inside a sequence.
    carry: Vec<u8>,
}

const PREFIX: &[u8] = b"\x1b]133;";
/// Longer sequences are not ours; drop them instead of buffering.
const MAX_SEQ: usize = 64;

impl MarkScanner {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<Mark> {
        let mut buf = std::mem::take(&mut self.carry);
        buf.extend_from_slice(bytes);
        let mut out = Vec::new();
        let mut i = 0;
        while i < buf.len() {
            if buf[i] != 0x1b {
                i += 1;
                continue;
            }
            let rest = &buf[i..];
            if rest.len() < PREFIX.len() {
                if PREFIX.starts_with(rest) {
                    self.carry = rest.to_vec();
                }
                return out;
            }
            if !rest.starts_with(PREFIX) {
                i += 1;
                continue;
            }
            let body = &rest[PREFIX.len()..];
            // The terminator: BEL or ST (ESC \).
            let end = body
                .iter()
                .enumerate()
                .take(MAX_SEQ)
                .find(|(j, b)| **b == 0x07 || (**b == 0x1b && body.get(j + 1) == Some(&b'\\')))
                .map(|(j, b)| (j, if *b == 0x07 { 1 } else { 2 }));
            let Some((len, term)) = end else {
                if body.len() < MAX_SEQ {
                    self.carry = rest.to_vec();
                    return out;
                }
                i += PREFIX.len();
                continue;
            };
            if let Some(m) = parse(&body[..len]) {
                out.push(m);
            }
            i += PREFIX.len() + len + term;
        }
        out
    }
}

fn parse(body: &[u8]) -> Option<Mark> {
    let s = std::str::from_utf8(body).ok()?;
    let mut parts = s.split(';');
    match parts.next()? {
        "A" => Some(Mark::Prompt),
        "C" => Some(Mark::CommandStart),
        "D" => Some(Mark::CommandEnd(
            parts.next().and_then(|c| c.trim().parse::<i32>().ok()),
        )),
        _ => None,
    }
}

/// What the marks say about a shell.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ShellTrack {
    /// None until the shell is known to be integrated.
    pub state: Option<PtyShellState>,
    pub last_exit: Option<i32>,
}

impl ShellTrack {
    /// An integrated shell that hasn't drawn its first prompt yet.
    pub fn starting() -> Self {
        ShellTrack {
            state: Some(PtyShellState::Starting),
            last_exit: None,
        }
    }

    /// Applies marks; true when the state changed.
    pub fn apply(&mut self, marks: &[Mark]) -> bool {
        let before = *self;
        for m in marks {
            match m {
                Mark::Prompt => self.state = Some(PtyShellState::Prompt),
                Mark::CommandStart => self.state = Some(PtyShellState::Running),
                Mark::CommandEnd(code) => {
                    self.state = Some(PtyShellState::Prompt);
                    if code.is_some() {
                        self.last_exit = *code;
                    }
                }
            }
        }
        *self != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_marks_with_both_terminators() {
        let mut s = MarkScanner::default();
        let m = s.push(b"hi\x1b]133;A\x07$ ls\r\n\x1b]133;C\x1b\\out\x1b]133;D;2\x07");
        assert_eq!(
            m,
            vec![Mark::Prompt, Mark::CommandStart, Mark::CommandEnd(Some(2))]
        );
    }

    #[test]
    fn marks_split_across_chunks() {
        let mut s = MarkScanner::default();
        assert!(s.push(b"abc\x1b]13").is_empty());
        assert!(s.push(b"3;D;1").is_empty());
        assert_eq!(s.push(b"27\x07rest"), vec![Mark::CommandEnd(Some(127))]);
        assert!(s.push(b"\x1b").is_empty());
        assert_eq!(s.push(b"]133;A\x07"), vec![Mark::Prompt]);
    }

    #[test]
    fn ignores_other_sequences() {
        let mut s = MarkScanner::default();
        assert!(
            s.push(b"\x1b[31mred\x1b]0;title\x07\x1b]133;Z\x07")
                .is_empty()
        );
        // An unterminated mark longer than any real one is dropped.
        let mut long = b"\x1b]133;".to_vec();
        long.extend(std::iter::repeat_n(b'x', 100));
        assert!(s.push(&long).is_empty());
        assert_eq!(s.push(b"\x1b]133;A\x07"), vec![Mark::Prompt]);
    }

    #[test]
    fn track_follows_commands() {
        let mut t = ShellTrack::starting();
        assert!(t.apply(&[Mark::Prompt]));
        assert_eq!(t.state, Some(PtyShellState::Prompt));
        assert!(t.apply(&[Mark::CommandStart]));
        assert_eq!(t.state, Some(PtyShellState::Running));
        assert!(t.apply(&[Mark::CommandEnd(Some(1)), Mark::Prompt]));
        assert_eq!(t.last_exit, Some(1));
        assert!(!t.apply(&[Mark::Prompt]));
    }

    #[test]
    fn apply_points_zsh_at_the_shim() {
        let dir = std::env::temp_dir().join(format!("mx-shellint-{}", std::process::id()));
        let mut env = BTreeMap::new();
        env.insert("ZDOTDIR".to_owned(), "/Users/me/.config/zsh".to_owned());
        assert!(apply(&dir, &mut env));
        assert_eq!(env["MULTIPLEX_USER_ZDOTDIR"], "/Users/me/.config/zsh");
        let shim = PathBuf::from(&env["ZDOTDIR"]);
        assert_eq!(
            std::fs::read_to_string(shim.join(".zshenv")).unwrap(),
            ZSHENV
        );
        let mut env = BTreeMap::new();
        assert!(apply(&dir, &mut env));
        assert!(!env.contains_key("MULTIPLEX_USER_ZDOTDIR"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
