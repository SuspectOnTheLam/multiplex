//! Streaming UTF-8 sanitizer for PTY output.
//!
//! bb's node-pty path decodes PTY output with Node's `StringDecoder('utf8')`
//! (`socket.setEncoding('utf8')`) and encodes it again with
//! `Buffer.from(text, 'utf8')`. The bytes that reach clients are therefore
//! the input with every invalid sequence replaced by U+FFFD (WHATWG "maximal
//! subpart" rule, which V8 and Rust share), and with a sequence split across
//! two reads joined again. [`Utf8Sanitizer`] produces the same bytes without
//! the round trip: valid input is copied unchanged, an incomplete sequence at
//! the end of a read is held back for the next one.
//!
//! The differential test against `StringDecoder` lives in
//! `packages/native/test/pty.test.ts`.

/// U+FFFD encoded as UTF-8.
pub const REPLACEMENT: &[u8] = "\u{FFFD}".as_bytes();

/// Holds at most one incomplete sequence (up to 3 bytes) between pushes.
#[derive(Debug, Default, Clone)]
pub struct Utf8Sanitizer {
    carry: Vec<u8>,
}

impl Utf8Sanitizer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Bytes held back from the last push (an incomplete sequence).
    pub fn pending(&self) -> usize {
        self.carry.len()
    }

    /// Appends the sanitized form of `input` to `out`.
    pub fn push(&mut self, input: &[u8], out: &mut Vec<u8>) {
        if self.carry.is_empty() {
            self.carry = sanitize_into(input, out);
            return;
        }
        let mut joined = std::mem::take(&mut self.carry);
        joined.extend_from_slice(input);
        self.carry = sanitize_into(&joined, out);
    }

    /// End of stream: an incomplete sequence becomes one U+FFFD, as
    /// `StringDecoder.end()` does.
    pub fn finish(&mut self, out: &mut Vec<u8>) {
        if !self.carry.is_empty() {
            self.carry.clear();
            out.extend_from_slice(REPLACEMENT);
        }
    }

    /// Drops a held-back incomplete sequence (node-pty destroys its socket
    /// without flushing the decoder when the exit drain times out).
    pub fn discard(&mut self) {
        self.carry.clear();
    }
}

/// Sanitizes `input` into `out` and returns the trailing incomplete
/// sequence, if any.
fn sanitize_into(input: &[u8], out: &mut Vec<u8>) -> Vec<u8> {
    let mut rest = input;
    loop {
        match std::str::from_utf8(rest) {
            Ok(_) => {
                out.extend_from_slice(rest);
                return Vec::new();
            }
            Err(e) => {
                let valid = e.valid_up_to();
                out.extend_from_slice(&rest[..valid]);
                match e.error_len() {
                    Some(len) => {
                        out.extend_from_slice(REPLACEMENT);
                        rest = &rest[valid + len..];
                    }
                    None => return rest[valid..].to_vec(),
                }
            }
        }
    }
}

/// Where to cut valid UTF-8 `bytes` to take about `max` bytes without
/// splitting a character: the last boundary at or before `max`, or the next
/// one after it when the first character is longer than `max`.
pub fn char_boundary_near(bytes: &[u8], max: usize) -> usize {
    if max >= bytes.len() {
        return bytes.len();
    }
    let is_continuation = |b: u8| b & 0xC0 == 0x80;
    let mut n = max;
    while max - n < 4 {
        if !is_continuation(bytes[n]) {
            if n > 0 {
                return n;
            }
            break;
        }
        if n == 0 {
            break;
        }
        n -= 1;
    }
    let mut n = max.max(1);
    while n < bytes.len() && is_continuation(bytes[n]) {
        n += 1;
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(chunks: &[&[u8]], eof: bool) -> Vec<u8> {
        let mut s = Utf8Sanitizer::new();
        let mut out = Vec::new();
        for c in chunks {
            s.push(c, &mut out);
        }
        if eof {
            s.finish(&mut out);
        }
        out
    }

    #[test]
    fn valid_text_is_unchanged() {
        let text = "héllo wörld ✓ 😀".as_bytes();
        assert_eq!(run(&[text], true), text);
    }

    #[test]
    fn split_sequences_are_joined() {
        let emoji = "😀".as_bytes();
        for split in 1..emoji.len() {
            assert_eq!(run(&[&emoji[..split], &emoji[split..]], true), emoji);
        }
        let mut s = Utf8Sanitizer::new();
        let mut out = Vec::new();
        s.push(&emoji[..1], &mut out);
        assert!(out.is_empty());
        assert_eq!(s.pending(), 1);
        s.push(&emoji[1..2], &mut out);
        s.push(&emoji[2..], &mut out);
        assert_eq!(out, emoji);
    }

    #[test]
    fn invalid_bytes_become_replacement_characters() {
        let expected = "a\u{FFFD}b\u{FFFD}\u{FFFD}c";
        assert_eq!(run(&[b"a\xffb\xe0\x80c"], true), expected.as_bytes());
        // An incomplete prefix interrupted by ASCII is one replacement.
        let expected = "\u{FFFD}A";
        assert_eq!(run(&[b"\xf0\x9f\x98", b"A"], true), expected.as_bytes());
    }

    #[test]
    fn end_of_stream_flushes_or_discards_the_tail() {
        assert_eq!(run(&[b"ok\xe2\x82"], true), "ok\u{FFFD}".as_bytes());
        let mut s = Utf8Sanitizer::new();
        let mut out = Vec::new();
        s.push(b"ok\xe2\x82", &mut out);
        s.discard();
        s.finish(&mut out);
        assert_eq!(out, b"ok");
    }

    #[test]
    fn char_boundaries() {
        let text = "aé😀".as_bytes(); // 1 + 2 + 4 bytes
        assert_eq!(char_boundary_near(text, 1), 1);
        assert_eq!(char_boundary_near(text, 2), 1);
        assert_eq!(char_boundary_near(text, 3), 3);
        assert_eq!(char_boundary_near(text, 5), 3);
        assert_eq!(char_boundary_near(text, 7), 7);
        assert_eq!(char_boundary_near(text, 100), 7);
        let emoji = "😀😀".as_bytes();
        assert_eq!(char_boundary_near(emoji, 2), 4);
        assert_eq!(char_boundary_near(emoji, 0), 4);
        assert_eq!(char_boundary_near(emoji, 5), 4);
    }
}
