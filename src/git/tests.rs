use super::*;
use std::process::Command;

const ASKED: &[&str] = &[
    "status", "status --short", "status --porcelain", "status -sb", "status --short -uno", "log --oneline -3", "log -n 20 --oneline",
    "rev-parse HEAD", "rev-parse --short HEAD", "rev-parse --abbrev-ref HEAD", "rev-parse --show-toplevel", "branch --show-current",
    "diff --stat", "diff --cached --stat", "diff HEAD", "diff --name-only -- src",
];

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("qx-git-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // The temp folder can come in its short form (`RUNNER~1`).
        let dir = std::fs::canonicalize(&dir).unwrap();
        Scratch(PathBuf::from(dir.to_str().unwrap().trim_start_matches(r"\\?\")))
    }

    fn git(&self, line: &str) -> String {
        let out = Command::new("git").args(line.split(' ')).current_dir(&self.0).env("GIT_OPTIONAL_LOCKS", "0").output().unwrap();
        assert!(out.status.success(), "git {line}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    }

    fn write(&self, name: &str, text: &str) {
        let file = self.0.join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }

    /// Every question here and in `src`: the same text as git, or none. How many were answered.
    fn check(&self, when: &str) -> usize {
        let mut answered = 0;
        for line in ASKED {
            for dir in [self.0.clone(), self.0.join("src")].iter().filter(|d| d.is_dir()) {
                let args: Vec<String> = line.split(' ').map(String::from).collect();
                let Some(got) = answer(&args, Some(dir), &[]) else { continue };
                let real = Command::new("git").args(&args).current_dir(dir).env("GIT_OPTIONAL_LOCKS", "0").output().unwrap();
                assert_eq!((got.stdout.as_str(), 0), (&*String::from_utf8_lossy(&real.stdout), real.status.code().unwrap()), "{when}: git {line}");
                answered += 1;
            }
        }
        answered
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn every_answer_is_the_one_git_gives() {
    let s = Scratch::new("same");
    s.git("init -q -b main");
    for (k, v) in [("user.name", "t"), ("user.email", "t@example.com"), ("commit.gpgsign", "false")] {
        s.git(&format!("config {k} {v}"));
    }
    assert_eq!(s.check("before the first commit"), 4 / 2, "the root and the branch are known without a commit");
    s.write("src/a.txt", "one\n");
    s.write("src/deep/b.txt", "two\n");
    s.write("top.txt", "three\n");
    s.write(".gitignore", "*.log\n/out/\n");
    s.git("add .");
    s.git("commit -q -m first");
    let mut seen = vec![("clean", s.check("clean"))];
    s.write("src/a.txt", "one more\n");
    s.write("src/new file.txt", "x\n");
    s.write("src/é.txt", "x\n");
    s.write("sub/only.log", "x\n");
    s.write("sub2/x.txt", "x\n");
    s.write("out/x.txt", "x\n");
    seen.push(("changed", s.check("changed")));
    // The same size and other text: only the content tells.
    s.write("top.txt", "THREE\n");
    seen.push(("same size", s.check("same size")));
    s.git("add src/a.txt top.txt");
    seen.push(("staged", s.check("staged")));
    s.git("commit -q -m second");
    std::fs::remove_file(s.0.join("top.txt")).unwrap();
    seen.push(("deleted", s.check("deleted")));
    s.git("gc -q");
    seen.push(("packed", s.check("packed")));
    s.git("checkout -q --detach");
    seen.push(("detached", s.check("detached")));
    eprintln!("answered, of {}: {seen:?}", ASKED.len() * 2);
    if std::env::var_os("CI").is_some() {
        assert!(seen.iter().all(|(_, n)| *n >= 18), "{seen:?}");
    }
}

#[test]
fn what_is_not_known_is_left_to_git() {
    let s = Scratch::new("left");
    s.git("init -q -b main");
    s.git("config user.name t");
    s.git("config user.email t@example.com");
    s.write("a.txt", "one\n");
    s.git("add .");
    s.git("commit -q -m first");
    let asks = |line: &str, envs: &[(&str, &str)]| {
        let args: Vec<String> = line.split(' ').map(String::from).collect();
        let envs: Vec<(String, String)> = envs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        answer(&args, Some(&s.0), &envs).is_some()
    };
    for line in ["status --short --ignored", "status -z", "log -1", "log --oneline", "log --oneline -2 HEAD~1", "rev-parse HEAD~1", "branch", "diff --stat main", "stash", "commit -m x"] {
        assert!(!asks(line, &[]), "{line}");
    }
    for env in [("GIT_DIR", "x"), ("GIT_WORK_TREE", "x"), ("LANG", "de_DE"), ("HOME", "x"), ("QX_GIT", "off")] {
        assert!(!asks("rev-parse HEAD", &[env]), "{env:?}");
    }
    for (key, value) in [("core.abbrev", "9"), ("status.short", "true"), ("core.fsmonitor", "true"), ("color.ui", "always"), ("include.path", "x"), ("some.thing", "x")] {
        s.git(&format!("config {key} {value}"));
        assert!(!asks("status", &[]), "{key}");
        s.git(&format!("config --unset {key}"));
    }
}
