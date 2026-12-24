use super::*;

#[test]
fn grep_clips_long_multibyte_lines_on_a_char_boundary() {
    // 3-byte chars: byte 500 falls inside one.
    let raw = (1..=3)
        .map(|n| format!("src/a.rs:{n}:{}", "€".repeat(400)))
        .collect::<Vec<_>>()
        .join("\n");
    let (out, _, _) = grep(&raw, &Names::default()).unwrap();
    assert!(out.contains('…'));
}

#[test]
fn grep_states_the_total_match_count() {
    let raw = "src/a.rs:12:let x = 1;\nsrc/a.rs:40:let y = 2;\nsrc/b.rs:7:fn z() {}\n";
    let (out, _, _) = grep(raw, &Names::default()).unwrap();
    assert!(out.starts_with("3 matches in 2 files\n"), "{out}");
}

#[test]
fn grep_groups_by_file() {
    let raw = "src/a.rs:12:let x = 1;\nsrc/a.rs:40:let y = 2;\nsrc/b.rs:7:fn z() {}\n";
    let (out, _, _) = grep(raw, &Names::default()).unwrap();
    assert_eq!(out.matches("src/a.rs").count(), 1);
    assert!(out.contains("\n12:let x = 1;\n"), "{out}");
    assert!(out.contains("src/b.rs\n7:fn z() {}\n"), "{out}");
}

#[test]
fn grep_caps_per_file_without_dropping_later_files() {
    let mut raw = String::new();
    for i in 1..=40 {
        raw.push_str(&format!("big.rs:{i}:hit {i}\n"));
    }
    raw.push_str("late.rs:3:needle\nlate2.rs:9:needle\n");
    let (out, hidden, clipped) = grep(&raw, &Names::default()).unwrap();
    assert!(clipped && hidden == 15, "{out}");
    assert!(out.contains("big.rs (25 of 40)") && out.contains("\nlate.rs\n3:needle\n") && out.contains("9:needle"), "{out}");
    // The cap counts file names too, so the digest stays under the 400-line bound that would cut its middle.
    let many: String = (0..400).map(|i| format!("f{i}.rs:1:x\n")).collect();
    let (out, hidden, _) = grep(&many, &Names::default()).unwrap();
    assert_eq!(hidden, 400 - GREP_LINES / 2);
    assert!(out.contains(&format!("\nf{}.rs\n1:x\n[qx] +{hidden} more files with matches (cap reached)\n", GREP_LINES / 2 - 1)), "{out}");
    assert!(out.lines().count() < 400, "{out}");
}

#[test]
fn grep_leaves_context_binary_and_separator_output_to_generic_compaction() {
    let m = "a.txt:1:foo\na.txt:2:foo\nb.txt:3:foo\n";
    assert!(grep(m, &Names::default()).is_some());
    for extra in ["a.txt-4-context line\n", "Binary file c.bin matches\n", "--\n"] {
        let raw = format!("{m}{extra}");
        // `--` alone is a harmless group separator; context and binary lines would be dropped silently
        assert_eq!(grep(&raw, &Names::default()).is_some(), extra == "--\n", "{extra:?}");
    }
}

#[test]
fn grep_groups_rg_output_without_line_numbers() {
    let raw = "src\\a.rs:let x = 1; // a: b\nsrc\\a.rs:let y = 2;\nC:\\w\\b.rs:fn z() {}\nsrc\\a.rs:  \n";
    let (out, _, _) = grep(raw, &Names::default()).unwrap();
    assert_eq!(out.matches("src\\a.rs\n").count(), 1, "{out}");
    assert!(out.contains("  let x = 1; // a: b") && out.contains("C:\\w\\b.rs\n  fn z() {}\n"), "{out}");
    // `grep -c` / `-l` / prose are not matches
    assert!(split_match("src/a.rs:12").is_none() && split_match("src/a.rs").is_none());
    assert!(split_match("note: build failed").is_none() && split_match("é:é").is_none());
}

#[test]
fn a_timestamp_in_bare_grep_output_is_not_a_line_number() {
    let (p, n, c) = split_match("a.log:2024-01-01 12:30:45 ERROR x").unwrap();
    assert_eq!((p, n, c), ("a.log", "", "2024-01-01 12:30:45 ERROR x"));
    let raw: String = (0..100).map(|i| format!("logs/app.log:2024-01-01 12:{:02}:45 ERROR x\n", i % 60)).collect();
    let (out, _, _) = grep(&raw, &Names::default()).unwrap();
    assert!(out.contains("logs/app.log (25 of 100)") && !out.contains(".log:2024-01-01 12"), "{out}");
}

#[test]
fn a_bare_timestamp_is_not_a_grep_location() {
    assert!(split_match("2024-01-01 12:30:45 ERROR x").is_none());
    let raw: String = (0..60).map(|i| format!("2024-01-01 12:{i:02}:45 ERROR x\n")).collect();
    assert!(grep(&raw, &Names::default()).is_none_or(|(o, _, _)| !o.contains("2024-01-01 12 (")));
    // a path with a space and a separator is still a path
    assert_eq!(split_match("My Docs/a.txt:3:x").map(|m| m.0), Some("My Docs/a.txt"));
}

#[test]
fn windows_paths_parse() {
    let (p, n, c) = split_match(r"C:\src\a.rs:12:hello: world").unwrap();
    assert_eq!(p, r"C:\src\a.rs");
    assert_eq!(n, "12");
    assert_eq!(c, "hello: world");
}

#[test]
fn grep_drops_the_indentation_of_a_match_but_keeps_its_line_number() {
    let raw = "src/a.rs:12:        let x = 1;\nsrc/a.rs:40:\tlet y = 2;\nsrc/b.rs:7:    fn z() {}\n";
    let (out, _, _) = grep(raw, &Names::default()).unwrap();
    assert!(out.contains("\n12:let x = 1;\n") && out.contains("\n40:let y = 2;\n") && out.contains("\n7:fn z() {}\n"), "{out}");
}

#[test]
fn grep_shows_the_same_text_of_one_file_once_with_every_line_number() {
    let raw = "src/a.rs:3:fn twin() {\nsrc/a.rs:9:let x = 1;\nsrc/a.rs:20:    fn twin() {\nsrc/b.rs:4:fn twin() {\nsrc/a.rs:31:fn twin() {\n";
    let (out, hidden, clipped) = grep(raw, &Names::default()).unwrap();
    assert_eq!(out, "5 matches in 2 files\nsrc/a.rs\n3,20,31:fn twin() { (x3)\n9:let x = 1;\nsrc/b.rs\n4:fn twin() {\n");
    assert!(hidden == 0 && !clipped);
    // Without line numbers only a repeat right after its twin folds: a line between them keeps the order.
    let (out, _, _) = grep("a.txt:dup\na.txt:dup\na.txt:other\na.txt:dup\n", &Names::default()).unwrap();
    assert_eq!(out, "4 matches in 1 files\na.txt\n  dup (x2)\n  other\n  dup\n");
}

#[test]
fn a_search_hit_cut_at_500_chars_is_flagged_and_keeps_its_tail() {
    let hit = |n: usize| format!("src/a.rs:{n}:{}needle_here{}", "x".repeat(1215), "y".repeat(300));
    let raw = format!("{}\n{}\nsrc/b.rs:3:short\n", hit(1), hit(2));
    let (out, _, clipped) = grep(&raw, &Names::default()).unwrap();
    assert!(clipped, "a cut hit must make the digest lossy so it is spooled");
    assert!(out.contains(&"x".repeat(200)) && out.contains(&"y".repeat(200)) && out.contains(" … "), "head and tail stay: {out}");
    assert!(out.contains("long lines cut") && !out.contains("full text"), "{out}");
    let d = digest("rg -n needle_here .", &raw, "", 0).unwrap();
    assert!(d.lossy());
}

/// `rg -n` over a Windows tree: `tools\modK\file-F.ts:LINE:  export function ...`, `per_file(f)`
/// matches in each of `files` files.
fn ts_matches(files: usize, per_file: impl Fn(usize) -> usize) -> String {
    let mut raw = String::new();
    for f in 0..files {
        for i in 0..per_file(f) {
            raw.push_str(&format!("tools\\mod{}\\file-{f}.ts:{}:  export function handler{f}x{i}(arg: string): string {{\n", f % 7, 10 * i + 3));
        }
    }
    raw
}

#[test]
fn a_long_grep_groups_by_file_and_counts_every_match_it_cuts() {
    let raw = ts_matches(130, |f| 1 + (f * 7) % 9 + if f % 29 == 0 { 30 } else { 0 });
    let total = raw.lines().count();
    assert!(total > 600, "{total}");
    let d = digest("rg -n handler", &raw, "", 0).unwrap();
    assert_eq!(d.profile, "search");
    let out = &d.stdout;
    assert!(out.starts_with(&format!("{total} matches in 130 files\n")), "{out}");
    // Every file is named once, a capped one with how many of its matches show: 130 names fit the budget.
    let mut shown_by_header = 0;
    for f in 0..130 {
        let path = format!("tools\\mod{}\\file-{f}.ts", f % 7);
        let heads: Vec<&str> = out.lines().filter(|l| *l == path || l.starts_with(&format!("{path} ("))).collect();
        assert_eq!(heads.len(), 1, "{path}\n{out}");
        let n = raw.lines().filter(|l| l.starts_with(&format!("{path}:"))).count();
        shown_by_header += match heads[0].strip_prefix(&format!("{path} (")) {
            Some(rest) => {
                let (kept, of) = rest.trim_end_matches(')').split_once(" of ").unwrap();
                assert_eq!(of.parse::<usize>().unwrap(), n, "{}", heads[0]);
                kept.parse::<usize>().unwrap()
            }
            None => n,
        };
    }
    // Under the 400-line bound: no file is cut out of the middle by compaction.
    assert!(out.lines().count() < 400 && !out.contains("omitted"), "{out}");
    let match_lines = out.lines().filter(|l| l.as_bytes()[0].is_ascii_digit()).count() - 1;
    assert_eq!(match_lines, shown_by_header, "{out}");
    assert!(out.contains(&format!("[qx] match cap reached: {} matches not shown\n", total - match_lines)), "{out}");
    assert!(d.clipped && d.lossy(), "a cut digest must be spooled");
    assert!(out.len() * 2 < raw.len(), "{} of {}", out.len(), raw.len());
}

#[test]
fn a_grep_under_the_caps_keeps_every_match_under_its_file() {
    let raw = ts_matches(60, |f| 1 + f % 8);
    assert!(raw.lines().count() > 250);
    let d = digest("rg -n handler", &raw, "", 0).unwrap();
    assert!(!d.lossy() && d.omitted == 0, "{}", d.stdout);
    for l in raw.lines() {
        let (path, num, text) = split_numbered(l).unwrap();
        let file = d.stdout.split(&format!("{path}\n")).nth(1).expect(path);
        assert!(file.lines().take_while(|x| !x.starts_with("tools\\")).any(|x| x == format!("{num}:{}", text.trim())), "{l}\n{}", d.stdout);
    }
    assert!(d.stdout.len() * 10 < raw.len() * 8, "{} of {}", d.stdout.len(), raw.len());
}

/// A search digest as `(header, lines under it)` per file, in the order printed.
fn search_files(out: &str) -> Vec<(&str, Vec<&str>)> {
    let mut files: Vec<(&str, Vec<&str>)> = Vec::new();
    for l in out.lines().skip(1).filter(|l| !l.starts_with("[qx]")) {
        if l.starts_with("  ") || l.as_bytes()[0].is_ascii_digit() {
            files.last_mut().expect(l).1.push(l);
        } else {
            files.push((l, Vec::new()));
        }
    }
    files
}

#[test]
fn a_search_digest_shows_every_file_before_any_file_shows_a_second_line() {
    let raw: String = (0..30)
        .flat_map(|f| (1..=50).map(move |n| format!("src/mod{f}/file{f}.rs:{n}:    let v{f}_{n} = {n};\n")))
        .collect();
    let d = digest("rg -n let", &raw, "", 0).unwrap();
    assert!(d.stdout.starts_with("1500 matches in 30 files\n"), "{}", d.stdout);
    let files = search_files(&d.stdout);
    assert_eq!(files.len(), 30, "{}", d.stdout);
    let counts: Vec<usize> = files.iter().map(|(_, lines)| lines.len()).collect();
    let (most, least) = (counts.iter().max().unwrap(), counts.iter().min().unwrap());
    assert!(*least >= 1 && most - least <= 1, "lines per file {counts:?}");
    // Files keep their order, each says how many of its 50 matches show, and the trailer adds up.
    for (f, (head, lines)) in files.iter().enumerate() {
        assert_eq!(*head, format!("src/mod{f}/file{f}.rs ({} of 50)", lines.len()), "{}", d.stdout);
        assert_eq!(lines[0], format!("1:let v{f}_1 = 1;"), "a file starts with its first match");
    }
    let shown: usize = counts.iter().sum();
    assert!(d.stdout.contains(&format!("[qx] match cap reached: {} matches not shown\n", 1500 - shown)), "{}", d.stdout);
    assert!(d.clipped && d.lossy());
}

#[test]
fn a_line_that_defines_the_searched_name_comes_first_in_its_file() {
    let mut raw: String = (1..=60).map(|n| format!("src/engine/core.rs:{n}:    foo({n});\n")).collect();
    raw.push_str("src/engine/core.rs:70:pub fn foo(x: u32) -> u32 {\n");
    raw.push_str("src/engine/util.rs:3:    foo(1)\nsrc/engine/util.rs:9:    let y = foo(2);\nsrc/engine/util.rs:12:fn foo() {}\n");
    for label in ["grep -rn foo src", "rg -n 'foo' src", "rg -n \"foo\\(\" src", "rg -n \\bfoo\\b", "grep -rnw foo .", "rg -n -e foo src", "rg -n -g *.rs foo", "grep -rn \"foo\\|bar\" src"] {
        let d = digest(label, &raw, "", 0).unwrap_or_else(|| panic!("{label}"));
        let files = search_files(&d.stdout);
        assert_eq!(files[0].1[0], "70:pub fn foo(x: u32) -> u32 {", "{label}\n{}", d.stdout);
        assert_eq!(files[0].0, "src/engine/core.rs (25 of 61)", "{label}");
        assert_eq!(files[1].1[0], "12:fn foo() {}", "{label}\n{}", d.stdout);
        assert_eq!(files[1].1[1..], ["3:foo(1)", "9:let y = foo(2);"], "{label}: the other lines keep their order");
    }
    // Not a plain name: nothing is a definition, so the file order stays.
    for label in ["rg -n \"fo+\" src", "grep -rn \"foo.*bar\" src", "grep -rn . src"] {
        let d = digest(label, &raw, "", 0).unwrap();
        assert_eq!(search_files(&d.stdout)[0].1[0], "1:foo(1);", "{label}");
    }
}

#[test]
fn definition_shapes_are_language_neutral_and_calls_are_not_definitions() {
    let defs = [
        "def foo(self):",
        "pub(crate) async fn foo<T>(x: T) {",
        "class Foo(Base):",
        "export const foo = () => {",
        "function foo(a, b) {",
        "struct Foo {",
        "interface Foo {",
        "type Foo = u8;",
        "impl Foo {",
        "let foo = 1;",
        "static FOO: u8 = 1;",
        "#define FOO 1",
        "macro_rules! foo {",
        "func foo() {",
        "fun foo() {",
        "let mut foo = 1;",
        "static mut FOO: u8 = 1;",
        "const fn foo() {",
        "pub(in crate::x) unsafe extern \"C\" fn foo() {",
        "export default async function foo() {",
        "public static final class Foo {",
    ];
    for def in defs {
        let raw = format!(
            "src/engine/shape_case.rs:1:    foo(1);\nsrc/engine/shape_case.rs:2:    let r = foo(2);\nsrc/engine/shape_case.rs:3:    x.foo = 4;\nsrc/engine/shape_case.rs:9:{def}\nsrc/engine/other_case.rs:4:foo()\n"
        );
        let d = digest("grep -rni foo src", &raw, "", 0).unwrap_or_else(|| panic!("{def}"));
        assert_eq!(search_files(&d.stdout)[0].1[0], format!("9:{def}"), "{def}\n{}", d.stdout);
    }
    // `let foo::Bar(x) = y` destructures a path, it defines no `foo`.
    let calls = ["foo();", "return foo;", "x.foo = 1;", "foo::bar();", "foo == 2", "// see fn bar and foo", "if let foo::Bar(x) = y {", "fn foobar() {"];
    let raw: String = calls.iter().enumerate().map(|(i, c)| format!("src/engine/shape_case.rs:{}:{c}\n", i + 1)).collect();
    let d = digest("grep -rn foo src", &raw, "", 0).unwrap();
    let lines = &search_files(&d.stdout)[0].1;
    assert_eq!(lines.len(), calls.len(), "{}", d.stdout);
    for (i, c) in calls.iter().enumerate() {
        assert_eq!(lines[i], format!("{}:{c}", i + 1), "a call is not a definition");
    }
}

#[test]
fn a_line_that_only_looks_like_a_definition_keeps_its_place() {
    let raw = "src/b/x.rs:1:    foo(1);\nsrc/b/x.rs:2:fn new(p: *const foo) -> Self {\nsrc/b/x.rs:3:fn make() -> impl foo {\nsrc/b/x.rs:4:fn get() -> &'static foo {\nsrc/b/x.rs:5:// TODO: fn foo should move\nsrc/b/x.rs:6:foo => 1,\nsrc/b/x.rs:7:foo = foo + 1;\nsrc/b/x.rs:8:Let foo be the answer.\nsrc/b/x.rs:9:foo: 5,\nsrc/b/x.rs:10:/// The type foo is ...\nsrc/b/x.rs:11:struct foo {\nsrc/b/x.rs:12:    foo(2);\nsrc/b/y.rs:1:foo\nsrc/b/y.rs:2:foo\n";
    let d = digest("grep -rn foo src", raw, "", 0).unwrap();
    // Only the one real definition moves; the lookalikes and the calls stay in raw order.
    let want = [
        "11:struct foo {",
        "1:foo(1);",
        "2:fn new(p: *const foo) -> Self {",
        "3:fn make() -> impl foo {",
        "4:fn get() -> &'static foo {",
        "5:// TODO: fn foo should move",
        "6:foo => 1,",
        "7:foo = foo + 1;",
        "8:Let foo be the answer.",
        "9:foo: 5,",
        "10:/// The type foo is ...",
        "12:foo(2);",
    ];
    assert_eq!(search_files(&d.stdout)[0].1, want, "{}", d.stdout);
}

#[test]
fn a_key_is_a_definition_only_in_a_config_file() {
    let numbered = |path: &str, lines: &[&str]| -> String { lines.iter().enumerate().map(|(i, l)| format!("{path}:{}:{l}\n", i + 1)).collect() };
    let lines = ["x = foo", "foo => 1", "foo == 2", "foo = 3", "foo(1)"];
    for ext in ["toml", "yaml", "yml", "ini", "cfg", "conf", "env", "properties", "TOML"] {
        let d = digest("grep -rn foo cfg", &numbered(&format!("cfg/deep/app.{ext}"), &lines), "", 0).unwrap_or_else(|| panic!("{ext}"));
        let want = ["4:foo = 3", "1:x = foo", "2:foo => 1", "3:foo == 2", "5:foo(1)"];
        assert_eq!(search_files(&d.stdout)[0].1, want, "{ext}\n{}", d.stdout);
    }
    let json = ["\"x\": \"foo\",", "\"foo\": 3,", "foo(1)", "foo(2)"];
    let d = digest("grep -rn foo cfg", &numbered("cfg/deep/app.json", &json), "", 0).unwrap();
    assert_eq!(search_files(&d.stdout)[0].1[0], "2:\"foo\": 3,", "{}", d.stdout);
    // The same lines in source code are assignments and fields, not definitions.
    let d = digest("grep -rn foo src", &numbered("src/deep/app.rs", &lines), "", 0).unwrap();
    assert_eq!(search_files(&d.stdout)[0].1, ["1:x = foo", "2:foo => 1", "3:foo == 2", "4:foo = 3", "5:foo(1)"], "{}", d.stdout);
}

#[test]
fn options_that_take_a_value_do_not_hide_the_searched_name() {
    let mut raw: String = (1..=40).map(|n| format!("src/engine/core.rs:{n}:    foo({n});\n")).collect();
    raw.push_str("src/engine/core.rs:70:pub fn foo(x: u32) -> u32 {\nsrc/engine/util.rs:3:    foo(1)\n");
    for label in [
        "rg -n --color never foo src",
        "rg --colour never -n foo",
        "rg -n --iglob '*.rs' foo",
        "rg -n -g '*.rs' -T py foo",
        "rg -n -r bar foo src",
        "rg -n --replace bar foo src",
        "rg -n --sort path foo",
        "rg -n --type-add 'web:*.html' -t web foo",
        "rg -n --pre cat foo",
        "rg -n -E utf-8 foo",
        "rg -n -m 5 -A 2 foo",
        "rg -n --max-depth 3 --max-filesize 1M foo",
        "grep -rn --include *.rs foo src",
        "grep -rn --exclude-dir target foo .",
        "grep -rn -d recurse foo",
        "grep -rn --binary-files text foo",
        // `-r` is a flag for grep: it must not swallow the pattern as it does `rg`'s replacement.
        "grep -r -n foo src",
        "grep -n -r -E foo src",
    ] {
        let d = digest(label, &raw, "", 0).unwrap_or_else(|| panic!("{label}"));
        assert_eq!(search_files(&d.stdout)[0].1[0], "70:pub fn foo(x: u32) -> u32 {", "{label}\n{}", d.stdout);
    }
}

#[test]
fn a_line_repeated_late_in_a_file_does_not_use_up_the_lines_of_its_first_25_matches() {
    let mut raw = String::from("src/deep/a.rs:1:    }\n");
    raw.extend((2..=25).map(|n| format!("src/deep/a.rs:{n}:    let v{n} = {n};\n")));
    raw.extend((26..=50).map(|n| format!("src/deep/a.rs:{n}:    }}\n")));
    raw.push_str("src/deep/b.rs:1:}\nsrc/deep/b.rs:2:{\nsrc/deep/b.rs:3:;\n");
    let d = digest("rg -n .", &raw, "", 0).unwrap();
    let first = &search_files(&d.stdout)[0];
    assert_eq!(first.0, "src/deep/a.rs (25 of 50)", "{}", d.stdout);
    assert_eq!(first.1.len(), 25, "{}", d.stdout);
}

#[test]
fn a_repeat_folds_before_a_definition_moves_to_the_front() {
    // Bare output: the 12 and the 3 braces are not neighbours in the raw output, so they stay two lines.
    let brace = std::iter::repeat("    }");
    let raw: String = (0..2)
        .flat_map(|f| brace.clone().take(12).chain(["fn foo() {"]).chain(brace.clone().take(3)).map(move |t| format!("src/b{f}.rs:{t}\n")))
        .collect();
    let d = digest("rg foo src", &raw, "", 0).unwrap();
    assert_eq!(search_files(&d.stdout)[0].1, ["  fn foo() {", "  } (x12)", "  } (x3)"], "{}", d.stdout);
}

#[test]
fn a_search_tells_cases_apart_unless_it_ignores_case() {
    let raw = "src/engine/deep/core.rs:1:let foo: Foo = make();\nsrc/engine/deep/core.rs:2:fn make() -> Foo {\nsrc/engine/deep/core.rs:3:struct Foo {\nsrc/engine/deep/util.rs:7:use Foo;\n";
    let d = digest("grep -rn Foo src", raw, "", 0).unwrap();
    assert_eq!(search_files(&d.stdout)[0].1, ["3:struct Foo {", "1:let foo: Foo = make();", "2:fn make() -> Foo {"], "{}", d.stdout);
    let d = digest("grep -rni Foo src", raw, "", 0).unwrap();
    assert_eq!(search_files(&d.stdout)[0].1, ["1:let foo: Foo = make();", "3:struct Foo {", "2:fn make() -> Foo {"], "{}", d.stdout);
}

#[test]
fn identical_consecutive_lines_of_a_file_fold_to_one_line_with_a_count() {
    let mut bare = String::from("src/deep/a.rs:fn start() {\n");
    for _ in 0..10 {
        bare.push_str("src/deep/a.rs:    todo!()\n");
    }
    bare.push_str("src/deep/a.rs:fn end() {\nsrc/deep/b.rs:todo!()\n");
    let d = digest("rg todo", &bare, "", 0).unwrap();
    assert_eq!(d.stdout, "13 matches in 2 files\nsrc/deep/a.rs\n  fn start() {\n  todo!() (x10)\n  fn end() {\nsrc/deep/b.rs\n  todo!()\n");
    // With line numbers the lines keep theirs, and every match still counts as shown.
    let mut numbered = String::from("src/deep/a.rs:3:fn start() {\n");
    for n in 11..=20 {
        numbered.push_str(&format!("src/deep/a.rs:{n}:    }}\n"));
    }
    numbered.push_str("src/deep/b.rs:4:}\n");
    let d = digest("rg -n }", &numbered, "", 0).unwrap();
    assert_eq!(d.stdout, "12 matches in 2 files\nsrc/deep/a.rs\n3:fn start() {\n11,12,13,14,15,16,17,18,19,20:} (x10)\nsrc/deep/b.rs\n4:}\n");
    assert!(!d.lossy(), "a fold hides nothing, so nothing is spooled");
}

#[test]
fn files_past_the_one_line_each_budget_are_counted_and_say_how_many_got_no_line() {
    let raw: String = (0..300)
        .flat_map(|f| (1..=3).map(move |n| format!("src/m{f}/f{f}.rs:{n}:fn f{f}_{n}() {{}}\n")))
        .collect();
    let d = digest("rg -n fn", &raw, "", 0).unwrap();
    let files = search_files(&d.stdout);
    let named = GREP_LINES / 2;
    assert_eq!(files.len(), named, "{}", d.stdout);
    assert!(files.iter().all(|(_, lines)| !lines.is_empty()), "a named file with no line: {}", d.stdout);
    let shown: usize = files.iter().map(|(_, lines)| lines.len()).sum();
    assert!(d.stdout.starts_with("900 matches in 300 files\n"), "{}", d.stdout);
    assert!(d.stdout.contains(&format!("[qx] +{} more files with matches (cap reached)\n", 300 - named)), "{}", d.stdout);
    assert!(d.stdout.contains(&format!("[qx] match cap reached: {} matches not shown\n", 900 - shown)), "{}", d.stdout);
    assert!(d.stdout.lines().count() < 400, "{}", d.stdout.lines().count());
}
