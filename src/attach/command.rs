//! The attach command a requested pane's terminal runs, as words and as a
//! shell-quoted line.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};

use super::{PaneId, Transport};

/// `{attach}`: `[exe, "attach", "--address", A, "--pane", ID]`, with
/// `--transport relay` added under the relay diagnostic.
pub fn attach_command(
    exe: &OsStr,
    address: &OsStr,
    pane: &PaneId,
    transport: Transport,
) -> Vec<OsString> {
    let mut words: Vec<OsString> = vec![
        exe.into(),
        "attach".into(),
        "--address".into(),
        address.into(),
        "--pane".into(),
        pane.to_string().into(),
    ];
    if transport == Transport::Relay {
        words.extend(["--transport".into(), "relay".into()]);
    }
    words
}

/// Bytes a word may hold and still go unquoted.
fn bare(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&b)
}

/// `word` as a POSIX shell reads it back: bare when every byte is in
/// `[A-Za-z0-9_@%+=:,./-]`, else in single quotes, each `'` as `'\''`.
fn posix_quote(word: &OsStr) -> OsString {
    let b = word.as_bytes();
    if !b.is_empty() && b.iter().all(|&c| bare(c)) {
        return word.into();
    }
    let mut out = Vec::with_capacity(b.len() + 2);
    out.push(b'\'');
    for &c in b {
        if c == b'\'' {
            out.extend_from_slice(b"'\\''");
        } else {
            out.push(c);
        }
    }
    out.push(b'\'');
    OsString::from_vec(out)
}

/// The words, each quoted as needed, joined by spaces: `<NAME>_ATTACH`.
pub fn attach_line(words: &[OsString]) -> OsString {
    let mut out = OsString::new();
    for (i, w) in words.iter().enumerate() {
        if i > 0 {
            out.push(" ");
        }
        out.push(posix_quote(w));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each quoted word reads back as itself in a real shell.
    #[test]
    fn quoted_words_survive_sh() {
        let words: Vec<OsString> = [&b"a b"[..], b"it's", b"", b"$HOME", b"\xc3\xa9", b"x"]
            .iter()
            .map(|w| OsString::from_vec(w.to_vec()))
            .collect();
        let script = format!(
            "for w in {}; do printf '%s\\0' \"$w\"; done",
            attach_line(&words).to_str().unwrap()
        );
        let out = std::process::Command::new("sh")
            .args(["-c", &script])
            .output()
            .unwrap();
        let mut expected = Vec::new();
        for w in &words {
            expected.extend_from_slice(w.as_bytes());
            expected.push(0);
        }
        assert_eq!(expected, out.stdout);
    }
}
