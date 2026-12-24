//! Environment variables: the ones that switch qx off and the ones that make a program run code.

use super::launch::env_parse;
use super::lex::QUOTED_DASH;
use super::line::var_name_ok;
use super::{Decision, finalize, mode};

/// `QX_GUARD`, `QX_REDACT` and `QX_ALLOW_*` are the owner's switches; assigning one is escaping the gate.
pub(super) fn qx_switch(token: &str) -> bool {
    let l = token.to_ascii_lowercase();
    let n = l.strip_prefix("$env:").unwrap_or(&l).split('=').next().unwrap_or("");
    n == "qx_guard" || n == "qx_redact" || n.starts_with("qx_allow_")
}

/// Judge one environment variable assignment across `check_env`, shell prefixes, and wrappers.
pub(super) fn check_env_pair(name: &str, value: &str, d: &mut Decision) {
    let lower = name.to_ascii_lowercase();
    if qx_switch(&lower) {
        d.deny(format!("environment sets {name}: a qx switch only the owner may set"));
    } else if runs_code_from_env(&lower, value) {
        d.warn(format!("environment {name} makes a trusted program run other code"));
    }
}

/// Judge builtins/launchers (`env`, `export`, `declare`, `typeset`, `set`, `setx`) that set or
/// unset variables without always falling through `assignment_word` prefixes.
pub(super) fn check_env_command(name: &str, args: &[String], d: &mut Decision) {
    match name {
        "env" => {
            let parsed = env_parse(args);
            for (k, v) in parsed.envs {
                check_env_pair(&k, &v, d);
            }
            if parsed.unsets.iter().any(|u| qx_switch(u)) {
                d.deny("attempt to disable a qx safeguard");
            }
        }
        "export" | "declare" | "typeset" => {
            for a in args {
                if a == "--" {
                    break;
                }
                if a.starts_with('-') {
                    continue;
                }
                if let Some((k, v)) = a.split_once('=') {
                    check_env_pair(k, v, d);
                } else if qx_switch(a) {
                    d.deny("attempt to disable a qx safeguard");
                }
            }
        }
        "set" => {
            let mut i = 0;
            while i < args.len() {
                let a = args[i].as_str();
                if a == "--" {
                    break;
                }
                if a.starts_with('-') || a.eq_ignore_ascii_case("/a") || a.eq_ignore_ascii_case("/p") {
                    i += 1;
                    continue;
                }
                if let Some((k, v)) = a.split_once('=') {
                    let full_v = if i + 1 < args.len() {
                        format!("{v} {}", args[i + 1..].join(" "))
                    } else {
                        v.to_string()
                    };
                    check_env_pair(k, &full_v, d);
                    break;
                }
                if qx_switch(a) {
                    d.deny("attempt to disable a qx safeguard");
                }
                i += 1;
            }
        }
        "setx" => {
            let mut pos: Vec<&str> = Vec::new();
            let mut i = 0;
            while i < args.len() {
                let a = args[i].as_str();
                if let Some(flag) = a.strip_prefix('/') {
                    if matches!(flag.to_ascii_lowercase().as_str(), "s" | "u" | "p" | "k" | "f" | "d" | "r" | "a") {
                        i += 2;
                        continue;
                    }
                    if matches!(flag.to_ascii_lowercase().as_str(), "m" | "x") {
                        i += 1;
                        continue;
                    }
                }
                pos.push(a);
                i += 1;
            }
            if let Some((&var, rest)) = pos.split_first() {
                check_env_pair(var, &rest.join(" "), d);
            }
        }
        _ => {}
    }
}

/// PowerShell `$env:NAME = value` or `${env:NAME} = value` assignment word(s).
pub(super) fn ps_env_assignment(w: &[String]) -> Option<(&str, String)> {
    fn env_name(s: &str) -> Option<&str> {
        let inner = s.strip_prefix("${").and_then(|r| r.strip_suffix('}')).or_else(|| s.strip_prefix('$'))?;
        let name = inner.get(..4).filter(|p| p.eq_ignore_ascii_case("env:")).map(|_| &inner[4..])?;
        var_name_ok(name).then_some(name)
    }
    match w {
        [lhs, eq, rest @ ..] if eq == "=" && !rest.is_empty() => env_name(lhs).map(|n| (n, rest.join(" "))),
        [one, rest @ ..] => {
            let (lhs, val) = one.split_once('=')?;
            let full_val = if rest.is_empty() { val.to_string() } else { format!("{val} {}", rest.join(" ")) };
            env_name(lhs).map(|n| (n, full_val))
        }
        _ => None,
    }
}

/// Judge the environment a call hands to its command (the `env` object, or `NAME=value` words in
/// front of the line). The command line is judged whole, but these values reach the child unseen:
/// an `env` of `QX_GUARD=off` would switch the gate off for a nested `qx`, and `GIT_SSH_COMMAND`
/// makes an allowed `git fetch` run any program. The switches are denied, the code-running
/// variables warned about (a deny in strict mode).
pub fn check_env(envs: &[(String, String)]) -> Decision {
    let mut d = Decision::allow();
    for (name, value) in envs {
        check_env_pair(name, value, &mut d);
    }
    finalize(mode(), d)
}

/// Variables whose value is a program or a script that a well-known tool starts by itself.
pub(super) fn runs_code_from_env(name: &str, value: &str) -> bool {
    match name {
        "git_ssh_command" | "git_ssh" | "git_external_diff" | "git_askpass" | "ssh_askpass" | "git_proxy_command"
        | "git_config_parameters" | "git_config_count" | "pythonstartup" | "comspec" | "bash_env"
        | "npm_config_script_shell" => true,
        // `--max-old-space-size=4096` is routine; a preloaded module or loader is code.
        "node_options" => {
            let v = value.replace(QUOTED_DASH, "-").to_ascii_lowercase();
            ["--require", "--import", "--loader", "--experimental-loader", " -r ", "-r="].iter().any(|f| v.contains(f))
                || v.starts_with("-r ")
        }
        _ => false,
    }
}
