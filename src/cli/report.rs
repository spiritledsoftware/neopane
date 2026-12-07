//! What `list` and `status` print (#94 decisions 29–31): the table, one
//! daemon's lines, and the JSON whose shape `README.md` documents. Fields
//! are only ever added to the JSON, never removed, renamed, or changed in
//! type or meaning; a missing one means unknown.

use serde_json::{Map, Value, json};

use crate::attach::{ATTACH_PROTOCOL_VERSION, Reply};
use crate::daemon::control::{Listed, shown_dir, shown_files};

/// The table `list` prints: a header, then a row per daemon, columns two
/// spaces apart.
pub fn list_table(listed: &[Listed], home: Option<&[u8]>) -> String {
    let mut rows = vec![[
        "NAME".to_string(),
        "PANES".into(),
        "UNSAVED".into(),
        "PROVIDER".into(),
        "DIRECTORY".into(),
    ]];
    for l in listed {
        let row = match &l.answer {
            Ok(r) => match &r.status {
                Some(s) => {
                    let panes = match s.kept {
                        Some(true) => format!("{} kept", s.panes),
                        _ => s.panes.to_string(),
                    };
                    let dir = s.dir.as_deref().map_or("-".into(), |d| shown_dir(d, home));
                    [
                        l.name.clone(),
                        panes,
                        s.unsaved.len().to_string(),
                        s.provider.clone(),
                        dir,
                    ]
                }
                None => dashed(&l.name, format!("({})", build_line(r))),
            },
            Err(e) => dashed(&l.name, format!("({e})")),
        };
        rows.push(row);
    }
    let mut widths = [0; 4];
    for row in &rows {
        for (w, cell) in widths.iter_mut().zip(row) {
            *w = (*w).max(cell.chars().count());
        }
    }
    let mut out = String::new();
    for row in rows {
        for (w, cell) in widths.iter().zip(&row) {
            out += &format!("{cell:<w$}  ");
        }
        out += &row[4];
        out.push('\n');
    }
    out
}

/// A row with only a name and what goes in the directory's place.
fn dashed(name: &str, instead: String) -> [String; 5] {
    [name.into(), "-".into(), "-".into(), "-".into(), instead]
}

/// `<build>, attach protocol <v>`.
fn build_line(r: &Reply) -> String {
    format!("{}, attach protocol {}", r.build, r.v)
}

/// What `list --json` prints.
pub fn list_json(listed: &[Listed]) -> String {
    let daemons: Vec<Value> = listed.iter().map(daemon_json).collect();
    format!("{}\n", json!({ "daemons": daemons }))
}

/// One daemon as `list --json` has it, and `status --json` prints.
pub fn daemon_json(l: &Listed) -> Value {
    let mut o = Map::new();
    o.insert("name".into(), l.name.clone().into());
    o.insert("address".into(), l.address.to_string().into());
    let r = match &l.answer {
        Ok(r) => r,
        Err(e) => {
            o.insert("error".into(), e.to_string().into());
            return Value::Object(o);
        }
    };
    o.insert("pid".into(), r.pid.into());
    o.insert("build".into(), r.build.clone().into());
    o.insert("v".into(), r.v.into());
    o.insert(
        "same_version".into(),
        (r.v == ATTACH_PROTOCOL_VERSION).into(),
    );
    let Some(s) = &r.status else {
        return Value::Object(o);
    };
    let text = |b: &[u8]| Value::from(String::from_utf8_lossy(b).into_owned());
    if let Some(d) = &s.dir {
        o.insert("dir".into(), text(d));
    }
    o.insert("panes".into(), s.panes.into());
    let unsaved: Vec<Value> = s.unsaved.iter().map(|f| text(f)).collect();
    o.insert("unsaved".into(), unsaved.into());
    o.insert("provider".into(), s.provider.clone().into());
    if let Some(c) = &s.capabilities {
        o.insert("capabilities".into(), c.clone().into());
    }
    if let Some(u) = &s.unsupported {
        o.insert("unsupported".into(), u.clone().into());
    }
    if let Some(k) = s.kept {
        o.insert("kept".into(), k.into());
    }
    if let Some(l) = &s.log {
        o.insert("log".into(), text(l));
    }
    if let Some(t) = &s.terminals {
        let ptys: Vec<Value> = t.iter().map(|p| text(p)).collect();
        o.insert("terminals".into(), ptys.into());
    }
    Value::Object(o)
}

/// The lines `status` prints for a daemon that answered, `r`, at
/// `address`.
pub fn status_text(r: &Reply, address: &str, home: Option<&[u8]>) -> String {
    let mut out = format!("{}\n", r.name);
    let mut line = |label: &str, value: &str| {
        out += &format!("  {label:<9}  {value}\n");
    };
    let Some(s) = &r.status else {
        line("pid", &r.pid.to_string());
        line("build", &build_line(r));
        out += "  (another version: only its name, pid and build are known)\n";
        return out;
    };
    let dir = s.dir.as_deref();
    line("directory", &dir.map_or("-".into(), |d| shown_dir(d, home)));
    line("panes", &s.panes.to_string());
    let unsaved = match s.unsaved.is_empty() {
        true => "none".to_string(),
        false => shown_files(&s.unsaved, dir, home),
    };
    line("unsaved", &unsaved);
    let stays = match s.kept {
        Some(true) => "until killed, started with --detach",
        _ => "while something is unsaved",
    };
    line("stays", stays);
    line("provider", &s.provider);
    let mut provider_lines = Vec::new();
    if let Some(caps) = s.capabilities.as_ref().filter(|c| !c.is_empty()) {
        provider_lines.extend(wrapped("has: ", caps));
    }
    if let Some(u) = s.unsupported.as_ref().filter(|u| !u.is_empty()) {
        provider_lines.extend(wrapped("found unsupported: ", u));
    }
    for l in provider_lines {
        line("", &l);
    }
    let address = match &s.address[..] {
        [] => address.to_string(),
        a => String::from_utf8_lossy(a).into_owned(),
    };
    line("address", &address);
    line("pid", &r.pid.to_string());
    line("build", &build_line(r));
    if let Some(l) = &s.log {
        line("log", &String::from_utf8_lossy(l));
    }
    out
}

/// The status lines' value column.
const VALUE_AT: usize = 13;

/// `lead` and `items`, joined by `, `, wrapped to 80 columns from the
/// value column, later lines under the first item.
fn wrapped(lead: &str, items: &[String]) -> Vec<String> {
    let indent = " ".repeat(lead.len());
    let room = 80 - VALUE_AT;
    let mut lines = vec![lead.to_string()];
    for (i, item) in items.iter().enumerate() {
        let piece = match i + 1 == items.len() {
            true => item.clone(),
            false => format!("{item},"),
        };
        let last = lines.last_mut().unwrap();
        let fresh = last.len() == lead.len();
        if !fresh && last.len() + 1 + piece.len() > room {
            lines.push(format!("{indent}{piece}"));
        } else {
            if !fresh {
                last.push(' ');
            }
            last.push_str(&piece);
        }
    }
    lines
}
