//! The built-in Herdr app pane provider, `herdr-app` (ADR 0019, ADR 0020),
//! against a live hc core: a private one, its own `HC_SESSION` and state
//! (`HcCore`), never the user's. Headless, the window is a fake
//! `herdr-app` that acts on that core as the app does ([`FakeWindow`]):
//! it makes terminals with `terminal.run` and writes the core's doc, so
//! the proof, `close`, the doc and the core's keep are the core's own.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use neopane::name::NAME;
use serde_json::{Value, json};

mod support;
use support::*;

/// Waits up to 30 s for `f` to make `want` true; what it last made.
fn until<T>(want: impl Fn(&T) -> bool, f: impl Fn() -> T) -> T {
    let due = Instant::now() + Duration::from_secs(30);
    loop {
        let got = f();
        if want(&got) || Instant::now() > due {
            return got;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// A program that runs until it is killed, for a terminal to hold.
const IDLE: &[&str] = &["/bin/sleep", "100000"];

/// The version the fake `herdr-app` says it is: the fixtures'.
const APP_VERSION: &str = "0.1.16";

/// A fake Herdr app window over a live hc core: a `herdr-app` script in a
/// directory of its own, for a `PATH`. `--version` it answers itself, and
/// `status` from a file the test keeps, as fast as the app answers, for
/// the inside proof's 0.5 s; with [`FakeWindow::close`], it says there's
/// no window, as `herdr-app` does. Each `do` is handed to a thread of the
/// test's, which acts on the core as the app does: a split or a tab is a
/// new terminal, `terminal.run` with the core's keep on, and a block
/// written into the core's doc, shaped as the app shapes it
/// (`docs/research/herdr-app.md`); `pane.split` and `pane.focus` move the
/// focus as the app does, and `layout.resize` sets a node's size. Its
/// directory is its `HERDR_APP_HOME`, with no `view.json`: nothing is
/// zoomed. Any other `do` it refuses, as the app refuses an unknown
/// command: `pane.go`, which `focus_direction` asks, is deliberately
/// unexercised, for a test of it to add to [`act`]. Unlike the app, it
/// leaves a finished terminal's block in the doc. Stopped as it drops.
struct FakeWindow {
    dir: PathBuf,
    socket: PathBuf,
    asked: Arc<Mutex<Vec<(String, Value)>>>,
    focus: Arc<Mutex<Focus>>,
    stop: Arc<AtomicBool>,
    serving: Option<std::thread::JoinHandle<()>>,
}

/// Where a fake window's focus is: the tab it shows, and each tab's
/// focused pane, by tab id.
#[derive(Default)]
struct Focus {
    shown: Option<String>,
    of_tab: std::collections::HashMap<String, String>,
}

/// What a fake window's terminals run with: their working directory, and
/// variables over the core's own.
#[derive(Clone)]
struct Spawn {
    /// The window's own directory, its `status` there.
    dir: PathBuf,
    socket: PathBuf,
    cwd: PathBuf,
    env: serde_json::Map<String, Value>,
}

impl FakeWindow {
    /// A window over `core`, its terminals in `cwd` with `env` set, the
    /// `PATH` it is on among them.
    fn start(core: &HcCore, cwd: &Path, env: &[(&str, &OsStr)]) -> FakeWindow {
        let dir = core.dir.join("app");
        std::fs::create_dir_all(&dir).unwrap();
        let quoted = |p: &Path| format!("'{}'", p.display().to_string().replace('\'', r"'\''"));
        // a `do` is a request file of its words, a line each, answered
        // through a fifo of its own: its exit status, then its stdout
        let script = format!(
            r#"#!/bin/sh
d={dir}
case "$1" in
--version) echo 'herdr-app {APP_VERSION}'; exit 0 ;;
esac
if [ -e "$d/closed" ]; then
  echo "herdr-app: no Herdr window at $d/herdr-app.sock: Connection refused" >&2
  exit 2
fi
case "$1" in
status) /bin/cat "$d/status.json"; exit 0 ;;
do) ;;
*) echo "fake herdr-app: no $1" >&2; exit 64 ;;
esac
r="$d/r.$$"
/usr/bin/mkfifo "$r.fifo" || exit 70
printf '%s\n' "$2" "$3" > "$r.tmp"
/bin/mv "$r.tmp" "$r.req"
{{ read -r code; /bin/cat; }} < "$r.fifo"
/bin/rm -f "$r.fifo"
exit "$code"
"#,
            dir = quoted(&dir)
        );
        let program = dir.join("herdr-app");
        std::fs::write(&program, script).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();

        let spawn = Spawn {
            dir: dir.clone(),
            socket: core.socket.clone(),
            cwd: cwd.to_path_buf(),
            env: env
                .iter()
                .map(|(k, v)| ((*k).to_string(), v.to_str().unwrap().into()))
                .collect(),
        };
        let asked = Arc::new(Mutex::new(Vec::new()));
        let focus = Arc::new(Mutex::new(Focus::default()));
        let stop = Arc::new(AtomicBool::new(false));
        write_status(&dir, &Value::Null, &focus.lock().unwrap());
        let serving = {
            let (dir, asked, focus, stop) =
                (dir.clone(), asked.clone(), focus.clone(), stop.clone());
            std::thread::spawn(move || serve(&dir, &spawn, &asked, &focus, &stop))
        };
        FakeWindow {
            dir,
            socket: core.socket.clone(),
            asked,
            focus,
            stop,
            serving: Some(serving),
        }
    }

    /// Writes `doc` into the core as the window's, showing its first tab,
    /// its first pane focused.
    fn show(&self, doc: &Value) {
        let version =
            hc_call(&self.socket, "doc.get", json!({ "name": "herdr-app" })).unwrap()["version"]
                .as_u64()
                .unwrap();
        let set = json!({ "name": "herdr-app", "value": doc, "version": version });
        hc_call(&self.socket, "doc.set", set).unwrap();
        let mut focus = self.focus.lock().unwrap();
        *focus = Focus::default();
        if let Some((tab, pane)) = tabs_and_panes(doc).into_iter().next() {
            focus.shown = Some(tab.clone());
            focus.of_tab.insert(tab, pane);
        }
        write_status(&self.dir, doc, &focus);
    }

    /// The directory its `herdr-app` is in, for a `PATH`.
    fn bin(&self) -> &Path {
        &self.dir
    }

    /// The `do` commands it was asked, with their arguments, in order.
    fn asked(&self) -> Vec<(String, Value)> {
        self.asked.lock().unwrap().clone()
    }
}

impl Drop for FakeWindow {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(serving) = self.serving.take() {
            let _ = serving.join();
        }
    }
}

/// Each tab of `doc` and its first pane, in the doc's order.
fn tabs_and_panes(doc: &Value) -> Vec<(String, String)> {
    let mut found = Vec::new();
    for space in doc["spaces"].as_array().into_iter().flatten() {
        for tab in space["tabs"].as_array().into_iter().flatten() {
            let first = nodes(&json!({ "spaces": [{ "tabs": [tab] }] }))
                .into_iter()
                .find(|(_, n)| n["type"] == "block");
            if let (Some(id), Some((_, block))) = (tab["id"].as_str(), first) {
                found.push((id.to_string(), block["id"].as_str().unwrap().to_string()));
            }
        }
    }
    found
}

/// The space and tab of `doc` that hold pane `pane`.
fn home_of(doc: &Value, pane: &str) -> Option<(String, String)> {
    let path = find_block(doc, pane)?;
    let space = &doc["spaces"][path[0]];
    let tab = &space["tabs"][path[1]];
    Some((
        space["id"].as_str()?.to_string(),
        tab["id"].as_str()?.to_string(),
    ))
}

/// Writes what a fake window's `status` prints, into `dir`, as the app's
/// is recorded: the shown tab, its space, and its focused pane, from
/// `doc` and `focus`.
fn write_status(dir: &Path, doc: &Value, focus: &Focus) {
    let shown = focus.shown.as_deref();
    let pane = shown.and_then(|t| focus.of_tab.get(t));
    let space = pane.and_then(|p| home_of(doc, p)).map(|(space, _)| space);
    let status = json!({
        "zoom": 1.0, "font_size": 14.0, "ui_font_size": 13.0,
        "space": space, "tab": shown, "focused_pane": pane,
        "layout": "main", "agent": null, "floats": {}, "overlays": [], "errors": [],
    });
    let tmp = dir.join("status.json.tmp");
    std::fs::write(&tmp, format!("{status}\n")).unwrap();
    std::fs::rename(&tmp, dir.join("status.json")).unwrap();
}

/// Answers each `do` request a fake window's script leaves in `dir`, on a
/// thread of its own, until `stop`.
fn serve(
    dir: &Path,
    spawn: &Spawn,
    asked: &Mutex<Vec<(String, Value)>>,
    focus: &Mutex<Focus>,
    stop: &AtomicBool,
) {
    // one at a time, as the app's acts change one doc
    while !stop.load(Ordering::SeqCst) {
        let requests: Vec<PathBuf> = std::fs::read_dir(dir)
            .map(|d| {
                d.filter_map(|e| e.ok().map(|e| e.path()))
                    .filter(|p| p.extension().is_some_and(|x| x == "req"))
                    .collect()
            })
            .unwrap_or_default();
        if requests.is_empty() {
            std::thread::sleep(Duration::from_millis(5));
        }
        for request in requests {
            let Ok(words) = std::fs::read_to_string(&request) else {
                continue;
            };
            let _ = std::fs::remove_file(&request);
            let mut words = words.lines();
            let command = words.next().unwrap_or_default().to_string();
            let args: Value =
                serde_json::from_str(words.next().unwrap_or_default()).unwrap_or(Value::Null);
            asked.lock().unwrap().push((command.clone(), args.clone()));
            let (code, out) = match act(spawn, &mut focus.lock().unwrap(), &command, &args) {
                Ok(reply) => (0, reply),
                Err(why) => (1, json!({ "error": why })),
            };
            answer(&request.with_extension("fifo"), code, &format!("{out}\n"));
        }
    }
}

/// Writes `code` and `out` into `fifo`, once its script reads it, for up
/// to 10 s: a script killed meanwhile never does.
fn answer(fifo: &Path, code: i32, out: &str) {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let due = Instant::now() + Duration::from_secs(10);
    while Instant::now() < due {
        let opened = std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(fifo);
        if let Ok(mut f) = opened {
            let _ = f.write_all(format!("{code}\n{out}").as_bytes());
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// What the app answers `do COMMAND ARGS`, acting on the core and moving
/// `focus`; or its `error`.
fn act(spawn: &Spawn, focus: &mut Focus, command: &str, args: &Value) -> Result<Value, String> {
    let call = |method: &str, params: Value| hc_call(&spawn.socket, method, params);
    let (mut doc, version) = {
        let got = call("doc.get", json!({ "name": "herdr-app" }))?;
        (got["value"].clone(), got["version"].as_u64().unwrap_or(0))
    };
    let run = |argv: &Value| -> Result<String, String> {
        let made = call(
            "terminal.run",
            json!({
                "argv": argv, "cwd": spawn.cwd, "env": spawn.env,
                "keep": true, "no_parent": true,
            }),
        )?;
        Ok(made["address"].as_str().unwrap_or_default().to_string())
    };
    let reply = match command {
        "pane.split" => {
            let pane = args["pane"].as_str().ok_or("no pane")?;
            let axis = match args["direction"].as_str() {
                Some("right") => "row",
                Some("down") => "column",
                other => return Err(format!("bad direction {other:?}")),
            };
            if find_block(&doc, pane).is_none() {
                return Err(format!("no pane \"{pane}\""));
            }
            let terminal = run(&args["argv"])?;
            let new = fresh_id(&doc, "p");
            split(&mut doc, pane, axis, block(&new, &terminal));
            // it takes its tab's focus, without showing its tab
            let (_, tab) = home_of(&doc, &new).unwrap();
            focus.of_tab.insert(tab, new.clone());
            json!({ "pane": new, "terminal": terminal })
        }
        "layout.resize" => {
            let id = args["id"].as_str().ok_or("no id")?;
            let node = sized(&mut doc, id).ok_or(format!("no node \"{id}\""))?;
            // as the app: a weight, else pixels, else nothing changes
            if let Some(weight) = args["weight"].as_f64() {
                node["size"] = json!({ "weight": weight });
            } else if let Some(px) = args["px"].as_f64() {
                node["size"] = json!({ "px": px });
            }
            json!({ "ok": true })
        }
        "pane.focus" => {
            let pane = args["pane"].as_str().ok_or("no pane")?;
            let (_, tab) = home_of(&doc, pane).ok_or(format!("no pane \"{pane}\""))?;
            // its tab shown, if it wasn't
            focus.shown = Some(tab.clone());
            focus.of_tab.insert(tab, pane.to_string());
            json!({ "ok": true })
        }
        "pane.swap" => {
            let pane = args["pane"].as_str().ok_or("no pane")?;
            swap(
                &mut doc,
                pane,
                args["direction"].as_str().unwrap_or_default(),
            );
            json!({ "ok": true })
        }
        "tab.new" => {
            let space = args["space"].as_str().ok_or("no space")?;
            let at = doc["spaces"]
                .as_array()
                .and_then(|s| s.iter().position(|s| s["id"] == space))
                .ok_or(format!("no space \"{space}\""))?;
            // a bare tab holds the login shell
            let terminal = run(&json!(["/bin/sh"]))?;
            let (tab, pane) = (fresh_id(&doc, "tb"), fresh_id(&doc, "p"));
            let root = json!({ "type": "row", "id": tab, "children": [block(&pane, &terminal)] });
            doc["spaces"][at]["tabs"]
                .as_array_mut()
                .unwrap()
                .push(json!({ "id": tab, "name": "", "root": root }));
            // `focus: false`: the shown tab stays
            focus.of_tab.insert(tab.clone(), pane);
            json!({ "space": space, "tab": tab, "terminal": terminal })
        }
        other => {
            return Err(format!(
                "unknown command \"{other}\": see herdr-app commands"
            ));
        }
    };
    call(
        "doc.set",
        json!({ "name": "herdr-app", "value": doc, "version": version }),
    )?;
    write_status(&spawn.dir, &doc, focus);
    Ok(reply)
}

/// A block of the doc: pane `pane` showing terminal `terminal`.
fn block(pane: &str, terminal: &str) -> Value {
    json!({ "type": "block", "id": pane, "content": { "terminal": terminal } })
}

/// The doc of one space, `sp1`, of one tab, `tb1`, its one pane `p1`
/// showing terminal `terminal`, as the app writes a window's first.
fn doc_of(terminal: &str) -> Value {
    let root = json!({ "type": "row", "id": "tb1", "children": [block("p1", terminal)] });
    json!({ "spaces": [{ "id": "sp1", "name": "test", "tabs": [
        { "id": "tb1", "name": "", "root": root },
    ] }] })
}

/// An id starting `prefix` that `doc` doesn't use yet.
fn fresh_id(doc: &Value, prefix: &str) -> String {
    let text = doc.to_string();
    (1..)
        .map(|n| format!("{prefix}{n}"))
        .find(|id| !text.contains(&format!("\"{id}\"")))
        .unwrap()
}

/// Every node of `doc`'s tabs, depth first, with the path of indexes to
/// it: a space's, a tab's, then a child's at each level.
fn nodes(doc: &Value) -> Vec<(Vec<usize>, Value)> {
    fn walk(node: &Value, path: Vec<usize>, out: &mut Vec<(Vec<usize>, Value)>) {
        out.push((path.clone(), node.clone()));
        for (i, child) in node["children"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            let mut deeper = path.clone();
            deeper.push(i);
            walk(child, deeper, out);
        }
    }
    let mut out = Vec::new();
    for (s, space) in doc["spaces"].as_array().into_iter().flatten().enumerate() {
        for (t, tab) in space["tabs"].as_array().into_iter().flatten().enumerate() {
            walk(&tab["root"], vec![s, t], &mut out);
        }
    }
    out
}

/// The path to block `pane`, as [`nodes`] gives it.
fn find_block(doc: &Value, pane: &str) -> Option<Vec<usize>> {
    nodes(doc)
        .into_iter()
        .find(|(_, n)| n["type"] == "block" && n["id"] == pane)
        .map(|(path, _)| path)
}

/// The node of `doc`'s tabs with id `id`, a pane or a split, for its size.
fn sized<'a>(doc: &'a mut Value, id: &str) -> Option<&'a mut Value> {
    let path = nodes(doc)
        .into_iter()
        .find(|(path, n)| n["id"] == id && path.len() > 2)
        .map(|(path, _)| path)?;
    Some(node_at(doc, &path))
}

/// The node at `path` in `doc`.
fn node_at<'a>(doc: &'a mut Value, path: &[usize]) -> &'a mut Value {
    let mut node = &mut doc["spaces"][path[0]]["tabs"][path[1]]["root"];
    for &i in &path[2..] {
        node = &mut node["children"][i];
    }
    node
}

/// Splits pane `pane` of `doc` along `axis`, `new` after it, as the app
/// does: within its parent, halving its weight, if that runs along
/// `axis`; else in a new split in its place, which takes its size.
fn split(doc: &mut Value, pane: &str, axis: &str, mut new: Value) {
    let path = find_block(doc, pane).unwrap();
    let (at, index) = (&path[..path.len() - 1], path[path.len() - 1]);
    let id = fresh_id(doc, "s");
    let parent = node_at(doc, at);
    if path.len() > 2 && parent["type"] == axis {
        let origin = &mut parent["children"][index];
        let weight = origin["size"]["weight"].as_f64().unwrap_or(1.0) / 2.0;
        origin["size"] = json!({ "weight": weight });
        new["size"] = json!({ "weight": weight });
        parent["children"]
            .as_array_mut()
            .unwrap()
            .insert(index + 1, new);
        return;
    }
    let origin = node_at(doc, &path);
    let size = origin.as_object_mut().unwrap().remove("size");
    let mut wrapped = json!({ "type": axis, "id": id, "children": [origin.clone(), new] });
    if let Some(size) = size {
        wrapped["size"] = size;
    }
    *origin = wrapped;
}

/// Swaps pane `pane` of `doc` with its neighbour toward `direction`, if
/// its parent runs that way and it has one.
fn swap(doc: &mut Value, pane: &str, direction: &str) {
    let path = find_block(doc, pane).unwrap();
    let (at, index) = (&path[..path.len() - 1], path[path.len() - 1]);
    let (axis, back) = match direction {
        "left" => ("row", true),
        "right" => ("row", false),
        "up" => ("column", true),
        _ => ("column", false),
    };
    let parent = node_at(doc, at);
    let children = parent["children"].as_array_mut().unwrap();
    let other = if back {
        index.checked_sub(1)
    } else {
        Some(index + 1)
    };
    if let Some(other) = other.filter(|&o| o < children.len())
        && parent["type"] == axis
    {
        parent["children"]
            .as_array_mut()
            .unwrap()
            .swap(index, other);
    }
}

/// The weight of the block of `doc` showing terminal `terminal`: 1 where
/// it has no size, as the app counts it.
fn weight_of(doc: &Value, terminal: &str) -> f64 {
    let (_, block) = nodes(doc)
        .into_iter()
        .find(|(_, n)| n["type"] == "block" && n["content"]["terminal"] == terminal)
        .unwrap_or_else(|| panic!("no block shows {terminal}: {doc}"));
    block["size"]["weight"].as_f64().unwrap_or(1.0)
}

/// The terminals a tab's blocks show, in the doc's order: each tab's, by
/// tab id.
fn tabs_of(doc: &Value) -> Vec<(String, Vec<String>)> {
    let mut tabs = Vec::new();
    for space in doc["spaces"].as_array().into_iter().flatten() {
        for tab in space["tabs"].as_array().into_iter().flatten() {
            let shown: Vec<String> = nodes(&json!({ "spaces": [{ "tabs": [tab] }] }))
                .into_iter()
                .filter(|(_, n)| n["type"] == "block")
                .map(|(_, n)| n["content"]["terminal"].as_str().unwrap().to_string())
                .collect();
            tabs.push((tab["id"].as_str().unwrap().to_string(), shown));
        }
    }
    tabs
}

/// `provider builtin herdr-app CAPABILITY`, as a self-attach in a
/// terminal of `core` runs it: the core's socket, and a `PATH` finding
/// `window`'s `herdr-app` alone.
fn capability(core: &HcCore, window: &FakeWindow, cap: &str) -> std::process::Command {
    let up = NAME.to_ascii_uppercase();
    let mut cmd = provider_builtin(&["herdr-app", cap]);
    cmd.env(format!("{up}_PROTOCOL"), "1")
        .env(format!("{up}_CAPABILITY"), cap)
        .env("HC_TERMINAL_SOCKET", &core.socket)
        .env("HERDR_APP_HOME", window.bin())
        .env("PATH", window.bin())
        .env("HOME", core.dir.join("home"))
        .stdin(Stdio::null());
    cmd
}

#[test]
fn open_beside_splits_the_origins_pane_running_the_attach_its_keep_off() {
    if !have_hc() {
        return;
    }
    let core = HcCore::start("beside");
    let window = FakeWindow::start(&core, &core.dir, &[]);
    let up = NAME.to_ascii_uppercase();
    // the new pane first along the tab's one split, or second
    for (direction, first) in [
        ("right", false),
        ("left", true),
        ("down", false),
        ("up", true),
    ] {
        let origin = core.run(IDLE, &core.dir, &[]);
        window.show(&doc_of(&origin));
        let out = capability(&core, &window, "open_beside")
            .env(format!("{up}_ORIGIN"), &origin)
            .env(format!("{up}_DIRECTION"), direction)
            .env(format!("{up}_RATIO"), "0.3")
            .env(format!("{up}_ATTACH"), "/bin/sleep 100000")
            .env(format!("{up}_TITLE"), "t")
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(0),
            "{direction}: {}",
            text(&out.stderr)
        );
        assert!(out.stderr.is_empty(), "{direction}: {}", text(&out.stderr));
        let new = text(&out.stdout).trim().to_string();
        let record = core.terminal(&new);
        assert_eq!(record["state"], "live", "{direction}: {record}");
        assert_eq!(
            record["argv"],
            json!(["/bin/sleep", "100000"]),
            "{direction}"
        );
        // the core gives it no shell again once it's lost
        assert_eq!(record["keep"], false, "{direction}: {record}");
        let order = if first {
            [new.clone(), origin.clone()]
        } else {
            [origin.clone(), new.clone()]
        };
        let doc = core.doc().0;
        assert_eq!(
            tabs_of(&doc),
            [("tb1".to_string(), order.to_vec())],
            "{direction}"
        );
        // RATIO is the new pane's share of the weight the pair has
        let (theirs, ours) = (weight_of(&doc, &new), weight_of(&doc, &origin));
        let share = theirs / (theirs + ours);
        assert!((share - 0.3).abs() < 1e-3, "{direction}: {share}: {doc}");
        core.call("terminal.kill", json!({ "terminal": new }));
        core.call("terminal.kill", json!({ "terminal": origin }));
    }
    let swaps: Vec<Value> = window
        .asked()
        .into_iter()
        .filter(|(c, _)| c == "pane.swap")
        .map(|(_, args)| args["direction"].clone())
        .collect();
    assert_eq!(swaps, [json!("left"), json!("up")]);
}

#[test]
fn open_tab_page_makes_a_tab_in_the_origins_space_of_the_attach_alone_its_keep_off() {
    if !have_hc() {
        return;
    }
    let core = HcCore::start("tabpage");
    let window = FakeWindow::start(&core, &core.dir, &[]);
    let origin = core.run(IDLE, &core.dir, &[]);
    window.show(&doc_of(&origin));
    let up = NAME.to_ascii_uppercase();
    let out = capability(&core, &window, "open_tab_page")
        .env(format!("{up}_ORIGIN"), &origin)
        .env(format!("{up}_ATTACH"), "/bin/sleep 100000")
        .env(format!("{up}_TITLE"), "t")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(out.stderr.is_empty(), "{}", text(&out.stderr));
    let new = text(&out.stdout).trim().to_string();
    let record = core.terminal(&new);
    assert_eq!(record["state"], "live", "{record}");
    assert_eq!(record["argv"], json!(["/bin/sleep", "100000"]));
    assert_eq!(record["keep"], false, "{record}");

    // a bare tab in the origin's space, not shown, the attach split in
    let asked = window.asked();
    assert_eq!(asked[0].0, "tab.new");
    assert_eq!(asked[0].1, json!({ "focus": false, "space": "sp1" }));
    let tabs = tabs_of(&core.doc().0);
    assert_eq!(tabs[0], ("tb1".to_string(), vec![origin.clone()]));
    let (tab, shown) = &tabs[1];
    let shell = &shown[0];
    assert_eq!(shown, &[shell.clone(), new.clone()], "tab {tab}");
    // its first shell killed: the attach is left alone in it
    let record = core.terminal(shell);
    assert_eq!(record["state"], "finished", "{record}");
    assert_eq!(record["reason"], "killed", "{record}");
}

#[test]
fn in_a_pane_a_split_opens_a_pane_running_the_attach_and_close_kills_it() {
    if !have_nvim() || !have_hc() {
        return;
    }
    let core = HcCore::start("live");
    let tmp = core.dir.join("d");
    std::fs::create_dir(&tmp).unwrap();
    let bin = core.dir.join("app");
    let env = [
        (
            neopane::daemon::dir::tmpdir_var(),
            tmp.as_os_str().to_owned(),
        ),
        ("XDG_CONFIG_HOME".into(), tmp.as_os_str().to_owned()),
        ("XDG_STATE_HOME".into(), tmp.as_os_str().to_owned()),
        ("PATH".into(), path_with(&bin)),
        ("HERDR_APP_HOME".into(), bin.clone().into()),
    ];
    let env: Vec<(&str, &OsStr)> = env
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_os_str()))
        .collect();
    let window = FakeWindow::start(&core, &tmp, &env);
    assert_eq!(window.bin(), bin);
    let exe = exe();
    let origin = core.run(&[exe.to_str().unwrap(), "--name", "work"], &tmp, &env);
    window.show(&doc_of(&origin));
    let sock = base_of(&tmp).join("work/nvim.sock");
    // ends the daemon as it drops, before the window and the core
    let _ending = Ending {
        sock: sock.clone(),
        helpers: Vec::new(),
        tmp: tmp.clone(),
    };
    let log = || std::fs::read_to_string(base_of(&tmp).join("work/log")).unwrap_or_default();
    let status = || json(&under(&tmp, &["status", "--json", "--name", "work"]));

    until_expr(&sock, "1", |_| true).expect("work's Neovim never answered");
    let s = until(|s: &Value| s["provider"] == "herdr-app", status);
    assert_eq!(s["provider"], "herdr-app", "{}", log());

    remote_expr(&sock, "execute('vsplit')").unwrap();
    let s = until(|s: &Value| s["panes"] == 2, status);
    assert_eq!(s["panes"], 2, "its attach never came: {}", log());
    // swapped to the origin's left, maybe after the attach came
    let left = |t: &Vec<(String, Vec<String>)>| {
        t.len() == 1 && t.first().and_then(|(_, shown)| shown.get(1)) == Some(&origin)
    };
    let tabs = until(left, || tabs_of(&core.doc().0));
    let [(_, shown)] = tabs.as_slice() else {
        panic!("{tabs:?}");
    };
    assert_eq!(shown.len(), 2, "{tabs:?}");
    assert_eq!(shown[1], origin, "{tabs:?}");
    let new = shown[0].clone();
    let record = core.terminal(&new);
    assert!(
        record["argv"].to_string().contains("\"attach\""),
        "{record}"
    );
    assert_eq!(record["keep"], false, "{record}");

    remote_expr(&sock, "execute('close')").unwrap();
    let s = until(|s: &Value| s["panes"] == 1, status);
    assert_eq!(s["panes"], 1, "{}", log());
    let record = until(|r: &Value| r["state"] == "finished", || core.terminal(&new));
    assert_eq!(record["state"], "finished", "{record}");
}
