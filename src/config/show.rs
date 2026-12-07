//! `provider show [NAME]` (#94 decision 34): a built-in pane provider as the
//! Lua table a config could return in its place.

use std::fmt::Write as _;

use super::BuiltinTable;
use super::check::{Builtin, Capability, Setting, number};
use crate::name::NAME;

/// A built-in pane provider's table, as `show` writes it.
#[derive(Debug, Clone, PartialEq)]
pub struct Table {
    pub name: String,
    /// In any order: written in [`Capability::ALL`]'s.
    pub capabilities: Vec<(Capability, Vec<Vec<u8>>)>,
    /// The settings it sets besides `name`, in any order: written in
    /// [`Setting::ALL`]'s.
    pub settings: Vec<(Setting, Value)>,
}

/// A value in a [`Table`].
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    String(Vec<u8>),
    Number(f64),
    List(Vec<Value>),
    /// Keys in the order written.
    Map(Vec<(String, Value)>),
}

/// What `provider show [NAME]` prints on stdout, or why it exits 1.
pub fn show(name: Option<&str>, build: &str) -> Result<String, String> {
    let Some(name) = name else {
        return Ok(listing());
    };
    if let Some(table) = BuiltinTable::from_name(name.as_bytes()) {
        return Ok(lua_file(&table.table(), build));
    }
    if Builtin::from_name(name.as_bytes()).is_some() {
        return Err(format!(
            "{name} is built into {NAME} and has no Lua table; return \"{name}\" from provider() \
             to use it"
        ));
    }
    let names: Vec<&str> = listed().into_iter().map(|(n, _)| n).collect();
    Err(format!(
        "no built-in pane provider named {name} (built-ins: {})",
        names.join(", ")
    ))
}

/// Each built-in's name and how a config gets it: Rex's, then the tables.
fn listed() -> Vec<(&'static str, String)> {
    let rex = Builtin::ALL.iter().map(|b| {
        let name = b.name();
        (
            name,
            format!("return \"{name}\" from provider() (built in; no Lua table)"),
        )
    });
    let tables = BuiltinTable::ALL
        .iter()
        .map(|t| (t.name(), format!("{NAME}.builtin.{}()", t.lua_name())));
    rex.chain(tables).collect()
}

/// One line per built-in.
fn listing() -> String {
    let listed = listed();
    let width = listed.iter().map(|(n, _)| n.len()).max().unwrap_or(0) + 2;
    listed
        .iter()
        .map(|(name, what)| format!("{name:width$}{what}\n"))
        .collect()
}

/// `table` as a Lua file: two header lines, then `return { … }`.
pub fn lua_file(table: &Table, build: &str) -> String {
    let lua_name = match BuiltinTable::from_name(table.name.as_bytes()) {
        Some(builtin) => builtin.lua_name(),
        None => &table.name,
    };
    let mut out = format!(
        "-- {NAME}.builtin.{lua_name}() in {build}.\n\
         -- To change it, copy it into your init.lua and return it from provider().\n\
         return {{\n"
    );
    let mut line = |key: &str, value: &Value| {
        let _ = writeln!(out, "  {} = {},", lua_key(key), lua_value(value));
    };
    line("name", &Value::String(table.name.clone().into_bytes()));
    for cap in Capability::ALL {
        if let Some((_, argv)) = table.capabilities.iter().find(|(c, _)| *c == cap) {
            let words = argv.iter().map(|w| Value::String(w.clone())).collect();
            line(cap.name(), &Value::List(words));
        }
    }
    for setting in Setting::ALL {
        if let Some((_, v)) = table.settings.iter().find(|(s, _)| *s == setting) {
            line(setting.name(), v);
        }
    }
    out.push_str("}\n");
    out
}

fn lua_key(key: &str) -> String {
    let ident = key
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if ident {
        key.to_string()
    } else {
        format!("[{}]", lua_string(key.as_bytes()))
    }
}

fn lua_value(value: &Value) -> String {
    match value {
        Value::String(s) => lua_string(s),
        Value::Number(n) => number(*n),
        Value::List(items) if items.is_empty() => "{}".into(),
        Value::List(items) => {
            let items: Vec<String> = items.iter().map(lua_value).collect();
            format!("{{ {} }}", items.join(", "))
        }
        Value::Map(pairs) if pairs.is_empty() => "{}".into(),
        Value::Map(pairs) => {
            let pairs: Vec<String> = pairs
                .iter()
                .map(|(k, v)| format!("{} = {}", lua_key(k), lua_value(v)))
                .collect();
            format!("{{ {} }}", pairs.join(", "))
        }
    }
}

/// `s` double-quoted with Lua 5.1's escapes; other control bytes as
/// three-digit `\ddd`, so a digit after one can't join it.
pub fn lua_string(s: &[u8]) -> String {
    let mut out = String::from("\"");
    for chunk in s.utf8_chunks() {
        for c in chunk.valid().chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                    let _ = write!(out, "\\{:03}", c as u32);
                }
                c => out.push(c),
            }
        }
        for b in chunk.invalid() {
            let _ = write!(out, "\\{b:03}");
        }
    }
    out.push('"');
    out
}
