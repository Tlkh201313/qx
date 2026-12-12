import { test } from "node:test";
import assert from "node:assert/strict";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const dir = mkdtempSync(join(tmpdir(), "qx-omp-"));

// The extension runs `<EXE> <subcommand> ...`: point EXE at node and let node run a script named
// after the subcommand in the cwd. The stubs below stand in for `qx cat`, `qx history` and `qx squeeze`.
process.chdir(dir);
const launcher = process.execPath;

const src = readFileSync(join(here, "qx.js"), "utf8").replaceAll("__QX_EXE__", launcher.replace(/\\/g, "\\\\"));
const ext = join(dir, "qx.mjs");
writeFileSync(ext, src);
const { default: register } = await import(pathToFileURL(ext).href);

// Fake omp: only `on` is used.
function load() {
  const handlers = {};
  register({ on: (name, fn) => (handlers[name] ??= []).push(fn) });
  return { handlers };
}

test("registers no tool and only the expected handlers", () => {
  const registered = [];
  const handlers = {};
  register({
    registerTool: (t) => registered.push(t),
    getAllTools: () => assert.fail("getAllTools must not be called"),
    on: (name, fn) => (handlers[name] ??= []).push(fn),
  });
  assert.deepEqual(registered, []);
  assert.deepEqual(Object.keys(handlers).sort(), ["context", "session.compacting", "session_shutdown", "session_start", "tool_result"]);
});

// Stubs for `qx cat <file>` and `qx history --brief`: behaviour comes from the `mode` file in the
// stub dir ("ok", "empty", "fail"), so each test picks one without reloading the extension. Each run
// appends its name to `ran`, so a test can tell whether the stub was spawned.
const stub = (name, out) =>
  writeFileSync(
    join(dir, name),
    `const fs = require("node:fs");
fs.appendFileSync(${JSON.stringify(join(dir, "ran"))}, ${JSON.stringify(name + "\n")});
const m = fs.readFileSync(${JSON.stringify(join(dir, "mode"))}, "utf8");
if (m === "fail") process.exit(1);
if (m === "ok") process.stdout.write(${JSON.stringify(out)});
`,
  );
stub("cat", "digest line 1\ndigest line 2\n");
stub("history", "git status\ncargo test\n");
const setMode = (m) => writeFileSync(join(dir, "mode"), m);
const ran = () => (existsSync(join(dir, "ran")) ? readFileSync(join(dir, "ran"), "utf8") : "");
const clearRan = () => rmSync(join(dir, "ran"), { force: true });

const BIG = "x".repeat(7000);
const readEvent = (path, over = {}) => ({
  toolName: "read",
  toolCallId: "t1",
  input: { path },
  content: [{ type: "text", text: BIG }],
  isError: false,
  ...over,
});
const fire = async (name, ...args) => {
  const { handlers } = load();
  assert.equal(handlers[name]?.length, 1);
  return handlers[name][0](...args);
};
const ctx = { cwd: dir };

test("tool_result replaces a big .json read with the digest and a line-range footer", async () => {
  setMode("ok");
  writeFileSync(join(dir, "data.json"), "a\nb\nc\n");
  const r = await fire("tool_result", readEvent("data.json"), ctx);
  assert.equal(r.content.length, 1);
  assert.equal(r.content[0].type, "text");
  assert.equal(
    r.content[0].text,
    "digest line 1\ndigest line 2\n[qx] digest of data.json; read data.json with a line range (data.json:N-M) for exact text",
  );
});

test("tool_result digests a read of an absolute path", async () => {
  setMode("ok");
  const abs = join(dir, "data.json");
  writeFileSync(abs, "a\n");
  const r = await fire("tool_result", readEvent(abs), ctx);
  assert.ok(r.content[0].text.endsWith(`[qx] digest of ${abs}; read ${abs} with a line range (${abs}:N-M) for exact text`));
});

test("tool_result leaves a missing file, URL and internal URI alone without spawning", async () => {
  setMode("ok");
  writeFileSync(join(dir, "data.json"), "a\n");
  clearRan();
  for (const p of ["missing.json", "https://example.com/data.json", "artifact://3.json", "subdir.json"]) {
    assert.equal(await fire("tool_result", readEvent(p), ctx), undefined, p);
  }
  assert.equal(ran(), "", "qx cat must not run");
});

test("tool_result leaves ranged, other-extension, small, error and failing-exe reads alone", async () => {
  setMode("ok");
  writeFileSync(join(dir, "data.json"), "a\n");
  for (const ev of [
    readEvent("data.json:1-50"),
    readEvent("data.json:raw"),
    readEvent("data.json:+20"),
    readEvent("main.rs"),
    readEvent("data.json", { content: [{ type: "text", text: "x".repeat(6000) }] }),
    readEvent("data.json", { isError: true }),
    readEvent("data.json", { toolName: "write" }),
  ]) {
    assert.equal(await fire("tool_result", ev, ctx), undefined, JSON.stringify(ev.input));
  }
  setMode("fail");
  assert.equal(await fire("tool_result", readEvent("data.json"), ctx), undefined);
  setMode("empty");
  assert.equal(await fire("tool_result", readEvent("data.json"), ctx), undefined);
});

test("tool_result keeps the original when the digest is not under 70% of it", async () => {
  setMode("ok");
  writeFileSync(join(dir, "data.json"), "a\n");
  const ev = readEvent("data.json", { content: [{ type: "text", text: "y".repeat(6500) }] });
  const { handlers } = load();
  // A 5000-char digest is over 70% of the 6500-char original.
  stub("cat", "z".repeat(5000));
  assert.equal(await handlers.tool_result[0](ev, ctx), undefined);
  stub("cat", "digest line 1\ndigest line 2\n");
});

// Stub `qx squeeze ...`: it records its args and stdin, and in mode "ok" prints a short digest.
writeFileSync(
  join(dir, "squeeze"),
  `const fs = require("node:fs");
const m = fs.readFileSync(${JSON.stringify(join(dir, "mode"))}, "utf8");
const input = fs.readFileSync(0, "utf8");
fs.writeFileSync(${JSON.stringify(join(dir, "squeezed.json"))}, JSON.stringify({ args: process.argv.slice(2), input, client: process.env.QX_CLIENT, path: process.env.PATH }));
if (m === "fail") process.exit(1);
if (m === "ok") process.stdout.write("squeezed\\n[qx] full output: spool.log\\n");
if (m === "long") process.stdout.write("z".repeat(8000));
`,
);
const OUT = "src/a.rs:1:text\n".repeat(400);
const TRAILER = "\n\nWall time: 2.00 seconds\n\nCommand exited with code 1";
const bashEvent = (command, over = {}) => ({
  toolName: "bash",
  toolCallId: "t2",
  input: { command },
  content: [{ type: "text", text: OUT.trimEnd() + TRAILER }],
  details: { exitCode: 1 },
  isError: true,
  ...over,
});
const seen = () => JSON.parse(readFileSync(join(dir, "squeezed.json"), "utf8"));

test("tool_result replaces a big bash result with the digest and keeps the trailer", async () => {
  setMode("ok");
  const r = await fire("tool_result", bashEvent("cargo test"), ctx);
  assert.deepEqual(r, {
    content: [{ type: "text", text: "squeezed\n[qx] full output: spool.log" + TRAILER }],
  });
  assert.ok(r.content[0].text.endsWith("Wall time: 2.00 seconds\n\nCommand exited with code 1"));
});

test("tool_result starts qx as omp's, keeping the rest of the environment", async () => {
  setMode("ok");
  await fire("tool_result", bashEvent("cargo test"), ctx);
  assert.equal(seen().client, "omp");
  assert.equal(seen().path, process.env.PATH);
});

test("tool_result runs qx squeeze with the model's command, exit code, cwd and ratio", async () => {
  setMode("ok");
  await fire("tool_result", bashEvent("cargo test -- --nocapture | head"), ctx);
  const s = seen();
  assert.deepEqual(s.args, [
    "--label",
    "cargo test -- --nocapture | head",
    "--code",
    "1",
    "--cwd",
    dir,
    "--max-ratio",
    "70",
  ]);
  // stdin is the body alone: no trailer.
  assert.equal(s.input, OUT.trimEnd());
});

test("tool_result resolves input.cwd against ctx.cwd", async () => {
  setMode("ok");
  await fire("tool_result", bashEvent("ls", { input: { command: "ls", cwd: "sub" } }), ctx);
  const args = seen().args;
  assert.equal(args[args.indexOf("--cwd") + 1], resolve(dir, "sub"));
});

test("tool_result takes the exit code from the notice, then the timeout flag, else 0", async () => {
  setMode("ok");
  const text = (tail) => [{ type: "text", text: OUT.trimEnd() + tail }];
  const code = () => seen().args[seen().args.indexOf("--code") + 1];
  await fire("tool_result", bashEvent("a", { details: undefined, content: text("\n\nCommand exited with code 7") }), ctx);
  assert.equal(code(), "7");
  await fire("tool_result", bashEvent("a", { details: { timedOut: true }, content: text("\n\n[Command timed out after 5 seconds]") }), ctx);
  assert.equal(code(), "124");
  await fire("tool_result", bashEvent("a", { details: {}, isError: false, content: text("\n\nWall time: 1.20 seconds") }), ctx);
  assert.equal(code(), "0");
  await fire("tool_result", bashEvent("a", { details: undefined, isError: false, content: text("") }), ctx);
  assert.equal(code(), "0");
});

test("tool_result keeps every omp notice verbatim after the digest", async () => {
  setMode("ok");
  const tail =
    "\n\nWall time: 12.00 seconds\n[raw output: artifact://4]\n[Output truncated: showing 400 of 900 lines]" +
    "\nRan in a copy of the busy session shell; changes here won't persist.\n\nCommand exited with code 2";
  const r = await fire("tool_result", bashEvent("make", { content: [{ type: "text", text: OUT.trimEnd() + tail }] }), ctx);
  assert.equal(r.content[0].text, "squeezed\n[qx] full output: spool.log" + tail);
  assert.equal(seen().input, OUT.trimEnd());
});

test("tool_result digests a successful bash result", async () => {
  setMode("ok");
  const ev = bashEvent("git log", { details: {}, isError: false, content: [{ type: "text", text: OUT }] });
  const r = await fire("tool_result", ev, ctx);
  assert.equal(r.content[0].text.startsWith("squeezed"), true);
});

test("tool_result leaves failing, empty, not-shorter and non-text bash results alone", async () => {
  for (const m of ["fail", "empty", "long"]) {
    setMode(m);
    assert.equal(await fire("tool_result", bashEvent("cargo test"), ctx), undefined, m);
  }
  setMode("ok");
  rmSync(join(dir, "squeezed.json"), { force: true });
  for (const ev of [
    bashEvent("x", { content: [{ type: "text", text: OUT }, { type: "image", data: "" }] }),
    bashEvent("x", { content: [{ type: "image", data: "" }] }),
    bashEvent("x", { content: undefined }),
    bashEvent("x", { content: [{ type: "text", text: "" + TRAILER }] }),
    bashEvent("x", { content: [{ type: "text", text: "  \n" }] }),
    bashEvent("x", { input: {} }),
    bashEvent("x", { input: { command: "" } }),
    bashEvent("x", { toolName: "grep" }),
  ]) {
    assert.equal(await fire("tool_result", ev, ctx), undefined, JSON.stringify(ev.content));
  }
  assert.ok(!existsSync(join(dir, "squeezed.json")), "squeeze must not even run");
});

test("session.compacting returns qx history lines as context", async () => {
  setMode("ok");
  const r = await fire("session.compacting", { type: "session.compacting", sessionId: "s", messages: [] }, ctx);
  assert.deepEqual(r, {
    context: [
      "Commands already run in this repo (from qx history; re-run only if files changed):",
      "git status",
      "cargo test",
    ],
  });
});

test("session.compacting returns nothing when qx prints nothing or fails", async () => {
  for (const m of ["empty", "fail"]) {
    setMode(m);
    assert.equal(await fire("session.compacting", { type: "session.compacting" }, ctx), undefined);
  }
});

// Re-read memory. omp's `read` result is a `[path#hash]` header, then `N:text` lines. The extension
// learns what the model holds from the `context` event: the messages about to be sent, as omp's
// deep copy of them. A read result that omp blanked, shook out or another extension rewrote is not
// in them, so it never makes a note.
const body = (from, to, text = (n) => `line ${n}`) =>
  Array.from({ length: to - from + 1 }, (_, i) => `${from + i}:${text(from + i)}`).join("\n");
const pageOf = (from, to, { key = "docs/A.md", hash = "71CF", text, rows = body(from, to, text) } = {}) =>
  `[${key}#${hash}]\n${rows}`;
// A `read` tool_result event: what omp is about to hand the model.
const readOf = (path, from, to, page, over) =>
  readEvent(path, { content: [{ type: "text", text: pageOf(from, to, page) }], ...over });
const noteOf = (ranges, ago, { key = "docs/A.md", hash = "71CF", footer = "" } = {}) => ({
  content: [
    {
      type: "text",
      text: `[${key}#${hash}]\n[qx] lines ${ranges} unchanged since your read ${ago} calls ago; the text is above in this conversation. Read it again to get the text.${footer}`,
    },
  ],
});
const other = () => ({ toolName: "grep", input: {}, content: [{ type: "text", text: "x" }], isError: false });

// The conversation omp sends: an assistant message with the tool call, then its tool result.
const chat = () => {
  const messages = [];
  let seq = 0;
  const add = (name, args, text, over = {}) => {
    const id = over.toolCallId ?? `call_${++seq}`;
    messages.push({ role: "assistant", content: [{ type: "text", text: "ok" }, { type: "toolCall", id, name, arguments: args }] });
    messages.push({ role: "toolResult", toolCallId: id, toolName: name, content: [{ type: "text", text }], isError: false, timestamp: 1, ...over });
    return messages[messages.length - 1];
  };
  return {
    messages,
    add,
    read: (path, from, to, page, over) => add("read", { path }, pageOf(from, to, page), over),
    other: () => add("grep", { pattern: "x" }, "x"),
  };
};

// One omp agent: its own factory run, so its own read memory. `see` fires the `context` event.
const agent = (agentCtx = ctx) => {
  const { handlers } = load();
  return {
    handlers,
    result: (ev, c = agentCtx) => handlers.tool_result[0](ev, c),
    see: (c) => handlers.context[0]({ type: "context", messages: structuredClone(c.messages) }, agentCtx),
  };
};
const seeing = async (c) => {
  const a = agent();
  await a.see(c);
  return a;
};

test("a read of lines the model already holds becomes a note that keeps the header", async () => {
  const c = chat();
  c.read("docs/A.md:1-50", 1, 50);
  const a = await seeing(c);
  assert.deepEqual(await a.result(readOf("docs/A.md:10-40", 10, 40)), noteOf("10-40", 1));
});

test("the context handler only watches: it returns nothing and leaves the messages alone", async () => {
  const c = chat();
  c.read("docs/A.md:1-50", 1, 50);
  const before = structuredClone(c.messages);
  const a = agent();
  assert.equal(await a.see(c), undefined);
  assert.deepEqual(c.messages, before);
  assert.equal(await a.handlers.context[0]({ type: "context", messages: undefined }, ctx), undefined);
  assert.equal(await a.handlers.context[0]({ type: "context" }, ctx), undefined);
});

test("nothing is noted before the first context event, and a tool_result never stores what it carries", async () => {
  const a = agent();
  assert.equal(await a.result(readOf("docs/A.md:1-50", 1, 50)), undefined);
  assert.equal(await a.result(readOf("docs/A.md:10-40", 10, 40)), undefined);
  await a.see(chat());
  assert.equal(await a.result(readOf("docs/A.md:10-40", 10, 40)), undefined);
});

test("the note counts tool results since the newest line was sent, in the snapshot and after it", async () => {
  const c = chat();
  c.read("docs/A.md:1-50", 1, 50);
  c.read("docs/A.md:51-100", 51, 100);
  for (let i = 0; i < 3; i++) c.other();
  const a = await seeing(c);
  assert.deepEqual(await a.result(readOf("docs/A.md:1-100", 1, 100)), noteOf("1-100", 4));
  const later = await seeing(c);
  await later.result(other());
  await later.result(other());
  assert.deepEqual(await later.result(readOf("docs/A.md:1-100", 1, 100)), noteOf("1-100", 6), "two results since the snapshot");
});

test("only a read with the same hash covers: a changed file is sent again", async () => {
  const c = chat();
  c.read("docs/A.md:1-50", 1, 50);
  const a = await seeing(c);
  assert.equal(await a.result(readOf("docs/A.md:10-40", 10, 40, { hash: "9B20" })), undefined);
  c.read("docs/A.md:1-50", 1, 50, { hash: "9B20" });
  await a.see(c);
  assert.deepEqual(await a.result(readOf("docs/A.md:10-40", 10, 40, { hash: "9B20" })), noteOf("10-40", 1, { hash: "9B20" }));
});

test("lines sent more than 100 tool results ago are sent again", async () => {
  for (const [others, expected] of [
    [98, noteOf("10-40", 99)],
    [99, noteOf("10-40", 100)],
    [100, undefined],
    [101, undefined],
  ]) {
    const c = chat();
    c.read("docs/A.md:1-50", 1, 50);
    for (let i = 0; i < others; i++) c.other();
    const a = await seeing(c);
    assert.deepEqual(await a.result(readOf("docs/A.md:10-40", 10, 40)), expected, `${others} results in between`);
  }
});

test("one old line in the range is enough to send the whole range again", async () => {
  const c = chat();
  c.read("docs/A.md:1-50", 1, 50);
  for (let i = 0; i < 70; i++) c.other();
  c.read("docs/A.md:51-100", 51, 100);
  for (let i = 0; i < 40; i++) c.other();
  const a = await seeing(c);
  assert.equal(await a.result(readOf("docs/A.md:1-100", 1, 100)), undefined);
  assert.equal(await a.result(readOf("docs/A.md:20-80", 20, 80)), undefined);
  assert.deepEqual(await a.result(readOf("docs/A.md:60-100", 60, 100)), noteOf("60-100", 43));
});

test("a line whose text differs under the same hash keeps the original", async () => {
  const c = chat();
  c.read("docs/A.md:1-50", 1, 50);
  const a = await seeing(c);
  const edited = (n) => (n === 20 ? "edited" : `line ${n}`);
  assert.equal(await a.result(readOf("docs/A.md:10-40", 10, 40, { text: edited })), undefined);
});

test("raw, conflicts, error, non-text, short, internal-URI, header-less and other-file reads are left alone", async () => {
  const c = chat();
  c.read("docs/A.md:1-50", 1, 50);
  const a = await seeing(c);
  const withImage = readOf("docs/A.md:10-40", 10, 40);
  withImage.content.push({ type: "image", data: "" });
  for (const [what, ev] of [
    ["raw", readOf("docs/A.md:raw", 10, 40)],
    ["raw with range", readOf("docs/A.md:10-40:raw", 10, 40)],
    ["conflicts", readOf("docs/A.md:conflicts", 10, 40)],
    ["error", readOf("docs/A.md:10-40", 10, 40, undefined, { isError: true })],
    ["non-text part", withImage],
    ["5 lines", readOf("docs/A.md:10-14", 10, 14)],
    ["internal URI", readOf("local://A.md:10-40", 10, 40)],
    ["no header", readEvent("docs/A.md:10-40", { content: [{ type: "text", text: body(10, 40) }] })],
    ["other file", readOf("docs/B.md:10-40", 10, 40, { key: "docs/B.md" })],
  ]) {
    assert.equal(await a.result(ev), undefined, what);
  }
});

test("a snapshot result that is not a plain numbered read of the file never covers a read", async () => {
  const c = chat();
  c.read("docs/A.md:1-50", 1, 50, undefined, { isError: true });
  c.read("docs/A.md:raw", 1, 50);
  c.read("docs/A.md:conflicts", 1, 50);
  c.read("local://A.md:1-50", 1, 50);
  c.add("write", { path: "docs/A.md" }, pageOf(1, 50));
  c.messages.push({ role: "toolResult", toolCallId: "orphan", toolName: "read", content: [{ type: "text", text: pageOf(1, 50) }], isError: false });
  c.read("docs/A.md:1-50", 1, 50).content.push({ type: "image", data: "" });
  const a = await seeing(c);
  assert.equal(await a.result(readOf("docs/A.md:10-40", 10, 40)), undefined);
});

test("a result that omp superseded, another extension excerpted, or a shake moved is sent again", async () => {
  const replaced = {
    superseded: { content: [{ type: "text", text: "[Superseded by a newer read of this file]" }], prunedAt: 1 },
    excerpt: { content: [{ type: "text", text: "## excerpt\nline 1\nline 2\nctx_search(...) searches the whole output (9000 B)" }] },
    shaken: { content: [{ type: "text", text: "[Output moved to local://7.log]" }] },
  };
  for (const [what, change] of Object.entries(replaced)) {
    const c = chat();
    const first = c.read("docs/A.md:1-50", 1, 50);
    const a = await seeing(c);
    Object.assign(first, change);
    await a.see(c);
    assert.equal(await a.result(readOf("docs/A.md:10-40", 10, 40)), undefined, what);
  }
  const c = chat();
  c.add("read", { path: "docs/A.md:1-50" }, "## excerpt\nline 1\nctx_search(...) searches the whole output (9000 B)");
  assert.equal(await (await seeing(c)).result(readOf("docs/A.md:10-40", 10, 40)), undefined, "excerpt from the start");
});

test("a result changed in the middle between two snapshots is read again", async () => {
  const c = chat();
  const first = c.read("docs/A.md:1-50", 1, 50);
  const a = await seeing(c);
  first.content[0].text = first.content[0].text.replace("20:line 20", "20:edited");
  await a.see(c);
  assert.equal(await a.result(readOf("docs/A.md:10-40", 10, 40)), undefined);
});

test("after /clear or a new conversation the lines are sent again", async () => {
  const c = chat();
  c.read("docs/A.md:1-50", 1, 50);
  const a = await seeing(c);
  await a.see({ messages: [] });
  assert.equal(await a.result(readOf("docs/A.md:10-40", 10, 40)), undefined);
  await a.see(c);
  assert.deepEqual(await a.result(readOf("docs/A.md:12-30", 12, 30)), noteOf("12-30", 1), "the snapshot is the whole truth");
});

test("the same path and selector is always read again, and so is a bare read after a range read", async () => {
  const c = chat();
  c.read("docs/A.md:10-40", 10, 40);
  c.read("docs/B.md:1-50", 1, 50, { key: "docs/B.md" });
  const a = await seeing(c);
  assert.equal(await a.result(readOf("docs/A.md:10-40", 10, 40)), undefined);
  assert.equal(await a.result(readOf("docs/B.md", 1, 50, { key: "docs/B.md" })), undefined);
});

test("a range read inside an earlier whole-file read is noted: a range never supersedes a whole read", async () => {
  const c = chat();
  c.read("docs/A.md", 1, 50);
  const a = await seeing(c);
  assert.deepEqual(await a.result(readOf("docs/A.md:10-40", 10, 40)), noteOf("10-40", 1));
});

test("the same file under another spelling of its path is a different read to omp, so it is noted", async () => {
  const c = chat();
  c.read("C:/work/docs/A.md", 1, 50);
  const a = await seeing(c);
  assert.deepEqual(await a.result(readOf("docs/A.md", 1, 50)), noteOf("1-50", 1));
});

test("after a note, the next read of that file returns the text whatever its selector or path", async () => {
  for (const [what, path, from, to] of [
    ["a wider range", "docs/A.md:10-41", 10, 41],
    ["a narrower range", "docs/A.md:12-30", 12, 30],
    ["the whole file", "docs/A.md", 1, 50],
    ["an absolute path", "C:/work/docs/A.md:10-40", 10, 40],
  ]) {
    const c = chat();
    c.read("C:/work/docs/A.md:1-50", 1, 50);
    const a = await seeing(c);
    assert.deepEqual(await a.result(readOf("docs/A.md:10-40", 10, 40)), noteOf("10-40", 1), what);
    assert.equal(await a.result(readOf(path, from, to)), undefined, what);
    assert.deepEqual(await a.result(readOf("docs/A.md:10-40", 10, 40)), noteOf("10-40", 3), `${what}: notes again`);
  }
});

test("two files noted in one batch and read again in one batch get the text, then a fresh read is noted", async () => {
  const c = chat();
  c.read("C:/work/docs/A.md:1-50", 1, 50);
  c.read("C:/work/docs/B.md:1-50", 1, 50, { key: "docs/B.md" });
  const a = await seeing(c);
  const readA = (from, to) => readOf(`docs/A.md:${from}-${to}`, from, to);
  const readB = (from, to) => readOf(`docs/B.md:${from}-${to}`, from, to, { key: "docs/B.md" });
  assert.deepEqual(await a.result(readA(10, 40)), noteOf("10-40", 2));
  assert.deepEqual(await a.result(readB(10, 40)), noteOf("10-40", 2, { key: "docs/B.md" }));
  assert.equal(await a.result(readA(10, 41)), undefined, "A text");
  assert.equal(await a.result(readB(10, 41)), undefined, "B text");
  assert.deepEqual(await a.result(readA(12, 30)), noteOf("12-30", 6), "a fresh overlapping read is noted again");
});

test("the note lists the line ranges of a gapped result and keeps omp's footer", async () => {
  const c = chat();
  c.read("docs/A.md:1-50", 1, 50);
  const a = await seeing(c);
  const footer = "[Showing lines 5-41 of 300. Use :42- to continue]";
  const rows = `${body(5, 9)}\n…\n${body(30, 41)}\n\n${footer}`;
  assert.deepEqual(
    await a.result(readOf("docs/A.md:5-9,30-41", 5, 41, { rows })),
    noteOf("5-9, 30-41", 1, { footer: `\n${footer}` }),
  );
});

test("the note gives a lone line as a number", async () => {
  const c = chat();
  c.read("docs/A.md:1-50", 1, 50);
  const a = await seeing(c);
  const rows = `${body(3, 3)}\n…\n${body(10, 17)}`;
  assert.deepEqual(await a.result(readOf("docs/A.md:3,10-17", 3, 17, { rows })), noteOf("3, 10-17", 1));
});

test("session_start makes the agent forget what it was sent", async () => {
  const c = chat();
  c.read("docs/A.md:1-50", 1, 50);
  const a = await seeing(c);
  await a.handlers.session_start[0]({ type: "session_start" }, ctx);
  assert.equal(await a.result(readOf("docs/A.md:10-40", 10, 40)), undefined);
  await a.see(c);
  assert.deepEqual(await a.result(readOf("docs/A.md:12-30", 12, 30)), noteOf("12-30", 1), "the next snapshot brings it back");
});

test("session.compacting forgets nothing: omp may drop that compaction, and the snapshot shows a committed one", async () => {
  setMode("ok");
  const c = chat();
  c.read("docs/A.md:1-50", 1, 50);
  const a = await seeing(c);
  const compacting = () => a.handlers["session.compacting"][0]({ type: "session.compacting" }, ctx);
  await compacting();
  assert.deepEqual(await a.result(readOf("docs/A.md:10-40", 10, 40)), noteOf("10-40", 1), "the memory is kept");
  await compacting();
  assert.equal(await a.result(readOf("docs/A.md:12-30", 12, 30)), undefined, "the answer to a note still gets the text");
});

test("a read by another agent on the same runner (an advisor) is neither noted nor counted", async () => {
  const main = { cwd: dir, agent: { kind: "main", id: "Main" } };
  const advisor = { cwd: dir, agent: { kind: "sub", id: "advisor" } };
  const c = chat();
  c.read("docs/A.md:1-50", 1, 50);
  const a = agent(main);
  await a.see(c);
  assert.equal(await a.result(readOf("docs/A.md:10-40", 10, 40), advisor), undefined);
  await a.result(other(), advisor);
  assert.deepEqual(await a.result(readOf("docs/A.md:10-40", 10, 40)), noteOf("10-40", 1));
});

test("a read in one agent never becomes a note in another", async () => {
  const c = chat();
  c.read("docs/A.md:1-50", 1, 50);
  const parent = await seeing(c);
  const child = agent();
  assert.equal(await child.result(readOf("docs/A.md:10-40", 10, 40)), undefined);
  const own = chat();
  own.read("docs/B.md:1-50", 1, 50, { key: "docs/B.md" });
  await child.see(own);
  assert.equal(await child.result(readOf("docs/A.md:10-40", 10, 40)), undefined);
  assert.deepEqual(await parent.result(readOf("docs/A.md:10-40", 10, 40)), noteOf("10-40", 1));
});

// A note leans on lines sent earlier. omp compacts after the turn that made the note, keeping the
// recent tail and summarizing what came before, so the lines can be gone while the note stays.
const noted = async (a, c, id = "note1") => {
  const note = await a.result(readOf("docs/A.md:10-40", 10, 40, undefined, { toolCallId: id }));
  assert.deepEqual(note, noteOf("10-40", 1));
  return c.add("read", { path: "docs/A.md:10-40" }, note.content[0].text, { toolCallId: id });
};
const afterCompaction = (c, keep) => ({
  messages: [{ role: "compactionSummary", summary: "earlier work", timestamp: 1 }, ...c.messages.slice(-keep)],
});
const notedChat = async () => {
  const c = chat();
  c.read("docs/A.md:1-50", 1, 50);
  const a = await seeing(c);
  const note = await noted(a, c);
  return { c, a, note };
};

test("a note whose source a compaction summarized is sent as the text it replaced", async () => {
  const { c, a } = await notedChat();
  assert.equal(await a.see(c), undefined, "while the source is there there is nothing to repair");
  const tail = afterCompaction(c, 2);
  const out = await a.see(tail);
  assert.deepEqual(out.messages.map((m) => m.role), ["compactionSummary", "assistant", "toolResult"]);
  assert.deepEqual(out.messages[2].content, [{ type: "text", text: pageOf(10, 40) }]);
  assert.deepEqual(out.messages.slice(0, 2), tail.messages.slice(0, 2), "nothing else is touched");
  assert.deepEqual(await a.see(tail), out, "the next request gets the same repair");
});

test("a note is sent as text when only some of its lines are still held, not when another read holds them", async () => {
  const c = chat();
  c.read("docs/A.md:1-25", 1, 25);
  c.read("docs/A.md:20-50", 20, 50);
  const a = await seeing(c);
  await noted(a, c);
  const part = await a.see(afterCompaction(c, 4));
  assert.deepEqual(part.messages[4].content, [{ type: "text", text: pageOf(10, 40) }], "lines 10-19 went with the first read");
  c.read("docs/A.md:5-45", 5, 45);
  assert.equal(await a.see(afterCompaction(c, 6)), undefined, "a later read holds lines 10-40");
});

test("a note omp blanked, or a result that merely shares its id, is left as it is", async () => {
  const blank = await notedChat();
  blank.note.content = [{ type: "text", text: "[Superseded by a newer read of this file]" }];
  assert.equal(await blank.a.see(afterCompaction(blank.c, 2)), undefined);
  const clash = await notedChat();
  clash.note.content = [{ type: "text", text: pageOf(1, 20) }];
  assert.equal(await clash.a.see(afterCompaction(clash.c, 2)), undefined);
});

test("a snapshot of only part of the conversation does not make the agent forget a note, several in a row do", async () => {
  const { c, a } = await notedChat();
  await a.see({ messages: c.messages.slice(0, 2) });
  await a.see({ messages: [] });
  assert.ok(await a.see(afterCompaction(c, 2)), "two snapshots without the note");
  await a.see(c);
  await a.see({ messages: [] });
  await a.see({ messages: [] });
  assert.ok(await a.see(afterCompaction(c, 2)), "the count starts over whenever the note is seen");
  const gone = await notedChat();
  for (let i = 0; i < 3; i++) await gone.a.see({ messages: [] });
  const out = await gone.a.see(afterCompaction(gone.c, 2));
  assert.equal(out.messages[2].content[0].text, rereadOf("10-40"), "three snapshots without the note: only the instruction is left");
});

// The conversation on disk keeps a note as the extension returned it, and a new process has no memory
// of the text behind it. A note found without its lines is turned into an instruction to read again.
const noteText = (ranges, opts) => noteOf(ranges, 1, opts).content[0].text;
const rereadOf = (ranges, { key = "docs/A.md", hash = "71CF", path = `docs/A.md:${ranges.replaceAll(", ", ",")}`, footer = "" } = {}) =>
  `[${key}#${hash}]\n[qx] lines ${ranges} were sent earlier and are no longer in this conversation; read ${path} again to get the text.${footer}`;
const resumed = async () => {
  const a = agent();
  await a.handlers.session_start[0]({ type: "session_start" }, ctx);
  return a;
};
const summary = { role: "compactionSummary", summary: "earlier work", timestamp: 1 };

test("after a restart, a saved note whose lines are gone becomes an instruction to read the file again", async () => {
  const c = chat();
  c.add("read", { path: "docs/A.md:10-40" }, noteText("10-40"));
  const saved = { messages: [summary, ...c.messages] };
  const a = await resumed();
  const out = await a.see(saved);
  assert.deepEqual(out.messages.slice(0, 2), saved.messages.slice(0, 2), "nothing else is touched");
  assert.deepEqual(out.messages[2].content, [{ type: "text", text: rereadOf("10-40") }]);
  assert.deepEqual(await a.see(saved), out, "the same bytes on every request");
  assert.deepEqual(await (await resumed()).see(saved), out, "and in every process");
});

test("a saved note is left alone while reads in the conversation hold its lines", async () => {
  const c = chat();
  c.read("docs/A.md:1-25", 1, 25);
  c.read("docs/A.md:20-50", 20, 50);
  c.add("read", { path: "docs/A.md:10-40" }, noteText("10-40"));
  const a = await resumed();
  assert.equal(await a.see(c), undefined);
  const out = await a.see({ messages: [...c.messages.slice(0, 2), ...c.messages.slice(4)] });
  assert.equal(out.messages[3].content[0].text, rereadOf("10-40"), "lines 26-40 are held by nothing now");
});

test("a saved note keeps its ranges and footer, names the call's path, and needs the same file version", async () => {
  const footer = "[Showing lines 30-41 of 60. Use :42- to continue]";
  const c = chat();
  c.read("docs/A.md:1-20", 1, 20);
  c.add("read", { path: "C:/work/docs/A.md:5-9,30-41" }, noteText("5-9, 30-41", { footer: `\n${footer}` }));
  const a = await resumed();
  const out = await a.see(c);
  assert.equal(out.messages[3].content[0].text, rereadOf("5-9, 30-41", { path: "C:/work/docs/A.md:5-9,30-41", footer: `\n${footer}` }));
  const changed = chat();
  changed.read("docs/A.md:1-50", 1, 50, { hash: "9B20" });
  changed.add("read", { path: "docs/A.md:10-40" }, noteText("10-40"));
  const edited = await (await resumed()).see(changed);
  assert.equal(edited.messages[3].content[0].text, rereadOf("10-40"), "the file changed since: lines 10-40 are not those");
});

test("a saved note whose call is gone names the file and ranges from its header", async () => {
  const c = chat();
  c.messages.push({ role: "toolResult", toolCallId: "orphan", toolName: "read", content: [{ type: "text", text: noteText("5-9, 30-41") }], isError: false });
  const out = await (await resumed()).see({ messages: [summary, ...c.messages] });
  assert.equal(out.messages[1].content[0].text, rereadOf("5-9, 30-41", { path: "docs/A.md:5-9,30-41" }));
});

test("only a note in exactly the shape qx makes is rewritten", async () => {
  const lookalikes = [
    ["another wording", noteText("10-40").replace("unchanged since", "same since")],
    ["a row after the note that is not a footer", `${noteText("10-40")}\nline 11`],
    ["no header", noteText("10-40").split("\n").slice(1).join("\n")],
    ["a range list gone wrong", noteText("10-40").replace("10-40", "10-")],
  ];
  for (const [what, text] of lookalikes) {
    const c = chat();
    c.add("read", { path: "docs/A.md:10-40" }, text);
    assert.equal(await (await resumed()).see({ messages: [summary, ...c.messages] }), undefined, what);
  }
  const c = chat();
  c.add("grep", { pattern: "x" }, noteText("10-40"));
  assert.equal(await (await resumed()).see({ messages: [summary, ...c.messages] }), undefined, "a result of another tool");
});

test("live steering that drops the note from memory leaves the saved-note rule to say the text is gone", async () => {
  const { c, a } = await notedChat();
  for (let i = 0; i < 3; i++) await a.see({ messages: [{ role: "user", content: [{ type: "text", text: "steer" }] }] });
  const out = await a.see(afterCompaction(c, 2));
  assert.equal(out.messages[2].content[0].text, rereadOf("10-40"));
});

test("a bare data-file read keeps its text while an earlier read of that file is in the conversation", async () => {
  setMode("ok");
  writeFileSync(join(dir, "data.json"), "a\n");
  writeFileSync(join(dir, "other.json"), "a\n");
  // omp counts the digest as a complete read of the file and blanks the earlier range reads for it.
  const c = chat();
  c.read("data.json:1-50", 1, 50, { key: "data.json" });
  const a = await seeing(c);
  assert.equal(await a.result(readEvent("data.json")), undefined);
  assert.ok((await a.result(readEvent("other.json"))).content[0].text.startsWith("digest line 1"));
  assert.ok((await agent().result(readEvent("data.json"))).content[0].text.startsWith("digest line 1"));
});

test("QX_READ_MEMORY=off in either case keeps every read result", async () => {
  for (const value of ["off", "OFF"]) {
    const before = process.env.QX_READ_MEMORY;
    process.env.QX_READ_MEMORY = value;
    let a;
    try {
      a = agent();
    } finally {
      if (before === undefined) delete process.env.QX_READ_MEMORY;
      else process.env.QX_READ_MEMORY = before;
    }
    assert.equal(a.handlers.context, undefined, `${value}: no context handler, so omp makes no copy of the conversation`);
    assert.equal(await a.result(readOf("docs/A.md:1-50", 1, 50)), undefined, value);
    assert.equal(await a.result(readOf("docs/A.md:10-40", 10, 40)), undefined, value);
  }
});

// Stub `qx near <path> --cwd D`: it records its args; mode "ok" prints two paths, "many" prints five.
writeFileSync(
  join(dir, "near"),
  `const fs = require("node:fs");
fs.appendFileSync(${JSON.stringify(join(dir, "ran"))}, "near\\n");
fs.writeFileSync(${JSON.stringify(join(dir, "near.json"))}, JSON.stringify(process.argv.slice(2)));
const m = fs.readFileSync(${JSON.stringify(join(dir, "mode"))}, "utf8");
if (m === "fail") process.exit(1);
if (m === "ok") process.stdout.write("src/read.rs\\nsrc/fsops/read.rs\\n");
if (m === "many") process.stdout.write("a\\nb\\nc\\nd\\ne\\n");
`,
);
const readError = (text, path = "src/raed.rs", over = {}) => ({
  toolName: "read",
  toolCallId: "t3",
  input: { path },
  content: [{ type: "text", text }],
  isError: true,
  ...over,
});
const nearArgs = () => JSON.parse(readFileSync(join(dir, "near.json"), "utf8"));

test("tool_result adds the paths close to a read of a missing file", async () => {
  setMode("ok");
  const r = await fire("tool_result", readError("Path 'src/raed.rs' not found"), ctx);
  assert.deepEqual(r, {
    content: [{ type: "text", text: "Path 'src/raed.rs' not found\nDid you mean: src/read.rs, src/fsops/read.rs" }],
  });
  assert.deepEqual(nearArgs(), ["src/raed.rs", "--cwd", dir]);
  // The path comes from the error text; failing that, from the input without its line selector.
  await fire("tool_result", readError("File not found: src/other.rs", "src/raed.rs:10-20"), ctx);
  assert.deepEqual(nearArgs(), ["src/other.rs", "--cwd", dir]);
  await fire("tool_result", readError("ENOENT: no such file or directory, open 'x'", "src/raed.rs:raw"), ctx);
  assert.deepEqual(nearArgs(), ["src/raed.rs", "--cwd", dir]);
  setMode("many");
  const r2 = await fire("tool_result", readError("Path 'x' not found", "x"), ctx);
  assert.equal(r2.content[0].text, "Path 'x' not found\nDid you mean: a, b, c");
});

test("tool_result leaves a read that worked, any other error and a failing qx near alone", async () => {
  setMode("ok");
  clearRan();
  for (const ev of [
    readError("Path 'x' not found", "x", { isError: false }),
    readError("Permission denied: x", "x"),
    readError("Path 'x' not found", "x", { toolName: "write" }),
    readError("Path 'x' not found", "x", { content: [{ type: "image", data: "" }] }),
  ]) {
    assert.equal(await fire("tool_result", ev, ctx), undefined, JSON.stringify(ev.content));
  }
  assert.equal(ran(), "", "qx near must not run");
  for (const m of ["fail", "empty"]) {
    setMode(m);
    assert.equal(await fire("tool_result", readError("Path 'x' not found", "x"), ctx), undefined, m);
  }
});

test("tool_result keeps the did-you-mean line qx squeeze adds to output it did not shrink", async () => {
  const original = readFileSync(join(dir, "squeeze"), "utf8");
  writeFileSync(
    join(dir, "squeeze"),
    `const input = require("node:fs").readFileSync(0, "utf8");
process.stdout.write(input + "\\n[qx] src/raed.rs not found; did you mean: src/read.rs\\n");`,
  );
  try {
    const body = "cat: src/raed.rs: No such file or directory";
    const ev = bashEvent("cat src/raed.rs", { content: [{ type: "text", text: body + TRAILER }] });
    const r = await fire("tool_result", ev, ctx);
    assert.equal(r.content[0].text, `${body}\n[qx] src/raed.rs not found; did you mean: src/read.rs${TRAILER}`);
  } finally {
    writeFileSync(join(dir, "squeeze"), original);
  }
});

test("tool_result gives an internal URL no suggestions", async () => {
  setMode("ok");
  clearRan();
  for (const p of ["memory://root/MAIN.md", "local://README.md", "HTTPS://example.com/a.md"]) {
    assert.equal(await fire("tool_result", readError(`Path '${p}' not found`, p), ctx), undefined, p);
  }
  assert.equal(ran(), "", "qx near must not run");
});

test("tool_result adds no second copy of a did-you-mean line the output already has", async () => {
  const original = readFileSync(join(dir, "squeeze"), "utf8");
  const note = "[qx] src/raed.rs not found; did you mean: src/read.rs";
  writeFileSync(
    join(dir, "squeeze"),
    `const input = require("node:fs").readFileSync(0, "utf8");
process.stdout.write(input + "\\n${note}\\n");`,
  );
  try {
    const body = `cat: src/raed.rs: No such file or directory\n${note}`;
    const ev = bashEvent("qx cat src/raed.rs", { content: [{ type: "text", text: body + TRAILER }] });
    assert.equal(await fire("tool_result", ev, ctx), undefined);
  } finally {
    writeFileSync(join(dir, "squeeze"), original);
  }
});
