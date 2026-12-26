use super::*;

#[test]
fn merged_streams_arrive_in_the_order_they_were_written() {
    let script = "import sys\nfor i in range(3):\n    print('out', i, flush=True)\n    print('err', i, file=sys.stderr, flush=True)\nsys.exit(5)";
    let python = || build_command("python", &["-".to_string()]).unwrap();
    let io = |err| Io { stdin: Some(script.as_bytes().to_vec()), err, ..Io::default() };
    let o = run_io(python(), io(ErrTo::Merged), Some(STARTS)).unwrap();
    assert_eq!(o.stdout.replace("\r\n", "\n"), "out 0\nerr 0\nout 1\nerr 1\nout 2\nerr 2\n");
    assert_eq!((o.code, o.stderr.as_str()), (5, ""));
    let o = run_io(python(), io(ErrTo::Null), Some(STARTS)).unwrap();
    assert_eq!((o.stdout.lines().count(), o.stderr.as_str()), (3, ""));
    let io = Io { stdin: Some(script.as_bytes().to_vec()), err: ErrTo::Merged, ..Io::default() };
    let lines = run_piped(python(), io, Some(2), Some(STARTS)).unwrap().1.unwrap();
    assert_eq!(decode_output(lines).replace("\r\n", "\n"), "out 0\nerr 0\n");
}

/// A background descendant keeps the write end open: the call still returns, and frees its reader.
#[test]
fn a_daemon_on_a_merged_pipe_does_not_hold_the_call() {
    let holder = Holder::new("merged");
    let t = Instant::now();
    let io = Io { err: ErrTo::Merged, ..Io::default() };
    let o = run_io(build_shell(&holder.line, "cmd").unwrap(), io, Some(STARTS)).unwrap();
    assert_eq!(o.code, 0);
    assert!(t.elapsed() < STARTS / 2, "the reply stalled: {:?}", t.elapsed());
    holder.assert_not_waited_for();
}

#[test]
fn reaps_fast_child_without_timeout() {
    let cmd = build_command(
        "cmd",
        &["/c".to_string(), "exit 0".to_string()],
    )
    .unwrap();
    let out = run_captured(cmd, None).unwrap();
    assert_eq!(out.code, 0);
}

#[test]
fn timeout_kills_the_process_tree() {
    let cmd = build_command(
        "cmd",
        &["/c".to_string(), "ping -n 300 127.0.0.1".to_string()],
    )
    .unwrap();
    let start = Instant::now();
    let out = run_captured(cmd, Some(Duration::from_millis(500))).unwrap();
    assert!(out.timed_out);
    assert!(
        start.elapsed() < STARTS / 2,
        "timeout took {:?}",
        start.elapsed()
    );
}

#[test]
fn a_piped_stream_over_the_limit_is_refused_not_cut() {
    let print = |n: usize| build_command("python", &["-c".into(), format!("print('x' * {n})")]).unwrap();
    let (o, bytes) = run_piped(print(17 << 20), Io::default(), None, None).unwrap();
    assert_eq!((o.code, bytes.map(|b| b.iter().filter(|&&c| c == b'x').count())), (0, Some(17 << 20)));
    let (o, bytes, cut) = collect_bytes(start(print(4096), Io::default()).unwrap(), 1024, None, None, Instant::now()).unwrap();
    assert!(cut && o.stdout.is_empty() && bytes.len() < 4096);
}

#[test]
fn a_grandchild_holding_the_pipe_cannot_stall_the_reply() {
    let holder = Holder::new("grandchild");
    let t = Instant::now();
    let o = run_captured(build_shell(&holder.line, "cmd").unwrap(), Some(STARTS)).unwrap();
    assert_eq!(o.code, 0);
    assert!(t.elapsed() < STARTS / 2, "the reply stalled: {:?}", t.elapsed());
    holder.assert_not_waited_for();
}

#[test]
fn a_stream_timeout_kills_the_child() {
    let args = ["-n".to_string(), "300".to_string(), "127.0.0.1".to_string()];
    let mut c = build_command("ping", &args).unwrap();
    let t = std::time::Instant::now();
    assert_eq!(run_stream(&mut c, Some(Duration::from_secs(1))).unwrap(), 124);
    assert!(t.elapsed() < STARTS / 2, "{:?}", t.elapsed());
}

#[test]
fn a_captured_child_gets_no_stdin_by_default() {
    let c = build_command("findstr", &["^".to_string()]).unwrap();
    let o = run_captured(c, Some(STARTS)).unwrap();
    assert_eq!((o.code, o.stdout.as_str()), (1, ""));
}
