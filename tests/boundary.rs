//! The core knows nothing of Rex (#92 decision 7), nor of any other pane
//! provider: nothing in `src/daemon/`, `src/screen/`, `src/nvim/` or
//! `src/term/`, tests included, may name `crate::rex`, a provider's module
//! under `crate::providers` (Rex's, tmux's, zellij's, herdr's, the Herdr
//! app's, Tern's), or any module of `providers` not known to name none, however it
//! gets there: through `super`, through an alias of `providers`, or through
//! any module path with a provider's name in it. The core reaches a pane
//! provider only through `crate::providers`' neutral modules, such as
//! `choose` and `tty`, and the `PaneProvider` trait.

use std::fs;
use std::path::{Path, PathBuf};

/// The core's directories, under `src/`.
const CORE: &[&str] = &["daemon", "screen", "nvim", "term"];

/// Every `.rs` file under `dir`, recursively.
fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// `source` without its comments, `//` to the end of a line and `/* */`.
/// (A `//` in a string literal cuts it short: no path follows one in a
/// string.)
fn without_comments(source: &str) -> String {
    let mut out = String::new();
    let mut rest = source;
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix("//") {
            rest = r.find('\n').map_or("", |i| &r[i..]);
        } else if let Some(r) = rest.strip_prefix("/*") {
            rest = r.find("*/").map_or("", |i| &r[i + 2..]);
        } else {
            let c = rest.chars().next().unwrap();
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    out
}

/// The words of `code`: identifiers and `::`, `{`, `}`, `,`; whitespace
/// and anything else dropped.
fn tokens(code: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut chars = code.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_alphanumeric() || c == '_' {
            word.push(c);
            continue;
        }
        if !word.is_empty() {
            out.push(std::mem::take(&mut word));
        }
        match c {
            ':' if chars.peek() == Some(&':') => {
                chars.next();
                out.push("::".into());
            }
            '{' | '}' | ',' => out.push(c.to_string()),
            _ => {}
        }
    }
    if !word.is_empty() {
        out.push(word);
    }
    out
}

/// The paths `toks` names from `crate` or `super`, each as its segments,
/// with use groups (`crate::{a::b, c}`) spelled out.
fn rooted_paths(toks: &[String]) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    for (i, t) in toks.iter().enumerate() {
        let rooted = t == "crate" || (t == "super" && (i == 0 || toks[i - 1] != "::"));
        if rooted && toks.get(i + 1).is_some_and(|n| n == "::") {
            paths_from(&toks[i + 2..], &mut vec![t.clone()], &mut out);
        }
    }
    out
}

/// Reads the path, or use group, `toks` starts with, after `prefix`, into
/// `out`; returns how many tokens it took.
fn paths_from(toks: &[String], prefix: &mut Vec<String>, out: &mut Vec<Vec<String>>) -> usize {
    let mut i = 0;
    let depth = prefix.len();
    loop {
        match toks.get(i).map(String::as_str) {
            Some("{") => {
                i += 1;
                loop {
                    i += paths_from(&toks[i..], prefix, out);
                    match toks.get(i).map(String::as_str) {
                        Some(",") => i += 1,
                        Some("}") => {
                            i += 1;
                            break;
                        }
                        _ => break,
                    }
                }
                prefix.truncate(depth);
                return i;
            }
            Some(w) if w != "::" && w != "," && w != "}" => {
                prefix.push(w.to_string());
                i += 1;
                if toks.get(i).map(String::as_str) == Some("::") {
                    i += 1;
                    continue;
                }
                out.push(prefix.clone());
                prefix.truncate(depth);
                return i;
            }
            _ => {
                prefix.truncate(depth);
                return i;
            }
        }
    }
}

/// The pane providers built in, or to come: each a module of its own, under
/// `providers`, whatever comes between.
const PROVIDERS: &[&str] = &["rex", "tmux", "zellij", "herdr", "herdr_app", "tern"];

/// The modules of `providers` that name no pane provider: the core may name
/// these, and only these.
const NEUTRAL: &[&str] = &["choose", "command", "tty"];

/// How `source` names a pane provider's module, or could: each as written.
/// - any path through or to a provider's module, as `rex::client`,
///   `p::tmux` or `providers::rex`, whatever comes before it;
/// - a path from `crate` or `super` with a provider's segment, as
///   `use crate::rex;` or `use crate::{rex, log};`;
/// - a path from `crate` or `super` to a module of `providers` not in
///   `NEUTRAL`, as `providers::builtin`;
/// - the `providers` module itself, which an alias could take to a
///   provider's: `use crate::providers;`, `… as p`, `providers::{self, …}`.
fn names_a_provider(source: &str) -> Vec<String> {
    let toks = tokens(&without_comments(source));
    let mut found = Vec::new();
    for w in toks.windows(2) {
        if PROVIDERS.contains(&w[0].as_str()) && w[1] == "::" {
            found.push(format!("{}::", w[0]));
        } else if w[0] == "::" && PROVIDERS.contains(&w[1].as_str()) {
            found.push(format!("::{}", w[1]));
        }
    }
    for p in rooted_paths(&toks) {
        let last = p.last().map(String::as_str);
        let via_provider = p[1..].iter().any(|s| PROVIDERS.contains(&s.as_str()));
        let providers_itself = last == Some("providers")
            || (last == Some("self") && p.len() > 1 && p[p.len() - 2] == "providers");
        let not_neutral = p
            .windows(2)
            .any(|w| w[0] == "providers" && w[1] != "self" && !NEUTRAL.contains(&w[1].as_str()));
        if via_provider || providers_itself || not_neutral {
            found.push(p.join("::"));
        }
    }
    found.dedup();
    found
}

#[test]
fn the_core_names_no_pane_providers_module() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    for dir in CORE {
        rust_files(&src.join(dir), &mut files);
    }
    assert!(files.len() > 20, "found only {files:?}");
    let mut found = Vec::new();
    for f in &files {
        let source = fs::read_to_string(f).unwrap();
        for p in names_a_provider(&source) {
            found.push(format!("{}: {p}", f.strip_prefix(&src).unwrap().display()));
        }
    }
    assert!(
        found.is_empty(),
        "the core names a pane provider:\n{}",
        found.join("\n")
    );
}
