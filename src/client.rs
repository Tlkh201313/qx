//! Per-client wording, tool ids and structured-output policy.
//!
//! Every CLI that speaks MCP names its own tools differently and surfaces results
//! differently: Codex shows the model only `structuredContent`, Hermes shows the
//! text and the JSON (so `stdout` appears twice), dsh, Claude Code and Hermes reject
//! a result that carries an `outputSchema` but no `structuredContent`. The server
//! therefore asks this module what to print instead of assuming dsh.

use std::sync::atomic::{AtomicU8, Ordering};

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
    /// Today's behavior: `outputSchema` plus `structuredContent` with `stdout`/`stderr`.
    Full,
    /// `structuredContent` without `stdout` and `stderr` (the text already carries them).
    Meta,
    /// No `outputSchema` in `tools/list`, no `structuredContent` in results.
    Off,
}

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

    fn index(self) -> u8 {
        match self {
            Native::Shell => 0,
            Native::Read => 1,
            Native::Write => 2,
            Native::Edit => 3,
            Native::Glob => 4,
            Native::Grep => 5,
        }
    }
}

impl Client {
    // Used by `qx setup` to walk every client it can register.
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

    // Used by `qx setup` to name each client in its own config.
    pub fn key(self) -> &'static str {
        match self {
            Client::Dsh => "dsh",
            Client::ClaudeCode => "claude-code",
            Client::Codex => "codex",
            Client::OpenCode => "opencode",
            Client::Hermes => "hermes",
            Client::Pi => "pi",
            Client::Cursor => "cursor",
            Client::Omp => "omp",
            Client::Antigravity => "antigravity",
            Client::Grok => "grok",
            Client::Generic => "generic",
            Client::Bench => "bench",
        }
    }

    /// The name the ledger files this client's calls under; `None` when qx cannot tell who called.
    pub fn ledger_key(self) -> Option<&'static str> {
        match self {
            Client::Generic => None,
            c => Some(c.key()),
        }
    }

    pub fn from_key(key: &str) -> Option<Client> {
        Some(match key.trim().to_ascii_lowercase().as_str() {
            "dsh" => Client::Dsh,
            "claude-code" | "claude" => Client::ClaudeCode,
            "codex" => Client::Codex,
            "opencode" | "open-code" => Client::OpenCode,
            "hermes" => Client::Hermes,
            "pi" => Client::Pi,
            "cursor" => Client::Cursor,
            "omp" | "oh-my-pi" => Client::Omp,
            "antigravity" => Client::Antigravity,
            "grok" | "grok-build" => Client::Grok,
            "generic" => Client::Generic,
            "bench" => Client::Bench,
            _ => return None,
        })
    }

    /// `QX_CLIENT`, then the exact `clientInfo.name`, then `CLAUDECODE=1`, then generic.
    /// Hermes reports the SDK default `mcp`, which is not distinctive, so it needs `QX_CLIENT`. Grok's shell
    /// reports `grok-shell-<server>`; its daemon says `Cursor`, as Cursor's own does, so it needs `QX_CLIENT` too.
    pub fn detect(client_info_name: Option<&str>, env: impl Fn(&str) -> Option<String>) -> Client {
        if let Some(c) = env("QX_CLIENT").as_deref().and_then(Client::from_key) {
            return c;
        }
        if let Some(name) = client_info_name {
            let named = match name {
                "dsh-mcp-client" => Some(Client::Dsh),
                "claude-code" => Some(Client::ClaudeCode),
                "codex-mcp-client" => Some(Client::Codex),
                "opencode" => Some(Client::OpenCode),
                "pi" => Some(Client::Pi),
                "cursor-vscode" => Some(Client::Cursor),
                "omp-coding-agent" => Some(Client::Omp),
                n if n.eq_ignore_ascii_case("antigravity")
                    || n.to_ascii_lowercase().starts_with("antigravity")
                    || n.to_ascii_lowercase().starts_with("gemini") =>
                {
                    Some(Client::Antigravity)
                }
                n if n.to_ascii_lowercase().starts_with("grok") => Some(Client::Grok),
                _ => None,
            };
            if let Some(c) = named {
                return c;
            }
        }
        if env("CLAUDECODE").as_deref() == Some("1") {
            return Client::ClaudeCode;
        }
        Client::Generic
    }

    /// How this client's model reaches the tool: OpenCode renames it, others use the
    /// server-qualified id, and a client qx cannot name gets a phrase instead.
    pub fn tool_id(self, tool: &str) -> String {
        match self {
            Client::OpenCode => format!("qx_{tool}"),
            // omp joins server and tool with one underscore (`mcp/tool-bridge.ts`).
            Client::Omp => format!("mcp__qx_{tool}"),
            // Cursor hides MCP tools behind one meta-tool; a server in ~/.cursor/mcp.json is `user-<name>`.
            Client::Cursor => format!("`CallMcpTool` (server `user-qx`, toolName `{tool}`)"),
            Client::Antigravity => format!("qx `{tool}`"),
            // The daemon reaches MCP tools through one meta-tool (namespace, toolName), the shell by the qualified id.
            Client::Grok => format!("`CallDynamicTool` (`user-qx`, `{tool}`) or `qx__{tool}`"),
            Client::Generic | Client::Bench => format!("the qx `{tool}` tool"),
            _ => format!("mcp__qx__{tool}"),
        }
    }

    /// The backticked name of the client's own tool, safe to drop into a sentence
    /// shaped `use the native {} tool`. The generic client names no tool, so it gets
    /// the bare role (`write`) and the sentence stays true.
    pub fn native(self, n: Native) -> &'static str {
        let named = match self {
            Client::Dsh => ["`pwsh`", "`read`", "`write`", "`edit`", "`glob`", "`grep`"],
            Client::ClaudeCode => ["`Bash`", "`Read`", "`Write`", "`Edit`", "`Glob`", "`Grep`"],
            Client::Codex => [
                "`exec_command`",
                "`exec_command`",
                "`apply_patch`",
                "`apply_patch`",
                "`exec_command`",
                "`exec_command`",
            ],
            Client::OpenCode => ["`shell`", "`read`", "`write`", "`edit`", "`glob`", "`grep`"],
            Client::Hermes => [
                "`terminal`",
                "`read_file`",
                "`write_file`",
                "`patch`",
                "`search_files`",
                "`search_files`",
            ],
            Client::Pi => ["`bash`", "`read`", "`write`", "`edit`", "`bash`", "`bash`"],
            Client::Omp => ["`bash`", "`read`", "`write`", "`edit`", "`glob`", "`grep`"],
            Client::Cursor => [
                "`run_terminal_cmd`",
                "`read_file`",
                "`edit_file`",
                "`edit_file`",
                "`file_search`",
                "`grep_search`",
            ],
            Client::Antigravity => [
                "`run_command`",
                "`read_file`",
                "`write_file`",
                "`edit_file`",
                "`run_command`",
                "`run_command`",
            ],
            Client::Grok => ["`Shell`", "`Read`", "`Write`", "`StrReplace`", "`Glob`", "`Grep`"],
            Client::Generic | Client::Bench => ["shell", "read", "write", "edit", "glob", "grep"],
        };
        named[n.index() as usize]
    }

    /// Whether a command that exits non-zero is reported as a tool error. dsh turns an error into a
    /// thrown exception, which its own shell tool never does for a failing exit code, so only the
    /// clients that treat a non-zero exit as a failed call keep that.
    pub fn exit_is_error(self) -> bool {
        // A red error block (and, in Claude Code, a cancelled parallel sibling) for `grep` finding nothing
        // or a test run failing is noise: the exit code is in the text. `QX_EXIT_ERROR=1` restores it.
        let _ = self;
        std::env::var("QX_EXIT_ERROR").ok().as_deref() == Some("1")
    }

    /// Whether several chats or subagents talk to one qx process, so that "you already have this text" may
    /// be said to one that never saw it.
    pub fn shares_server(self) -> bool {
        matches!(self, Client::ClaudeCode | Client::Grok | Client::Cursor)
    }

    pub fn structured(self) -> Structured {
        match self {
            // omp appends `structuredContent` to the text as JSON, so the model would read it twice. Grok
            // shows the text, and its daemon drops a whole reply whose structured copy fails the schema.
            Client::ClaudeCode | Client::Codex | Client::Cursor | Client::Omp | Client::Antigravity | Client::Grok => Structured::Off,
            Client::Hermes => Structured::Meta,
            Client::Dsh | Client::OpenCode | Client::Pi | Client::Generic | Client::Bench => Structured::Full,
        }
    }

    /// Server instructions, kept under 1024 bytes: Codex reads the first 512, Claude
    /// Code truncates at 4096, dsh fails above 32 KiB, and all three are paid per request.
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
    fn index(self) -> u8 {
        match self {
            Client::Dsh => 0,
            Client::ClaudeCode => 1,
            Client::Codex => 2,
            Client::OpenCode => 3,
            Client::Hermes => 4,
            Client::Pi => 5,
            Client::Cursor => 6,
            Client::Omp => 7,
            Client::Generic => 8,
            Client::Bench => 9,
            Client::Antigravity => 10,
            Client::Grok => 11,
        }
    }

    fn from_index(i: u8) -> Client {
        match i {
            0 => Client::Dsh,
            1 => Client::ClaudeCode,
            2 => Client::Codex,
            3 => Client::OpenCode,
            4 => Client::Hermes,
            5 => Client::Pi,
            6 => Client::Cursor,
            7 => Client::Omp,
            9 => Client::Bench,
            10 => Client::Antigravity,
            11 => Client::Grok,
            _ => Client::Generic,
        }
    }
}

/// The current session's client. Set from `QX_CLIENT` at startup and from
/// `clientInfo.name` on `initialize`; one process serves one session.
static CURRENT: AtomicU8 = AtomicU8::new(8);

thread_local! {
    /// A per-thread override for tests: the global is process-wide and tests run in parallel.
    static SCOPED: std::cell::Cell<Option<Client>> = const { std::cell::Cell::new(None) };
}

pub fn set_current(c: Client) {
    CURRENT.store(c.index(), Ordering::Relaxed);
}

pub fn current() -> Client {
    match SCOPED.with(|c| c.get()) {
        Some(c) => c,
        None => Client::from_index(CURRENT.load(Ordering::Relaxed)),
    }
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
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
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
    fn every_client_survives_the_trip_through_its_index() {
        for c in Client::ALL.into_iter().chain([Client::Generic, Client::Bench]) {
            assert_eq!(Client::from_index(c.index()), c);
            assert_eq!(Client::from_key(c.key()), Some(c));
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
        assert_eq!(Client::Bench.structured(), Client::Generic.structured());
        assert_eq!(Client::Bench.instructions(None), Client::Generic.instructions(None));
        assert!(!Client::ALL.contains(&Client::Bench), "`qx setup` must never configure the bench client");
    }

    #[test]
    fn the_ledger_names_every_client_but_the_generic_one() {
        for c in Client::ALL {
            assert_eq!(c.ledger_key(), Some(c.key()));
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
