//! `qx setup claude --fast-hooks`: Claude Code hooks without Git Bash.
//!
//! Claude Code runs a hook whose JSON entry has no `args` ("shell form") as
//! `bash.exe -c "<command>"`, which costs a Git Bash start on every hook run. The exec form
//! (`command` + `args`) starts the program directly. This module turns the shell-form hooks
//! whose command a shell would not change into exec form; everything else is left alone.
//!
//! A trailing `|| exit 0` (or `|| true`) means "never block the tool call": direct exec cannot
//! say that, so those hooks run through `qx hook exec`, which exits 0 whatever the program does.

use std::ops::Range;
use std::path::{Path, PathBuf};

/// How a shell-form hook runs once it is converted.
#[derive(Debug, PartialEq)]
pub struct Conversion {
    /// The new `command`: the program itself, or qx when the hook needs `qx hook exec`.
    pub command: String,
    pub args: Vec<String>,
    /// The program the hook starts (an absolute path), for the report line.
    pub program: String,
    /// Whether `command` is qx, so the file points at an exe that must exist.
    pub wrapper: bool,
}

/// One shell-form hook in the settings file, and what converting it would do.
#[derive(Debug)]
pub struct Hook {
    pub event: String,
    pub matcher: String,
    pub command: String,
    /// The `"command"` member's bytes, from its key through its value.
    member: Range<usize>,
    pub verdict: Result<Conversion, &'static str>,
}

impl Hook {
    /// `PreToolUse[Bash]`: the event and its matcher, empty when the group has none.
    pub fn label(&self) -> String {
        todo!()
    }
}

/// The program a hook's first word names, as an absolute path to something that starts without a
/// shell, or `None`.
pub fn resolve_program(word: &str) -> Option<PathBuf> {
    todo!()
}

/// The exec form of a shell-form `command`, or why a shell has to keep it.
pub fn convert_command(
    command: &str,
    qx: &Path,
    resolve: &dyn Fn(&str) -> Option<PathBuf>,
) -> Result<Conversion, &'static str> {
    todo!()
}

/// Every shell-form hook in the settings `text`, in file order.
pub fn scan(text: &str, qx: &Path, resolve: &dyn Fn(&str) -> Option<PathBuf>) -> Result<Vec<Hook>, String> {
    todo!()
}

/// `text` with every convertible hook in exec form; the other bytes are the ones they were.
pub fn rewrite(text: &str, hooks: &[Hook]) -> String {
    todo!()
}

/// Where Claude Code keeps the hooks `qx setup claude` already edits.
pub fn settings_file(p: &super::Paths) -> PathBuf {
    todo!()
}

/// Convert the shell-form hooks in `file`; one report line per converted hook. `dry` writes nothing.
pub fn convert_file(
    file: &Path,
    qx: &Path,
    resolve: &dyn Fn(&str) -> Option<PathBuf>,
    dry: bool,
) -> Result<Vec<String>, String> {
    todo!()
}

/// `qx setup claude --fast-hooks [--dry-run]`.
pub fn run(paths: &super::Paths, dry: bool) -> i32 {
    todo!()
}

#[cfg(test)]
mod tests {
    use super::*;

    const QX: &str = r"C:\qx\qx.exe";

    /// A fixed PATH: the table tests do not depend on what this machine has installed.
    fn fake(word: &str) -> Option<PathBuf> {
        match word {
            "rtk" => Some(r"C:\bin\rtk.exe".into()),
            "node" => Some(r"C:\bin\node.exe".into()),
            "x" => Some(r"C:\bin\x.exe".into()),
            "npx" => Some(r"C:\bin\npx.cmd".into()),
            w if w.starts_with("C:/") && w.ends_with(".exe") => Some(w.into()),
            _ => None,
        }
    }

    fn convert(command: &str) -> Result<Conversion, &'static str> {
        convert_command(command, Path::new(QX), &fake)
    }

    fn words(c: &Conversion) -> Vec<&str> {
        c.args.iter().map(String::as_str).collect()
    }

    #[test]
    fn a_plain_command_runs_directly() {
        let c = convert("rtk hook claude").unwrap();
        assert_eq!((c.command.as_str(), words(&c), c.wrapper), (r"C:\bin\rtk.exe", vec!["hook", "claude"], false));
        assert_eq!(c.program, r"C:\bin\rtk.exe");
        let c = convert(r#""C:/Program Files/nodejs/node.exe" "C:/h/a b.mjs""#).unwrap();
        assert_eq!((c.command.as_str(), words(&c)), ("C:/Program Files/nodejs/node.exe", vec!["C:/h/a b.mjs"]));
    }

    #[test]
    fn never_block_suffix_goes_through_the_wrapper() {
        for command in [
            r#"node "C:/x/y.cjs" pre-bash || exit 0"#,
            r#"node "C:/x/y.cjs" pre-bash || true"#,
            "node \"C:/x/y.cjs\" pre-bash || exit 0 \t ",
        ] {
            let c = convert(command).unwrap();
            assert_eq!(c.command, QX, "{command}");
            assert_eq!(
                words(&c),
                ["hook", "exec", "--", r"C:\bin\node.exe", "C:/x/y.cjs", "pre-bash"],
                "{command}"
            );
            assert!(c.wrapper);
            assert_eq!(c.program, r"C:\bin\node.exe");
        }
        let c = convert("x || true").unwrap();
        assert_eq!(words(&c), ["hook", "exec", "--", r"C:\bin\x.exe"]);
        // Only the exact suffix means "never block"; any other `||` is the shell's.
        assert_eq!(convert("x ||  true").unwrap_err(), "uses ||");
        assert_eq!(convert("x || exit 1").unwrap_err(), "uses ||");
    }

    #[test]
    fn quotes_group_words_and_keep_their_text() {
        let c = convert(r#"rtk 'a $b' "c \"d\" \\ e" "" plain"#).unwrap();
        assert_eq!(words(&c), ["a $b", r#"c "d" \ e"#, "", "plain"]);
        let c = convert(r#"rtk a"b c"d"#).unwrap();
        assert_eq!(words(&c), ["ab cd"]);
        let c = convert("rtk\ta   b").unwrap();
        assert_eq!(words(&c), ["a", "b"]);
    }

    #[test]
    fn what_a_shell_would_change_is_left_alone() {
        let cases: &[(&str, &str)] = &[
            ("rtk $HOME", "uses $VAR"),
            (r#"rtk "$HOME""#, "uses $VAR"),
            (r#"rtk "${CLAUDE_PLUGIN_ROOT}/hook.mjs""#, "uses $VAR"),
            ("rtk $(x)", "command substitution"),
            ("rtk `x`", "backticks"),
            (r#"rtk "`x`""#, "backticks"),
            ("rtk a | x", "pipe"),
            ("rtk a || x", "uses ||"),
            ("rtk a; x", "uses ;"),
            ("rtk a && x", "uses &"),
            ("rtk a & x", "uses &"),
            ("rtk > f", "redirect"),
            ("rtk < f", "redirect"),
            ("~/bin/x", "uses ~"),
            ("rtk *.json", "glob"),
            ("rtk a?", "glob"),
            ("rtk [a]", "glob"),
            ("rtk {a,b}", "braces"),
            ("rtk (a)", "parens"),
            ("rtk a # b", "comment"),
            (r"rtk a\ b", "backslash"),
            (r#"rtk "C:\x""#, "backslash"),
            (r#"rtk "oops"#, "unbalanced quote"),
            ("rtk 'oops", "unbalanced quote"),
            ("rtk a\nrtk b", "multi-line"),
            ("", "empty command"),
            ("   ", "empty command"),
            ("|| exit 0", "empty command"),
            (r#""" a"#, "empty program"),
            ("nope a", "program not found"),
            ("npx tsc", "program is not an .exe"),
            ("rtk 'a || exit 0", "unbalanced quote"),
        ];
        for (command, reason) in cases {
            assert_eq!(convert(command).unwrap_err(), *reason, "{command:?}");
        }
    }

    const MIXED: &str = r#"{
  "hooks": {
    "Stop": [
      { "hooks": [
        { "type": "command", "command": "C:\\Windows\\System32\\cmd.exe", "args": ["/d", "/c", "x"] },
        { "type": "command", "command": "node \"C:/x/y.cjs\" stop || exit 0", "timeout": 10 }
      ] }
    ],
    "PreToolUse": [
      { "matcher": "Bash", "hooks": [
        { "type": "command", "command": "rtk hook claude" },
        { "type": "command", "command": "x | rtk", "shell": "bash" },
        { "type": "command", "command": "rtk a | x" },
        { "type": "prompt", "prompt": "rtk hook claude" },
        { "type": "command", "command": 7 }
      ] }
    ]
  }
}"#;

    #[test]
    fn only_shell_form_command_hooks_are_found() {
        let hooks = scan(MIXED, Path::new(QX), &fake).unwrap();
        let seen: Vec<(String, &str, bool)> =
            hooks.iter().map(|h| (h.label(), h.command.as_str(), h.verdict.is_ok())).collect();
        assert_eq!(
            seen,
            [
                ("Stop[]".to_string(), r#"node "C:/x/y.cjs" stop || exit 0"#, true),
                ("PreToolUse[Bash]".to_string(), "rtk hook claude", true),
                ("PreToolUse[Bash]".to_string(), "rtk a | x", false),
            ]
        );
        assert_eq!(hooks[2].verdict.as_ref().unwrap_err(), &"pipe");
        assert!(scan("{}", Path::new(QX), &fake).unwrap().is_empty());
        assert!(scan(r#"{"hooks": []}"#, Path::new(QX), &fake).unwrap().is_empty());
        assert!(scan("{ nope", Path::new(QX), &fake).is_err());
    }

    fn crlf(text: &str) -> String {
        text.replace('\n', "\r\n")
    }

    const FOUR: &str = r#"{
    "model": "opus",
    "hooks": {
        "PreToolUse": [
            {
                "matcher": "Bash",
                "hooks": [
                    {
                        "type": "command",
                        "command": "node \"C:/x/y.cjs\" pre-bash || exit 0",
                        "timeout": 5
                    },
                    { "type": "command", "command": "rtk hook claude" },
                    {
                        "type": "command",
                        "command": "rtk a | x"
                    }
                ]
            }
        ]
    },
    "theme": "dark"
}
"#;

    const FOUR_FAST: &str = r#"{
    "model": "opus",
    "hooks": {
        "PreToolUse": [
            {
                "matcher": "Bash",
                "hooks": [
                    {
                        "type": "command",
                        "command": "C:\\qx\\qx.exe",
                        "args": ["hook", "exec", "--", "C:\\bin\\node.exe", "C:/x/y.cjs", "pre-bash"],
                        "timeout": 5
                    },
                    { "type": "command", "command": "C:\\bin\\rtk.exe", "args": ["hook", "claude"] },
                    {
                        "type": "command",
                        "command": "rtk a | x"
                    }
                ]
            }
        ]
    },
    "theme": "dark"
}
"#;

    #[test]
    fn rewrite_changes_only_the_converted_hooks() {
        for (src, want) in [(FOUR.to_string(), FOUR_FAST.to_string()), (crlf(FOUR), crlf(FOUR_FAST))] {
            let hooks = scan(&src, Path::new(QX), &fake).unwrap();
            let out = rewrite(&src, &hooks);
            assert_eq!(out, want);
            let (old, new): (serde_json::Value, serde_json::Value) =
                (serde_json::from_str(&src).unwrap(), serde_json::from_str(&out).unwrap());
            assert_eq!((&old["model"], &old["theme"]), (&new["model"], &new["theme"]));
            assert_eq!(old["hooks"]["PreToolUse"][0]["hooks"][2], new["hooks"]["PreToolUse"][0]["hooks"][2]);
            assert_eq!(new["hooks"]["PreToolUse"][0]["hooks"][0]["timeout"], 5);
            // Converted once, there is nothing left to convert.
            let again = scan(&out, Path::new(QX), &fake).unwrap();
            assert_eq!(again.iter().filter(|h| h.verdict.is_ok()).count(), 0);
        }
    }

    #[test]
    fn rewrite_keeps_comments_and_trailing_commas_and_compact_style() {
        let src = "{\n  // mine\n  \"hooks\": {\"Stop\": [{\"hooks\": [{\"type\":\"command\",\"command\":\"rtk x\",},],},],},\n}\n";
        let hooks = scan(src, Path::new(QX), &fake).unwrap();
        let out = rewrite(src, &hooks);
        assert_eq!(
            out,
            "{\n  // mine\n  \"hooks\": {\"Stop\": [{\"hooks\": [{\"type\":\"command\",\"command\":\"C:\\\\bin\\\\rtk.exe\",\"args\":[\"x\"],},],},],},\n}\n"
        );
    }

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("qx-fasthooks-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_dry_run_writes_nothing_and_the_backup_is_made_once() {
        let dir = temp("file");
        let file = dir.join("settings.json");
        let qx = dir.join("qx.exe");
        std::fs::write(&qx, b"x").unwrap();
        std::fs::write(&file, FOUR).unwrap();

        let dry = convert_file(&file, &qx, &fake, true).unwrap();
        assert_eq!(dry.len(), 2);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), FOUR);
        assert!(!dir.join("settings.json.qx-bak").exists());

        let lines = convert_file(&file, &qx, &fake, false).unwrap();
        assert_eq!(lines, dry);
        assert_eq!(
            lines[1],
            r#"claude: hook PreToolUse[Bash]: rtk hook claude -> exec C:\bin\rtk.exe"#
        );
        assert!(lines[0].starts_with(r#"claude: hook PreToolUse[Bash]: node "C:/x/y.cjs" pre-bash || exit 0 -> exec "#), "{lines:?}");
        let converted = std::fs::read_to_string(&file).unwrap();
        assert_ne!(converted, FOUR);
        assert_eq!(std::fs::read_to_string(dir.join("settings.json.qx-bak")).unwrap(), FOUR);

        // Nothing left: no write, and a hook added later does not replace the user's first backup.
        assert!(convert_file(&file, &qx, &fake, false).unwrap().is_empty());
        let later = converted.replace("rtk a | x", "rtk b");
        std::fs::write(&file, &later).unwrap();
        assert_eq!(convert_file(&file, &qx, &fake, false).unwrap().len(), 1);
        assert_eq!(std::fs::read_to_string(dir.join("settings.json.qx-bak")).unwrap(), FOUR);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_wrapper_needs_qx_to_exist_a_missing_file_is_nothing() {
        let dir = temp("missing");
        let file = dir.join("settings.json");
        assert!(convert_file(&file, &dir.join("qx.exe"), &fake, false).unwrap().is_empty());
        std::fs::write(&file, FOUR).unwrap();
        let err = convert_file(&file, &dir.join("qx.exe"), &fake, false).unwrap_err();
        assert!(err.contains("qx deploy"), "{err}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), FOUR);
        assert!(convert_file(&file, &dir.join("qx.exe"), &fake, true).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_file_is_the_one_qx_setup_edits() {
        let p = super::super::Paths::from_lookup(|k| (k == "USERPROFILE").then(|| r"C:\u".into()));
        assert_eq!(settings_file(&p), PathBuf::from(r"C:\u\.claude\settings.json"));
        let q = super::super::Paths::from_lookup(|k| match k {
            "USERPROFILE" => Some(r"C:\u".into()),
            "CLAUDE_CONFIG_DIR" => Some(r"D:\cfg".into()),
            _ => None,
        });
        assert_eq!(settings_file(&q), PathBuf::from(r"D:\cfg\settings.json"));
    }
}
