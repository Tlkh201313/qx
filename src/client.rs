//! Per-client wording, tool ids and structured-output policy.
//!
//! Every CLI that speaks MCP names its own tools differently and surfaces results
//! differently: Codex shows the model only `structuredContent`, Hermes shows the
//! text and the JSON (so `stdout` appears twice), dsh, Claude Code and Hermes reject
//! a result that carries an `outputSchema` but no `structuredContent`. The server
//! therefore asks this module what to print instead of assuming dsh.

use std::sync::Mutex;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Client {
    Dsh,
    ClaudeCode,
    Codex,
    OpenCode,
    Hermes,
    Pi,
    Cursor,
    Omp,
    Antigravity,
    /// Grok Build. Its shell and its agent daemon both read `~/.grok/config.toml`.
    Grok,
    Generic,
    /// qx's own benchmark and test traffic (`QX_CLIENT=bench`): worded like the generic client, and
    /// filed under its own name in the ledger so `qx gain` can leave it out.
    Bench,
}

/// The native tool a client has, so a qx message can tell the model where to go next.
/// The order is that of `Spec::natives`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Native {
    Shell,
    Read,
    Write,
    Edit,
    Glob,
    Grep,
}

/// How a client surfaces a tool result.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Structured {
    /// `outputSchema` plus `structuredContent` with `stdout`/`stderr`.
    Full,
    /// `structuredContent` without `stdout` and `stderr` (the text already carries them).
    Meta,
    /// No `outputSchema` in `tools/list`, no `structuredContent` in results.
    Off,
}

/// Who else talks to the same qx process, so that "you already have this" may be said to one that never saw it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Shared {
    No,
    /// The subagents of one session.
    Subagents,
    /// Every chat of a window.
    Chats,
}

/// What qx knows about one client: a new one is a variant and a row in `Client::spec`.
pub struct Spec {
    /// Its name in `QX_CLIENT`, in `qx setup` and in the ledger.
    pub key: &'static str,
    /// Other spellings `QX_CLIENT` takes.
    aliases: &'static [&'static str],
    /// The `clientInfo.name` it sends. One that ends in `*` is a prefix, in any case.
    names: &'static [&'static str],
    /// How its model reaches a qx tool, `{}` being the tool.
    tool: &'static str,
    /// Its own tools, in the order of `Native`.
    natives: [&'static str; 6],
    pub structured: Structured,
    pub shared: Shared,
    /// A read without the tag frame, a tab after each line number: the call already names the path, and a batch header
    /// repeats it.
    pub lean_reads: bool,
    /// A foreground call is answered within this time; a command still running then becomes a background job.
    pub wait_ms: u64,
}

const GENERIC: Spec = Spec {
    key: "generic",
    aliases: &[],
    names: &[],
    tool: "the qx `{}` tool",
    natives: ["shell", "read", "write", "edit", "glob", "grep"],
    structured: Structured::Full,
    shared: Shared::No,
    lean_reads: false,
    // dsh gives up on a tool call at 300 s, and an answer that arrives after that is lost.
    wait_ms: 270_000,
};

impl Native {
    /// The name qx uses in its own messages (`read`, `write`, …), matched back to a tool.
    pub fn from_name(name: &str) -> Option<Native> {
        Some(match name {
            "shell" => Native::Shell,
            "read" => Native::Read,
            "write" => Native::Write,
            "edit" => Native::Edit,
            "glob" => Native::Glob,
            "grep" => Native::Grep,
            _ => return None,
        })
    }
}

impl Client {
    /// The clients `qx setup` can register.
    pub const ALL: [Client; 10] = [
        Client::Dsh,
        Client::ClaudeCode,
        Client::Codex,
        Client::OpenCode,
        Client::Hermes,
        Client::Pi,
        Client::Cursor,
        Client::Omp,
        Client::Antigravity,
        Client::Grok,
    ];

    pub fn spec(self) -> &'static Spec {
        match self {
            Client::Dsh => &Spec {
                key: "dsh",
                names: &["dsh-mcp-client"],
                tool: "mcp__qx__{}",
                natives: ["`pwsh`", "`read`", "`write`", "`edit`", "`glob`", "`grep`"],
                ..GENERIC
            },
            Client::ClaudeCode => &Spec {
                key: "claude-code",
                aliases: &["claude"],
                names: &["claude-code"],
                tool: "mcp__qx__{}",
                natives: ["`Bash`", "`Read`", "`Write`", "`Edit`", "`Glob`", "`Grep`"],
                structured: Structured::Off,
                shared: Shared::Subagents,
                lean_reads: true,
                // An MCP call still running after 120 s moves into a task that dies with the session.
                wait_ms: 100_000,
            },
            Client::Codex => &Spec {
                key: "codex",
                names: &["codex-mcp-client"],
                tool: "mcp__qx__{}",
                natives: ["`exec_command`", "`exec_command`", "`apply_patch`", "`apply_patch`", "`exec_command`", "`exec_command`"],
                structured: Structured::Off,
                lean_reads: true,
                ..GENERIC
            },
            Client::OpenCode => &Spec {
                key: "opencode",
                aliases: &["open-code"],
                names: &["opencode"],
                tool: "qx_{}",
                natives: ["`shell`", "`read`", "`write`", "`edit`", "`glob`", "`grep`"],
                ..GENERIC
            },
            // It reports the SDK's default name, `mcp`, so only `QX_CLIENT` tells it apart.
            Client::Hermes => &Spec {
                key: "hermes",
                tool: "mcp__qx__{}",
                natives: ["`terminal`", "`read_file`", "`write_file`", "`patch`", "`search_files`", "`search_files`"],
                structured: Structured::Meta,
                ..GENERIC
            },
            Client::Pi => &Spec {
                key: "pi",
                names: &["pi"],
                tool: "mcp__qx__{}",
                natives: ["`bash`", "`read`", "`write`", "`edit`", "`bash`", "`bash`"],
                ..GENERIC
            },
            // Its daemon says `Cursor`, as Grok's does, so that name is nobody's: `QX_CLIENT` decides.
            Client::Cursor => &Spec {
                key: "cursor",
                names: &["cursor-vscode"],
                // MCP tools sit behind one meta-tool; a server in ~/.cursor/mcp.json is `user-<name>`.
                tool: "`CallMcpTool` (server `user-qx`, toolName `{}`)",
                natives: ["`run_terminal_cmd`", "`read_file`", "`edit_file`", "`edit_file`", "`file_search`", "`grep_search`"],
                structured: Structured::Off,
                shared: Shared::Chats,
                ..GENERIC
            },
            Client::Omp => &Spec {
                key: "omp",
                aliases: &["oh-my-pi"],
                names: &["omp-coding-agent"],
                // Server and tool are joined with one underscore (`mcp/tool-bridge.ts`).
                tool: "mcp__qx_{}",
                natives: ["`bash`", "`read`", "`write`", "`edit`", "`glob`", "`grep`"],
                // It appends `structuredContent` to the text as JSON, so the model would read it twice.
                structured: Structured::Off,
                ..GENERIC
            },
            Client::Antigravity => &Spec {
                key: "antigravity",
                names: &["antigravity*", "gemini*"],
                tool: "qx `{}`",
                natives: ["`run_command`", "`read_file`", "`write_file`", "`edit_file`", "`run_command`", "`run_command`"],
                structured: Structured::Off,
                ..GENERIC
            },
            Client::Grok => &Spec {
                key: "grok",
                aliases: &["grok-build"],
                // Its shell says `grok-shell-<server>`.
                names: &["grok*"],
                // The daemon reaches MCP tools through one meta-tool (namespace, toolName), the shell by the qualified id.
                tool: "`CallDynamicTool` (`user-qx`, `{}`) or `qx__{}`",
                natives: ["`Shell`", "`Read`", "`Write`", "`StrReplace`", "`Glob`", "`Grep`"],
                // It shows the text, and its daemon drops a whole reply whose structured copy fails the schema.
                structured: Structured::Off,
                shared: Shared::Chats,
                ..GENERIC
            },
            Client::Generic => &GENERIC,
            Client::Bench => &Spec { key: "bench", ..GENERIC },
        }
    }

    fn find(f: impl Fn(&Spec) -> bool) -> Option<Client> {
        Client::ALL.into_iter().chain([Client::Generic, Client::Bench]).find(|c| f(c.spec()))
    }

    /// The name the ledger files this client's calls under; `None` when qx cannot tell who called.
    pub fn ledger_key(self) -> Option<&'static str> {
        (self != Client::Generic).then(|| self.spec().key)
    }

    pub fn from_key(key: &str) -> Option<Client> {
        let key = key.trim().to_ascii_lowercase();
        Client::find(|s| s.key == key || s.aliases.contains(&key.as_str()))
    }

    /// `QX_CLIENT`, then `clientInfo.name`, then `CLAUDECODE=1`, then generic.
    pub fn detect(client_info_name: Option<&str>, env: impl Fn(&str) -> Option<String>) -> Client {
        let sent = |name: &str| {
            Client::find(|s| {
                s.names.iter().any(|n| match n.strip_suffix('*') {
                    Some(prefix) => name.to_ascii_lowercase().starts_with(prefix),
                    None => *n == name,
                })
            })
        };
        env("QX_CLIENT")
            .and_then(|key| Client::from_key(&key))
            .or_else(|| client_info_name.and_then(sent))
            .or_else(|| (env("CLAUDECODE").as_deref() == Some("1")).then_some(Client::ClaudeCode))
            .unwrap_or(Client::Generic)
    }

    /// How this client's model reaches the tool; a client qx cannot name gets a phrase instead.
    pub fn tool_id(self, tool: &str) -> String {
        self.spec().tool.replace("{}", tool)
    }

    /// The backticked name of the client's own tool, safe to drop into a sentence
    /// shaped `use the native {} tool`. The generic client names no tool, so it gets
    /// the bare role (`write`) and the sentence stays true.
    pub fn native(self, n: Native) -> &'static str {
        self.spec().natives[n as usize]
    }

    /// This client's names for `roles`, deduplicated and joined as prose ("`A`, `B` and `C`").
    /// Codex maps several roles to one tool.
    pub fn natives(self, roles: &[Native]) -> String {
        let mut names: Vec<&str> = Vec::new();
        for &n in roles {
            if !names.contains(&self.native(n)) {
                names.push(self.native(n));
            }
        }
        let last = names.pop().unwrap_or_default();
        if names.is_empty() { last.to_string() } else { format!("{} and {last}", names.join(", ")) }
    }

    /// Server instructions, kept under 1024 bytes: Codex reads the first 512, Claude
    /// Code truncates at 4096, dsh fails above 32 KiB, and all three are paid per request.
    pub fn instructions(self, project: Option<&std::path::Path>) -> String {
        if self == Client::Omp {
            // `qx setup omp` hooks omp's own `bash` (integrations/omp/qx.js), and omp's file tools
            // are as lean as `fs`, so the model keeps them; omp itself lists the `xd://` routes.
            return format!(
                "omp's `bash` already runs through qx, which compacts its output: keep using `bash` and \
                 omp's file tools. Reach for {} only for what `bash` lacks: `program` + `args` with no \
                 shell, or a command that outlives `timeout_ms` and becomes a job (`job`, `wait_ms`, \
                 `kill`). {} batches several reads or greps in one call (`paths`, `ops`). Always pass \
                 `cwd`. A cut output names a `full_output` file. If a qx call fails, fall back to `bash`.",
                self.tool_id("run"),
                self.tool_id("fs"),
            );
        }
        let (shell, read) = (self.native(Native::Shell), self.native(Native::Read));
        // Naming Edit/Glob/Grep too keeps the model off its own tools: native Edit waited a median
        // 7 s on a permission prompt and wanted a prior Read.
        let replaced = self.natives(&[Native::Shell, Native::Read, Native::Write, Native::Edit, Native::Glob, Native::Grep]);
        let cwd = match project {
            None => "Pass `cwd` (qx is not told your workspace) and write paths relative to it; `@cd <dir>` sets a \
                     default once (relative fs writes still need `cwd`). "
                .to_string(),
            Some(p) => {
                // A long path would push the text past the clients' cap.
                let path = p.display().to_string();
                let name = if path.len() > 120 { "the project folder".to_string() } else { format!("`{path}`") };
                format!(
                    "Leave `cwd` out to work in {name}; anywhere else (a git worktree, another repo), \
                     and for fs writes to a relative path, pass it on every call. "
                )
            }
        };
        // Calling `program` + `args` the fastest made models wrap every line in `pwsh -NoProfile -Command`.
        format!(
            "qx replaces {replaced} for this session. Call {} for every command: the plain line in \
             `command`, like `python tools/x.py in.txt` (pipes, chains work). qx picks the shell, compacts output and \
             shows a failing exit code, so add no `pwsh -Command`, path variables, `Out-String` or exit echo \
             (`program` + `args` is for inline code: `python` `-c`). Call {} for files \
             (`op=read|write|edit|glob|grep|list|stat|image`; batch with `ops`/`paths`/`edits`). \
             `op=image` saves vision tokens (`paths` contact sheet, `crop`/`detail=\"full\"`). \
             {cwd}Long commands become a background job (`job`, `wait_ms`, `kill`). \
             A non-zero exit is a result. For PDFs or sandbox escalation only, fall back to {shell}/{read}.",
            self.tool_id("run"),
            self.tool_id("fs"),
        )
    }
}

/// Whether a command that exits non-zero is a tool error. A red error block (and, in Claude Code, a cancelled
/// parallel sibling) for `grep` finding nothing or a failing test run is noise: the exit code is in the text.
pub fn exit_is_error() -> bool {
    std::env::var("QX_EXIT_ERROR").is_ok_and(|v| v == "1")
}

/// The current session's client. Set from `QX_CLIENT` at startup and from
/// `clientInfo.name` on `initialize`; one process serves one session.
static CURRENT: Mutex<Client> = Mutex::new(Client::Generic);

thread_local! {
    /// A per-thread override for tests: the global is process-wide and tests run in parallel.
    static SCOPED: std::cell::Cell<Option<Client>> = const { std::cell::Cell::new(None) };
}

pub fn set_current(c: Client) {
    *CURRENT.lock().unwrap_or_else(|e| e.into_inner()) = c;
}

pub fn current() -> Client {
    SCOPED.with(|c| c.get()).unwrap_or_else(|| *CURRENT.lock().unwrap_or_else(|e| e.into_inner()))
}

pub fn scoped<T>(c: Client, f: impl FnOnce() -> T) -> T {
    SCOPED.with(|cell| {
        let previous = cell.replace(Some(c));
        let out = f();
        cell.set(previous);
        out
    })
}

/// Serializes the tests that change the process-wide client: anything running on a
/// spawned thread reads the global, so a test that sets it must not overlap one that
/// spawns workers.
#[cfg(test)]
pub fn lock_global() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detection_prefers_env_then_client_info_then_claudecode() {
        let none = |_: &str| None;
        assert_eq!(Client::detect(Some("codex-mcp-client"), none), Client::Codex);
        assert_eq!(Client::detect(Some("dsh-mcp-client"), none), Client::Dsh);
        assert_eq!(Client::detect(Some("cursor-vscode"), none), Client::Cursor);
        assert_eq!(Client::detect(Some("omp-coding-agent"), none), Client::Omp);
        assert_eq!(Client::Omp.tool_id("run"), "mcp__qx_run");
        assert_eq!(Client::detect(Some("mcp"), none), Client::Generic);
        assert_eq!(
            Client::detect(Some("mcp"), |k| (k == "QX_CLIENT").then(|| "hermes".into())),
            Client::Hermes
        );
        assert_eq!(
            Client::detect(None, |k| (k == "CLAUDECODE").then(|| "1".into())),
            Client::ClaudeCode
        );
        assert_eq!(Client::from_key("claude-code"), Some(Client::ClaudeCode));
        assert_eq!(Client::from_key("antigravity"), Some(Client::Antigravity));
        assert_eq!(Client::detect(Some("antigravity-acp"), none), Client::Antigravity);
        assert_eq!(Client::detect(Some("gemini-cli"), none), Client::Antigravity);
        assert_eq!(Client::from_key("nope"), None);
        // Grok: by `QX_CLIENT`, or by the name its shell gives (`grok-shell-<server>`).
        for key in ["grok", "Grok", "grok-build"] {
            assert_eq!(Client::from_key(key), Some(Client::Grok));
        }
        assert_eq!(Client::detect(Some("grok-shell-qx"), none), Client::Grok);
        assert_eq!(Client::detect(Some("Cursor"), |k| (k == "QX_CLIENT").then(|| "grok".into())), Client::Grok);
        // Its daemon and Cursor's both say `Cursor`: a guess would file one under the other.
        assert_eq!(Client::detect(Some("Cursor"), none), Client::Generic);
    }

    #[test]
    fn every_client_is_found_by_its_key() {
        for c in Client::ALL.into_iter().chain([Client::Generic, Client::Bench]) {
            assert_eq!(Client::from_key(c.spec().key), Some(c));
        }
    }

    #[test]
    fn bench_words_replies_like_the_generic_client() {
        assert_eq!(Client::from_key("bench"), Some(Client::Bench));
        // `QX_CLIENT` beats the name the client gives itself, so a benchmark is never mistaken for it.
        let env = |k: &str| (k == "QX_CLIENT").then(|| "bench".to_string());
        assert_eq!(Client::detect(Some("claude-code"), env), Client::Bench);
        for n in [Native::Shell, Native::Read, Native::Write, Native::Edit, Native::Glob, Native::Grep] {
            assert_eq!(Client::Bench.native(n), Client::Generic.native(n));
        }
        assert_eq!(Client::Bench.tool_id("run"), Client::Generic.tool_id("run"));
        assert_eq!(Client::Bench.spec().structured, Client::Generic.spec().structured);
        assert_eq!(Client::Bench.instructions(None), Client::Generic.instructions(None));
        assert!(!Client::ALL.contains(&Client::Bench), "`qx setup` must never configure the bench client");
    }

    #[test]
    fn the_ledger_names_every_client_but_the_generic_one() {
        for c in Client::ALL {
            assert_eq!(c.ledger_key(), Some(c.spec().key));
        }
        assert_eq!(Client::Bench.ledger_key(), Some("bench"));
        assert_eq!(Client::Generic.ledger_key(), None);
        // A CLI run has no `initialize`: only `QX_CLIENT` and `CLAUDECODE=1` can name its client.
        let omp = |k: &str| (k == "QX_CLIENT").then(|| "omp".to_string());
        assert_eq!(Client::detect(None, omp).ledger_key(), Some("omp"));
        assert_eq!(Client::detect(None, |_| None).ledger_key(), None);
    }

    #[test]
    fn claudecode_must_be_exactly_one() {
        // A wrapper that clears or disables the variable must not make an unknown client "Claude Code".
        for value in ["0", "", "false"] {
            assert_eq!(
                Client::detect(None, |k| (k == "CLAUDECODE").then(|| value.to_string())),
                Client::Generic,
                "CLAUDECODE={value:?}"
            );
        }
    }

    #[test]
    fn instructions_name_this_clients_tools_and_fit_every_cap() {
        for c in Client::ALL.into_iter().chain([Client::Generic]) {
            let t = c.instructions(None);
            assert!(t.len() < 1024, "{c:?} instructions are {} bytes", t.len());
            let head = &t[..t.len().min(512)];
            assert!(
                head.contains(&c.tool_id("run")) && head.contains(&c.tool_id("fs")),
                "{c:?} names its tools only past the 512-byte cap"
            );
            assert!(
                t.contains("cwd") && t.contains("program") && t.contains("fall back"),
                "{c:?}"
            );
            if c != Client::Dsh {
                assert!(!t.contains("dsh"), "{c:?} instructions mention dsh");
            }
        }
        assert_eq!(Client::OpenCode.tool_id("run"), "qx_run");
        assert!(Client::Codex.instructions(None).contains("apply_patch"));
        assert!(Client::ClaudeCode.instructions(None).contains("`Write`, `Edit`, `Glob` and `Grep`"));
        assert!(Client::Codex.instructions(None).starts_with("qx replaces `exec_command` and `apply_patch`"));
        // omp's bash is hooked, so its text keeps the model on `bash` instead of replacing it.
        assert!(!Client::Omp.instructions(None).contains("replaces"));
    }

    #[test]
    fn a_project_is_named_in_the_instructions_and_a_long_one_is_not() {
        let p = std::path::Path::new("/home/me/proj_p");
        let t = Client::ClaudeCode.instructions(Some(p));
        assert!(t.contains("Leave `cwd` out to work in `/home/me/proj_p`; anywhere else (a git worktree, another repo), and for fs writes to a relative path, pass it on every call."), "{t}");
        assert!(!t.contains("@cd") && t.len() < 1024, "{t}");
        let long = std::path::PathBuf::from(format!("/{}", "x".repeat(299)));
        let t = Client::ClaudeCode.instructions(Some(&long));
        assert!(t.contains("work in the project folder;") && !t.contains("xxxx") && t.len() < 1024, "{t}");
        assert!(Client::ClaudeCode.instructions(None).contains("Pass `cwd` (qx is not told your workspace) and write paths relative to it; `@cd <dir>` sets a default once (relative fs writes still need `cwd`). "));
    }

    #[test]
    fn every_native_name_is_usable_inside_the_sentence() {
        for c in Client::ALL.into_iter().chain([Client::Generic]) {
            for n in [
                Native::Shell,
                Native::Read,
                Native::Write,
                Native::Edit,
                Native::Glob,
                Native::Grep,
            ] {
                let name = c.native(n);
                assert!(!name.is_empty(), "{c:?} {n:?}");
                assert!(!name.contains('`') || name.starts_with('`'), "{c:?} {n:?}: {name}");
            }
        }
        assert_eq!(Client::Dsh.native(Native::Write), "`write`");
        assert_eq!(Client::Codex.native(Native::Write), "`apply_patch`");
        assert_eq!(Client::Generic.native(Native::Write), "write");
    }

    #[test]
    fn setting_the_client_is_global_and_scoped_is_not() {
        let _global = lock_global();
        let previous = current();
        set_current(Client::Pi);
        assert_eq!(current(), Client::Pi);
        scoped(Client::Hermes, || {
            assert_eq!(current(), Client::Hermes);
            scoped(Client::Codex, || assert_eq!(current(), Client::Codex));
            assert_eq!(current(), Client::Hermes);
        });
        assert_eq!(current(), Client::Pi);
        set_current(previous);
    }
}
