//! The tool's name. Every user-visible name comes from it (ADR 0005):
//! Neovim's `g:<name>`, `<Name>TabLine`, the `<name>_*` notes, the Rex block
//! label and client name, log prefixes and file names. Only this file may
//! spell it out; a test in it checks the rest of the sources don't.

/// The name: lower-case letters only, so no form of it needs escaping.
pub const NAME: &str = "neopane";

/// The project's home: its repository, named after the tool (SPI-673).
pub fn repo_url() -> String {
    format!("https://github.com/spiritledsoftware/{NAME}")
}

/// The name in upper case, as in `$<NAME>`.
pub fn upper() -> String {
    upper_of(NAME)
}

/// The name capitalised, as in `<Name>TabLine`.
pub fn title() -> String {
    title_of(NAME)
}

fn upper_of(name: &str) -> String {
    name.to_ascii_uppercase()
}

fn title_of(name: &str) -> String {
    let mut out = name.to_string();
    if let Some(first) = out.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    out
}
