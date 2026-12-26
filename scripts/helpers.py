"""helpers.py <git.exe>..: what does a git child (filter, textconv, external diff, hook) see, and does git itself
change its answer, when LC_CTYPE is given to git? git is started as qx starts it: the real exe, git's folders on PATH,
no LC_* or LANG."""
import hashlib, json, os, statistics, subprocess, sys, tempfile, time
from pathlib import Path

T = Path(tempfile.mkdtemp(prefix="hlp_"))
BASE = {k: v for k, v in os.environ.items() if k.upper() not in ("LC_ALL", "LC_CTYPE", "LANG") and not k.upper().startswith("GIT_")}
VALUES = [None, ".ACP", ".1252", "C", "C.UTF-8", "C.CP1252", "C.1252", ".UTF-8", ""]


def env_for(git, value, **extra):
    root = Path(git).parents[2]
    e = dict(BASE, PATH=os.pathsep.join([str(Path(git).parent), str(root / "usr" / "bin"), BASE.get("PATH", BASE.get("Path", ""))]), **extra)
    if value is not None:
        e["LC_CTYPE"] = value
    return e


def run(git, cwd, *args, value=None, **extra):
    t = time.perf_counter()
    r = subprocess.run([git, *args], cwd=cwd, env=env_for(git, value, **extra), stdin=subprocess.DEVNULL, capture_output=True, timeout=60)
    return (time.perf_counter() - t) * 1e3, r.returncode, r.stdout, r.stderr


def sh_hook(path, body):
    path.write_bytes(("#!/bin/sh\n" + body).encode())


E_ACUTE = r'\303\251'
PROBE = ('printf "%s ctype=[%s] charmap=%s wc_m=%s len=%s awk=%s\\n" "$1" "${LC_CTYPE-unset}" "$(locale charmap)" '
         '"$(printf \'' + E_ACUTE + '\' | wc -m)" "$(x=$(printf \'' + E_ACUTE + '\'); echo ${#x})" '
         '"$(printf \'' + E_ACUTE + '\' | awk \'{print length($0)}\')" >> "$PROBE"\n')

for git in sys.argv[1:]:
    root = Path(git).parents[2]
    version = run(git, T, "--version")[2].decode().strip()
    print(f"\n######## {version} at {git}")
    print("share/locale:", (Path(git).parents[1] / "share" / "locale").is_dir(), "mo files:", len(list((Path(git).parents[1] / "share").glob("locale/*/LC_MESSAGES/git.mo"))))
    print("system config:")
    print(run(git, T, "config", "--system", "--list")[2].decode(errors="replace"))
    d = T / hashlib.md5(git.encode()).hexdigest()[:6]
    d.mkdir()
    run(git, d, "init", "-q", "-b", "main")
    for k, v in (("user.name", "t"), ("user.email", "t@t"), ("core.autocrlf", "false")):
        run(git, d, "config", k, v)
    helpers = T / f"bin-{d.name}"
    helpers.mkdir()
    sh_hook(helpers / "clean.sh", PROBE.replace('"$1"', '"filter"') + "cat\n")
    sh_hook(helpers / "textconv.sh", PROBE.replace('"$1"', '"textconv"') + 'cat "$1"\n')
    sh_hook(helpers / "extdiff.sh", PROBE.replace('"$1"', '"extdiff"') + "echo ext\n")
    sh_hook(helpers / "fsm.sh", PROBE.replace('"$1"', '"fsmonitor"') + "printf 'tok\\0/\\0'\n")
    pl = helpers / "textconv.pl"
    pl.write_bytes(b'#!/usr/bin/perl\nopen(my $o, ">>", $ENV{PROBE}); printf $o "perl ctype=[%s]\\n", $ENV{LC_CTYPE} // "unset";\nprint "x\\n";\n')
    p = lambda f: (helpers / f).as_posix()
    (d / ".gitattributes").write_bytes(b"*.flt filter=probe\n*.tc diff=probe\n*.pl diff=perl\n*.docx diff=astextplain\n*.pdf diff=astextplain\n")
    run(git, d, "config", "filter.probe.clean", f"sh {p('clean.sh')}")
    run(git, d, "config", "diff.probe.textconv", f"sh {p('textconv.sh')}")
    run(git, d, "config", "diff.perl.textconv", f"perl {p('textconv.pl')}")
    files = {"a.flt": "one\n", "a.tc": "one\n", "a.pl": "one\n", "a.docx": "not a real docx\n", "a.pdf": "not a real pdf\n", "a.txt": "caf\u00e9 \u00c9t\u00e9\n", "\u00da.log": "x"}
    for f, body in files.items():
        (d / f).write_text(body, encoding="utf-8")
    (d / ".gitignore").write_bytes("\u00ca.log\n".encode())
    probe = T / f"probe-{d.name}.txt"
    run(git, d, "add", ".gitattributes", ".gitignore", "a.flt", "a.tc", "a.pl", "a.docx", "a.pdf", "a.txt", PROBE=probe.as_posix())
    run(git, d, "commit", "-qm", "one \u00e9", PROBE=probe.as_posix())
    for f in ("a.flt", "a.tc", "a.pl", "a.docx", "a.pdf", "a.txt"):
        (d / f).write_text("two " + files[f], encoding="utf-8")

    probes = [
        ("status --short (sh clean filter)", ["status", "--short"], {}),
        ("diff --stat", ["diff", "--stat"], {}),
        ("diff a.tc (sh textconv)", ["diff", "--", "a.tc"], {}),
        ("diff a.pl (perl textconv)", ["diff", "--", "a.pl"], {}),
        ("diff a.docx (git's own astextplain)", ["diff", "--", "a.docx"], {}),
        ("diff a.txt external diff", ["diff", "--ext-diff", "--", "a.txt"], {"GIT_EXTERNAL_DIFF": f"sh {p('extdiff.sh')}"}),
        ("status with fsmonitor hook", ["-c", f"core.fsmonitor={p('fsm.sh')}", "status", "--short"], {}),
    ]
    baseline = {}
    for value in VALUES:
        print(f"\n== LC_CTYPE={value!r}")
        for name, args, extra in probes:
            # A racily clean index would skip the filter: make the file look changed every time.
            os.utime(d / "a.flt")
            probe.write_text("")
            _, code, out, err = run(git, d, *args, value=value, PROBE=probe.as_posix(), **extra)
            seen = sorted(set(probe.read_text(errors="replace").split("\n")) - {""})
            key = (code, out, err)
            if value is None:
                baseline[name] = (key, seen)
            same_out = out == baseline[name][0][1]
            print(f"  {name}: exit {code}, stdout {'same' if same_out else 'DIFFERENT'}, stderr {err[:300]!r}")
            for line in seen:
                print(f"      child: {line}{'' if seen == baseline[name][1] else '   <- not as without the variable'}")

    print("\n== git's own answers: with the variable, against nothing")
    own = [["status", "--short", "--untracked-files=all"], ["grep", "-ohP", r"\w+", "--", "a.txt"], ["grep", "-ciP", "\u00c9", "--", "a.txt"],
           ["grep", "-i", "\u00c9T\u00c9", "--", "a.txt"], ["log", "--oneline", "-1"], ["branch", "-v"]]
    (d / "podir").mkdir(exist_ok=True)
    for label, extra in (("as installed", {}), ("a translation folder exists (GIT_TEXT_DOMAIN_DIR)", {"GIT_TEXT_DOMAIN_DIR": str(T)})):
        print(f"  -- {label}")
        want = [run(git, d, *a, PROBE=probe.as_posix(), **extra)[1:] for a in own]
        for value in VALUES[1:]:
            differ = [" ".join(a) for a, w in zip(own, want) if run(git, d, *a, value=value, PROBE=probe.as_posix(), **extra)[1:] != w]
            print(f"     {value!r}: {differ or 'all same'}")

    print("\n== time of rev-parse --git-dir, ms (median of 40, alternating)")
    times = {repr(v): [] for v in VALUES}
    for _ in range(40):
        for v in VALUES:
            times[repr(v)].append(run(git, d, "rev-parse", "--git-dir", value=v)[0])
    for k, v in times.items():
        print(f"     {k}: {statistics.median(v):.1f}")

    print("\n== children git starts, per command (trace2 child_start), default config plus the attributes above")
    for args in (["status", "--short"], ["status"], ["log", "--oneline", "-5"], ["diff", "--stat"], ["diff"], ["show", "HEAD"], ["show", "--stat"],
                 ["log", "-p", "-1"], ["blame", "a.docx"], ["blame", "a.txt"], ["grep", "two"], ["rev-parse", "HEAD"], ["rev-list", "--count", "HEAD"], ["ls-files"],
                 ["ls-files", "-m"], ["ls-files", "-z", "-o", "-i", "--exclude-standard", "--directory"], ["check-ignore", "-q", "--", "a.txt"], ["merge-base", "HEAD", "HEAD"],
                 ["ls-tree", "HEAD"], ["cat-file", "-p", "HEAD"], ["for-each-ref"], ["show-ref"], ["describe", "--always", "--dirty"], ["diff", "--cached", "--stat"], ["shortlog", "-s", "HEAD"], ["branch", "--show-current"]):
        trace = T / "trace.json"
        trace.write_text("")
        os.utime(d / "a.flt")
        run(git, d, *args, GIT_TRACE2_EVENT=str(trace), PROBE=probe.as_posix())
        children = [" ".join(j.get("argv", []))[:70] for j in map(json.loads, trace.read_text(errors="replace").splitlines()) if j.get("event") == "child_start"]
        print(f"     {' '.join(args)}: {children or 'none'}")
