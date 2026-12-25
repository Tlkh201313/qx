use super::*;

#[test]
fn a_background_child_holding_the_pipes_keeps_no_reader_thread() {
    let slot = ProgressSlot::default();
    set_progress_slot(Some(slot.clone()));
    let holder = Holder::new("readers");
    let t = Instant::now();
    let o = run_captured(build_shell(&format!("{} & echo x", holder.line), "cmd").unwrap(), Some(STARTS));
    set_progress_slot(None);
    let o = o.unwrap();
    assert_eq!(o.code, 0, "stderr: {}", o.stderr);
    assert!(o.stdout.lines().any(|l| l.trim() == "x"), "stdout: {}", o.stdout);
    assert!(t.elapsed() < STARTS / 2, "the reply stalled: {:?}", t.elapsed());
    holder.assert_not_waited_for();
    // A live reader thread holds one more reference to its capture.
    let p = slot.lock().unwrap().take().expect("collect publishes its progress");
    let readers = || std::sync::Arc::strong_count(&p.out) + std::sync::Arc::strong_count(&p.err) - 2;
    let t = Instant::now();
    while readers() > 0 && t.elapsed() < Duration::from_secs(60) {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(readers(), 0, "a reader thread is still blocked on the child's pipe");
    // The drainer keeps the pipes open for the child, and ends once the child has exited.
    drop(holder);
    let t = Instant::now();
    while !orphans::idle() && t.elapsed() < STARTS {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(orphans::idle(), "the drainer thread outlived its last pipe");
}
