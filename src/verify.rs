//! Which commands check a project: the plan behind `run @verify`, `@build`, `@check` and `@fmt`,
//! read from its manifests.

use crate::fsops::read_small_text;
use serde_json::Value;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerifyKind {
    Lint,
    Test,
    Build,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifyStep {
    pub label: String,
    pub program: String,
    pub args: Vec<String>,
    pub kind: VerifyKind,
}

#[derive(Clone, Debug)]
pub struct VerifyPlan {
    pub ecosystems: Vec<&'static str>,
    pub steps: Vec<VerifyStep>,
}

fn make_step(program: &str, args: &[&str], kind: VerifyKind) -> VerifyStep {
    let args_vec: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    let label = if args_vec.is_empty() {
        program.to_string()
    } else {
        format!("{program} {}", args_vec.join(" "))
    };
    VerifyStep {
        label,
        program: program.to_string(),
        args: args_vec,
        kind,
    }
}

/// The package manager a Node project's lock file names.
pub(crate) fn node_pm(dir: &Path) -> &'static str {
    if dir.join("pnpm-lock.yaml").is_file() {
        "pnpm"
    } else if dir.join("yarn.lock").is_file() {
        "yarn"
    } else if dir.join("bun.lockb").is_file() || dir.join("bun.lock").is_file() {
        "bun"
    } else {
        "npm"
    }
}

fn node_pm_and_scripts(dir: &Path) -> Option<(&'static str, serde_json::Map<String, Value>)> {
    let pkg = read_small_text(&dir.join("package.json"))?;
    let pm = node_pm(dir);
    let scripts = serde_json::from_str::<Value>(&pkg)
        .ok()
        .and_then(|v| v.get("scripts").and_then(Value::as_object).cloned())
        .unwrap_or_default();
    Some((pm, scripts))
}

fn has_ruff_config(dir: &Path) -> bool {
    dir.join("ruff.toml").is_file()
        || dir.join(".ruff.toml").is_file()
        || read_small_text(&dir.join("pyproject.toml")).is_some_and(|t| t.contains("[tool.ruff]"))
}

/// Deterministically infer one project command for `@build`, `@check`, or `@fmt`.
pub fn detect_verb_step(dir: &Path, verb: &str) -> Option<VerifyStep> {
    match verb {
        "build" => {
            if dir.join("Cargo.toml").is_file() {
                return Some(make_step("cargo", &["build"], VerifyKind::Build));
            }
            if let Some((pm, scripts)) = node_pm_and_scripts(dir) {
                if scripts.get("build").and_then(Value::as_str).is_some() {
                    return Some(make_step(pm, &["run", "build"], VerifyKind::Build));
                }
            }
            if dir.join("go.mod").is_file() {
                return Some(make_step("go", &["build", "./..."], VerifyKind::Build));
            }
            None
        }
        "check" => {
            if dir.join("Cargo.toml").is_file() {
                return Some(make_step("cargo", &["check", "--all-targets"], VerifyKind::Lint));
            }
            if let Some((pm, scripts)) = node_pm_and_scripts(dir) {
                for key in ["typecheck", "check"] {
                    if scripts.get(key).and_then(Value::as_str).is_some() {
                        return Some(make_step(pm, &["run", key], VerifyKind::Lint));
                    }
                }
                // Only a local TypeScript: without one, npx would fetch the unrelated `tsc` package.
                let bin = dir.join("node_modules").join(".bin");
                if dir.join("tsconfig.json").is_file() && (bin.join("tsc").is_file() || bin.join("tsc.cmd").is_file()) {
                    return Some(make_step("npx", &["tsc", "--noEmit"], VerifyKind::Lint));
                }
            }
            if has_ruff_config(dir) {
                return if dir.join("uv.lock").is_file() {
                    Some(make_step("uv", &["run", "ruff", "check", "--no-fix"], VerifyKind::Lint))
                } else {
                    Some(make_step("ruff", &["check", "--no-fix"], VerifyKind::Lint))
                };
            }
            if dir.join("go.mod").is_file() {
                return Some(make_step("go", &["vet", "./..."], VerifyKind::Lint));
            }
            None
        }
        "fmt" => {
            if dir.join("Cargo.toml").is_file() {
                return Some(make_step("cargo", &["fmt", "--check"], VerifyKind::Lint));
            }
            if let Some((pm, scripts)) = node_pm_and_scripts(dir) {
                if scripts.get("format:check").and_then(Value::as_str).is_some() {
                    return Some(make_step(pm, &["run", "format:check"], VerifyKind::Lint));
                }
            }
            if has_ruff_config(dir) {
                return if dir.join("uv.lock").is_file() {
                    Some(make_step("uv", &["run", "ruff", "format", "--check"], VerifyKind::Lint))
                } else {
                    Some(make_step("ruff", &["format", "--check"], VerifyKind::Lint))
                };
            }
            // No Go arm: `gofmt -l` exits 0 even when it lists unformatted files.
            None
        }
        _ => None,
    }
}

/// Deterministically infer build/typecheck/lint/test verification steps from workspace manifests.
pub fn detect_verify_plan(dir: &Path, fast: bool) -> VerifyPlan {
    let mut ecosystems: Vec<&'static str> = Vec::new();
    let mut steps: Vec<VerifyStep> = Vec::new();

    if dir.join("Cargo.toml").is_file() {
        ecosystems.push("rust");
        steps.push(make_step("cargo", &["check", "--all-targets"], VerifyKind::Lint));
        if !fast {
            steps.push(make_step("cargo", &["test", "--quiet"], VerifyKind::Test));
        }
    }

    if let Some((pm, scripts)) = node_pm_and_scripts(dir) {
        ecosystems.push("node");
        if !scripts.is_empty() {
            let mut added_static = false;
            for key in ["typecheck", "check"] {
                if scripts.get(key).and_then(Value::as_str).is_some() {
                    steps.push(make_step(pm, &["run", key], VerifyKind::Lint));
                    added_static = true;
                    break;
                }
            }
            if scripts.get("lint").and_then(Value::as_str).is_some() {
                steps.push(make_step(pm, &["run", "lint"], VerifyKind::Lint));
                added_static = true;
            }
            if !added_static && scripts.get("build").and_then(Value::as_str).is_some() {
                steps.push(make_step(pm, &["run", "build"], VerifyKind::Build));
            }
            if !fast
                && scripts
                    .get("test")
                    .and_then(Value::as_str)
                    .is_some_and(|body| !body.contains("no test specified"))
            {
                if pm == "npm" {
                    steps.push(make_step("npm", &["test"], VerifyKind::Test));
                } else {
                    steps.push(make_step(pm, &["run", "test"], VerifyKind::Test));
                }
            }
        }
    }

    if dir.join("pyproject.toml").is_file() || dir.join("pytest.ini").is_file() {
        ecosystems.push("python");
        if !fast {
            if dir.join("uv.lock").is_file() {
                steps.push(make_step("uv", &["run", "pytest", "-q"], VerifyKind::Test));
            } else if dir.join("poetry.lock").is_file() {
                steps.push(make_step("poetry", &["run", "pytest", "-q"], VerifyKind::Test));
            } else {
                steps.push(make_step("pytest", &["-q"], VerifyKind::Test));
            }
        }
    }

    if dir.join("go.mod").is_file() {
        ecosystems.push("go");
        steps.push(make_step("go", &["vet", "./..."], VerifyKind::Lint));
        if !fast {
            steps.push(make_step("go", &["test", "./..."], VerifyKind::Test));
        }
    }

    VerifyPlan { ecosystems, steps }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("qx-verify-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn verify_plan_detects_rust_node_python_go_and_respects_fast_flag() {
        let dir = tmp("verify-plans");
        let rust_d = dir.join("rs");
        let node_d = dir.join("nd");
        let py_d = dir.join("py");
        let go_d = dir.join("go");
        for d in [&rust_d, &node_d, &py_d, &go_d] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(rust_d.join("Cargo.toml"), "[package]\nname = \"a\"\n").unwrap();
        fs::write(node_d.join("pnpm-lock.yaml"), "lockfileVersion: '9.0'\n").unwrap();
        fs::write(
            node_d.join("package.json"),
            r#"{"scripts":{"typecheck":"tsc --noEmit","lint":"eslint .","test":"vitest run"}}"#,
        )
        .unwrap();
        fs::write(py_d.join("pyproject.toml"), "[project]\nname = \"p\"\n").unwrap();
        fs::write(py_d.join("uv.lock"), "version = 1\n").unwrap();
        fs::write(go_d.join("go.mod"), "module example.com/g\n").unwrap();

        let rp = detect_verify_plan(&rust_d, false);
        assert_eq!(rp.steps.iter().map(|s| s.label.as_str()).collect::<Vec<_>>(), vec!["cargo check --all-targets", "cargo test --quiet"]);
        assert_eq!(detect_verify_plan(&rust_d, true).steps.len(), 1);

        let np = detect_verify_plan(&node_d, false);
        assert_eq!(np.steps.iter().map(|s| s.label.as_str()).collect::<Vec<_>>(), vec!["pnpm run typecheck", "pnpm run lint", "pnpm run test"]);
        assert_eq!(detect_verify_plan(&node_d, true).steps.len(), 2);

        let pp = detect_verify_plan(&py_d, false);
        assert_eq!(pp.steps.iter().map(|s| s.label.as_str()).collect::<Vec<_>>(), vec!["uv run pytest -q"]);

        let gp = detect_verify_plan(&go_d, false);
        assert_eq!(gp.steps.iter().map(|s| s.label.as_str()).collect::<Vec<_>>(), vec!["go vet ./...", "go test ./..."]);
        assert_eq!(detect_verify_plan(&go_d, true).steps.len(), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn detect_verb_step_infers_build_check_and_fmt() {
        let dir = tmp("verb-steps");
        let rs = dir.join("rs");
        let nd = dir.join("nd");
        let py = dir.join("py");
        let go = dir.join("go");
        for d in [&rs, &nd, &py, &go] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(rs.join("Cargo.toml"), "[package]\nname = \"a\"\n").unwrap();
        assert_eq!(detect_verb_step(&rs, "build").unwrap().label, "cargo build");
        assert_eq!(detect_verb_step(&rs, "check").unwrap().label, "cargo check --all-targets");
        assert_eq!(detect_verb_step(&rs, "fmt").unwrap().label, "cargo fmt --check");

        fs::write(nd.join("package.json"), r#"{"scripts":{"build":"vite build","format:check":"prettier --check ."}}"#).unwrap();
        fs::write(nd.join("tsconfig.json"), "{}").unwrap();
        assert_eq!(detect_verb_step(&nd, "build").unwrap().label, "npm run build");
        assert!(detect_verb_step(&nd, "check").is_none(), "no local tsc: npx would download one");
        fs::create_dir_all(nd.join("node_modules/.bin")).unwrap();
        fs::write(nd.join("node_modules/.bin/tsc"), "").unwrap();
        assert_eq!(detect_verb_step(&nd, "check").unwrap().label, "npx tsc --noEmit");
        assert_eq!(detect_verb_step(&nd, "fmt").unwrap().label, "npm run format:check");

        fs::write(py.join("pyproject.toml"), "[project]\nname=\"p\"\n[tool.ruff]\nline-length=100\n").unwrap();
        assert_eq!(detect_verb_step(&py, "check").unwrap().label, "ruff check --no-fix");
        assert_eq!(detect_verb_step(&py, "fmt").unwrap().label, "ruff format --check");
        assert!(detect_verb_step(&py, "build").is_none());

        fs::write(go.join("go.mod"), "module ex/g\n").unwrap();
        assert_eq!(detect_verb_step(&go, "build").unwrap().label, "go build ./...");
        assert_eq!(detect_verb_step(&go, "check").unwrap().label, "go vet ./...");
        assert!(detect_verb_step(&go, "fmt").is_none());

        let _ = fs::remove_dir_all(&dir);
    }
}
