use super::*;

#[test]
fn a_call_cancelled_before_it_starts_does_not_run() {
    let _server = server_lock();
    let d = std::env::temp_dir().join(format!("qx-mcp-cancelfirst-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let cwd = d.to_string_lossy().to_string();
    for (id, args, marker) in [
        (900u64, json!({"program":"mkdir","args":["made"],"cwd":cwd}), "made"),
        (901u64, json!({"command":"cmd /c echo x> marker.txt","cwd":cwd}), "marker.txt"),
    ] {
        // The reader admits a request before it can see a cancel naming it.
        let _pending = Pending::admit(&json!({"jsonrpc":"2.0","id":id,"method":"tools/call"}));
        let note = format!(r#"{{"jsonrpc":"2.0","method":"notifications/cancelled","params":{{"requestId":{id}}}}}"#);
        assert!(respond(&note).is_none());
        let r = client::scoped(Client::Dsh, || call_id(id, args));
        assert!(!d.join(marker).exists(), "the cancelled call still ran ({marker}): {r}");
        assert_eq!(r.pointer("/result/structuredContent/timed_out"), Some(&json!(true)), "{r}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn cancel_stops_the_running_command() {
    let _server = server_lock();
    let d = std::env::temp_dir().join(format!("qx-mcp-cancel-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let (cwd, written) = (d.to_string_lossy().to_string(), d.join("ping.txt"));
    let worker = std::thread::spawn(move || {
        client::scoped(Client::Dsh, || call_id(77, json!({"command":"ping -n 300 127.0.0.1 > ping.txt","shell":"cmd","cwd":cwd,"timeout_ms":600000})))
    });
    let within = |secs: u64, what: &str, done: &dyn Fn() -> bool| {
        let t = std::time::Instant::now();
        while !done() {
            assert!(t.elapsed() < Duration::from_secs(secs), "{what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    within(60, "ping never started", &|| std::fs::metadata(&written).is_ok_and(|m| m.len() > 0));
    assert!(respond(r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":77}}"#).is_none());
    within(60, "the cancelled call never ended", &|| worker.is_finished());
    let r = worker.join().unwrap();
    assert_eq!(r.pointer("/result/structuredContent/timed_out"), Some(&json!(true)));
    // Windows keeps a file that a program has open, so the ping itself is gone and not only the reply for it.
    within(30, "the ping is still running", &|| std::fs::remove_file(&written).is_ok());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_cancel_that_arrives_before_the_call_gets_a_slot_is_not_lost() {
    let _server = server_lock();
    // The reader admitted the call, then answers `notifications/cancelled` while it still waits for a worker slot.
    let _pending = Pending::admit(&json!({"jsonrpc":"2.0","id":78,"method":"tools/call"}));
    assert!(respond(r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":78}}"#).is_none());
    let t = std::time::Instant::now();
    let r = client::scoped(Client::Dsh, || {
        call_id(78, json!({"program":"ping","args":["-n","300","127.0.0.1"],"timeout_ms":600000}))
    });
    assert!(t.elapsed() < Duration::from_secs(90), "the early cancel was dropped");
    assert_eq!(r.pointer("/result/structuredContent/timed_out"), Some(&json!(true)));
}

#[test]
fn a_cancel_racing_begin_always_lands() {
    // Touches the process-wide cancel registry, so it never overlaps a server test.
    let _server = server_lock();
    for i in 5000..5400 {
        let pending = Pending::admit(&json!({"jsonrpc":"2.0","id":i,"method":"tools/call"}));
        let canceller = std::thread::spawn(move || cancel(&json!(i)));
        let guard = Inflight::begin(&Some(json!(i)));
        canceller.join().unwrap();
        let key = i.to_string();
        let hit = INFLIGHT.lock().unwrap().iter().any(|(k, f)| *k == key && f.load(Ordering::Relaxed));
        drop(guard);
        drop(pending);
        assert!(hit, "cancel {i} was lost between the two lists");
    }
}

#[test]
fn a_late_cancel_does_not_stop_a_later_call_that_reuses_the_id() {
    let _server = server_lock();
    // Id 5500 already finished, so nothing is pending under it when this cancel arrives.
    cancel(&json!(5500));
    let _pending = Pending::admit(&json!({"jsonrpc":"2.0","id":5500,"method":"tools/call"}));
    let call = Inflight::begin(&Some(json!(5500)));
    assert!(!call.cancelled(), "a stale cancel stopped a new call");
}

#[test]
fn cancelled_fs_work_left_running_is_capped() {
    let _server = server_lock();
    let call = Inflight::child(Some(Arc::new(AtomicBool::new(true))));
    let hold = Arc::new(AtomicBool::new(true));
    for _ in 0..MAX_FS_STRAYS {
        let h = hold.clone();
        let got = cancellable(&call, move || {
            while h.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        assert!(got.is_err_and(|why| why.starts_with("cancelled")));
    }
    let refused = cancellable(&call, || ());
    assert!(refused.is_err_and(|why| why.starts_with("not started")), "{refused:?}");
    hold.store(false, Ordering::SeqCst);
    let t = std::time::Instant::now();
    while FS_STRAYS.load(Ordering::SeqCst) > 0 && t.elapsed() < Duration::from_secs(30) {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(cancellable(&Inflight::child(None), || 5), Ok(5));
}

#[test]
fn a_slow_call_that_is_cancelled_answers_at_once_and_its_worker_finishes_alone() {
    let _server = server_lock();
    let id = json!(987_654_322u64);
    let call = Inflight::begin(&Some(id.clone()));
    let done = Arc::new(AtomicBool::new(false));
    let d = done.clone();
    let hold = Arc::new(AtomicBool::new(true));
    let h = hold.clone();
    let canceller = {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            cancel(&id);
        })
    };
    let t = std::time::Instant::now();
    let got = cancellable(&call, move || {
        let t = std::time::Instant::now();
        while h.load(Ordering::SeqCst) && t.elapsed() < Duration::from_secs(60) {
            std::thread::sleep(Duration::from_millis(10));
        }
        d.store(true, Ordering::SeqCst);
        7
    });
    assert!(got.is_err_and(|why| why.starts_with("cancelled")), "a cancelled call reports nothing");
    assert!(t.elapsed() < Duration::from_secs(30), "and returns at once: {:?}", t.elapsed());
    assert!(!done.load(Ordering::SeqCst));
    canceller.join().unwrap();
    hold.store(false, Ordering::SeqCst);
    let t = std::time::Instant::now();
    while !done.load(Ordering::SeqCst) && t.elapsed() < Duration::from_secs(30) {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(done.load(Ordering::SeqCst), "the worker was left to finish");
    let live = Inflight::child(None);
    assert_eq!(cancellable(&live, || 5), Ok(5));
}
