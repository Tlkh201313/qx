use super::*;

#[test]
fn cancelled_status_poll_stops_waiting_but_leaves_the_job_running() {
    let _server = server_lock();
    let ctx = RunCtx { label: "t".into(), cwd: None, full: false, guard_warning: None, cwd_note: None, history: None, repeat_hint: None };
    let rec = spawn_runner(ctx, || {
        std::thread::sleep(Duration::from_millis(600));
        Err("finished".to_string())
    });
    let id = json!(987_654_321u64);
    let poll = Inflight::begin(&Some(id.clone()));
    cancel(&id);
    let t = std::time::Instant::now();
    assert!(!rec.wait(t + Duration::from_secs(5), &poll, false), "a cancelled poll reports nothing");
    assert!(t.elapsed() < Duration::from_millis(400), "and returns at once");
    assert!(!rec.cancel.load(Ordering::Relaxed), "the job itself was not cancelled");
    let live = Inflight::child(None);
    assert!(rec.wait(std::time::Instant::now() + Duration::from_secs(5), &live, false));
    assert_eq!(rec.report("").text, "finished");
}

#[test]
fn two_polls_of_one_job_both_get_the_result() {
    let _server = server_lock();
    let ctx = RunCtx { label: "t".into(), cwd: None, full: false, guard_warning: None, cwd_note: None, history: None, repeat_hint: None };
    let rec = spawn_runner(ctx, || {
        std::thread::sleep(Duration::from_millis(300));
        Err("done".to_string())
    });
    let poll = |rec: Arc<JobRec>| {
        std::thread::spawn(move || {
            let live = Inflight::child(None);
            assert!(rec.wait(std::time::Instant::now() + Duration::from_secs(5), &live, false));
            rec.report("").text
        })
    };
    let (a, b) = (poll(rec.clone()), poll(rec));
    assert_eq!(a.join().unwrap(), "done");
    assert_eq!(b.join().unwrap(), "done");
}

#[test]
fn a_builtin_past_timeout_ms_becomes_a_job_like_a_program() {
    let _server = server_lock();
    let run = |args: Value| client::scoped(Client::Dsh, || call(args));
    let r = run(json!({"program":"sleep","args":["2"],"timeout_ms":1000}));
    let job = r
        .pointer("/result/structuredContent/job")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("a job handle, got {r}"))
        .to_string();
    let r = run(json!({"job":job,"wait_ms":8000}));
    assert_eq!(r.pointer("/result/structuredContent/exit_code"), Some(&json!(0)), "{r}");
    assert!(r.pointer("/result/structuredContent/timed_out").is_none(), "{r}");
}

#[test]
fn a_poll_that_waits_on_a_stopped_job_reports_no_timeout() {
    let _server = server_lock();
    let run = |args: Value| client::scoped(Client::Dsh, || call(args));
    // Either call may see the end first, so try it a few times.
    for _ in 0..8 {
        let r = run(json!({"program":"sleep","args":["30"],"background":true}));
        let job = r.pointer("/result/structuredContent/job").and_then(Value::as_str).unwrap_or_else(|| panic!("a job handle, got {r}")).to_string();
        let waiting = {
            let args = json!({"job":job,"wait_ms":9000});
            std::thread::spawn(move || client::scoped(Client::Dsh, || call(args)))
        };
        std::thread::sleep(Duration::from_millis(50));
        let killed = run(json!({"job":job,"kill":true}));
        for r in [killed, waiting.join().unwrap()] {
            let text = r.pointer("/result/content/0/text").and_then(Value::as_str).unwrap_or_default();
            assert!(text.contains("stopped on request"), "{text}");
            assert!(r.pointer("/result/structuredContent/timed_out").is_none(), "{r}");
        }
    }
}

#[test]
fn a_second_poll_of_a_finished_job_still_gets_the_result() {
    let _server = server_lock();
    let run = |args: Value| client::scoped(Client::Dsh, || call(args));
    let r = run(json!({"program":"sleep","args":["1"],"background":true}));
    let job = r
        .pointer("/result/structuredContent/job")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("a job handle, got {r}"))
        .to_string();
    let first = run(json!({"job":job,"wait_ms":8000}));
    assert_eq!(first.pointer("/result/structuredContent/exit_code"), Some(&json!(0)), "{first}");
    // Used to answer "no job j1; known: none": the first report forgot the job at once.
    let second = run(json!({"job":job,"wait_ms":8000}));
    assert_eq!(second.pointer("/result/structuredContent/exit_code"), Some(&json!(0)), "{second}");
    assert_ne!(second.pointer("/result/isError"), Some(&json!(true)), "{second}");
}

#[test]
fn a_reported_job_keeps_its_reply_and_frees_the_raw_output() {
    let _server = server_lock();
    let run = |args: Value| client::scoped(Client::Dsh, || call(args));
    let r = run(json!({"command":"sleep 1 && echo qx-job-text","background":true}));
    let job = r
        .pointer("/result/structuredContent/job")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("a job handle, got {r}"))
        .to_string();
    let first = run(json!({"job":job,"wait_ms":8000}));
    let text = |v: &Value| v.pointer("/result/content/0/text").and_then(Value::as_str).unwrap_or("").to_string();
    assert!(text(&first).contains("qx-job-text"), "{first}");
    let rec = find_job(&job).expect("the job is kept for the grace period");
    assert!(matches!(*rec.state(), JobState::Reported { .. }), "the raw output should be freed once reported");
    let second = run(json!({"job":job,"wait_ms":8000}));
    assert_eq!(text(&second), text(&first));
}

#[test]
fn a_job_stopped_on_request_says_so_and_is_not_a_timeout() {
    let _server = server_lock();
    let run = |args: Value| client::scoped(Client::Dsh, || call(args));
    let r = run(json!({"program":"sleep","args":["30"],"background":true}));
    let job = r
        .pointer("/result/structuredContent/job")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("a job handle, got {r}"))
        .to_string();
    let t = std::time::Instant::now();
    let r = run(json!({"job":job,"kill":true}));
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    let text = r.pointer("/result/content/0/text").and_then(Value::as_str).unwrap_or_default();
    assert!(text.contains("stopped on request"), "{text}");
    assert!(!text.contains("timed_out"), "{text}");
    assert!(r.pointer("/result/structuredContent/timed_out").is_none(), "{r}");
}
