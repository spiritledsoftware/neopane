use std::ffi::OsString;

use super::*;

fn args(line: &str) -> Vec<OsString> {
    line.split_whitespace().map(OsString::from).collect()
}

fn started(line: &str) -> Start {
    match parse(&args(line)) {
        Ok(Command::Start(start)) => start,
        other => panic!("{line}: {other:?}"),
    }
}

fn files(line: &str) -> Vec<OsString> {
    started(line).reading.files
}

#[test]
fn neovims_arguments_are_read_by_neovims_rules() {
    let none: Vec<OsString> = vec![];
    for (line, want) in [
        // u takes the next word
        ("-nu x", none.clone()),
        // c takes the rest of its word
        ("-cq", none.clone()),
        ("-c q f", args("f")),
        // q takes the next word, even an option
        ("-q -n g.txt", args("g.txt")),
        ("-q", none.clone()),
        ("-qerrs.txt f", args("f")),
        // S takes no word that starts with -
        ("-S -n", none.clone()),
        ("-S s.vim f", args("f")),
        ("-S", none.clone()),
        ("-V9log", none.clone()),
        ("-V1 f", args("f")),
        ("-op", none.clone()),
        ("-o2 a b", args("a b")),
        ("-w80 f", args("f")),
        ("-w out f", args("f")),
        ("-t main f", args("f")),
        ("-tmain f", args("f")),
        ("-s script f", args("f")),
        ("-e f", args("f")),
        // after --, every word is a file
        ("-- +3 -x", args("+3 -x")),
        ("--cmd -x f", args("f")),
        ("--CMD -x f", args("f")),
        ("--startuptime t.log f", args("f")),
        ("--clean f", args("f")),
        ("+3 f", args("f")),
        // our options as the values of Neovim's
        ("-c --name f", args("f")),
        ("-u --detach", none.clone()),
    ] {
        assert_eq!(files(line), want, "{line}");
        assert_eq!(started(line).nvim_args, args(line), "{line}");
    }
}
