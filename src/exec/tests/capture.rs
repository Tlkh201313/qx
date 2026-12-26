use super::*;

#[test]
fn capture_is_capped_and_keeps_partial_data() {
    let input = std::io::repeat(b'x').take(100);
    let (sink, done) = capture_from_cap(input, 10);
    done.recv_timeout(Duration::from_secs(30)).unwrap();
    let (data, cut) = snapshot(&sink);
    assert_eq!(data.len(), 10);
    assert!(cut);
}

#[test]
fn capture_keeps_small_output() {
    let input = std::io::Cursor::new(b"hello".to_vec());
    let (sink, done) = capture_from_cap(input, 10);
    done.recv_timeout(Duration::from_secs(30)).unwrap();
    let (data, cut) = snapshot(&sink);
    assert_eq!(data, b"hello");
    assert!(!cut);
}

#[test]
fn a_cut_stream_is_flagged_and_bounded() {
    let (sink, done) = capture_from_cap(std::io::Cursor::new(vec![b'x'; 100]), 10);
    done.recv_timeout(Duration::from_secs(30)).unwrap();
    assert!(sink.truncated.load(std::sync::atomic::Ordering::Relaxed));
    assert_eq!(sink.data.lock().unwrap().head.len(), 10);
}

#[test]
fn a_cut_stream_keeps_its_end() {
    let mut log: Vec<u8> = (0..20_000).flat_map(|i| format!("line {i}\n").into_bytes()).collect();
    log.extend_from_slice(b"error: the final failure\n");
    let (sink, done) = capture_from_cap(std::io::Cursor::new(log), 16 * 1024);
    done.recv_timeout(Duration::from_secs(30)).unwrap();
    let (data, cut) = snapshot(&sink);
    let text = String::from_utf8(data).unwrap();
    assert!(cut);
    assert!(text.starts_with("line 0\n"), "{text}");
    assert!(text.ends_with("error: the final failure\n"), "{text}");
    assert!(text.contains(" bytes omitted (capture limit)\n"), "{text}");
    assert!(text.len() <= 16 * 1024 + 64);
    // The kept tail starts on a whole line.
    let after = text.split("(capture limit)\n").nth(1).unwrap();
    assert!(after.starts_with("line "), "{after}");
    // The closing note names what is missing; the old "truncated" wording implied the end.
    let note = cut_note("stdout");
    assert!(note.contains("middle omitted") && !note.contains("truncated"), "{note}");
}

#[test]
fn a_cut_single_line_stays_valid_utf8() {
    // One 3-byte character repeated, no newline: both cuts land mid-character unless snapped.
    for cap in [16 * 1024, 16 * 1024 + 1, 16 * 1024 + 2] {
        let log = "\u{4e2d}".repeat(20_000).into_bytes();
        let (sink, done) = capture_from_cap(std::io::Cursor::new(log), cap);
        done.recv_timeout(Duration::from_secs(30)).unwrap();
        let (data, cut) = snapshot(&sink);
        assert!(cut);
        let text = String::from_utf8(data).expect("the cut must fall on character boundaries");
        assert!(text.contains(" bytes omitted (capture limit)\n"), "{text}");
    }
    assert_eq!(unfinished_char(b"ab"), 0);
    assert_eq!(unfinished_char("a\u{4e2d}".as_bytes()), 0);
    assert_eq!(unfinished_char(&"a\u{4e2d}".as_bytes()[..3]), 2);
    assert_eq!(unfinished_char(&"\u{1f600}".as_bytes()[..3]), 3);
}

#[test]
fn process_output_in_the_oem_code_page_is_decoded() {
    // `dir`, `tree` and localized errors print in the console's code page, not UTF-8.
    let s = decode_output(b"ok \xe2\x9c\x93\ncaf\x82\n".to_vec());
    assert!(s.starts_with("ok \u{2713}\n"), "a UTF-8 line stays UTF-8: {s:?}");
    assert!(!s.contains('\u{fffd}'), "{s:?}");
    // 0x82 is `é` in the Western OEM pages; other pages map it to something else.
    if matches!(std_handles::oem_code_page(), 437 | 850 | 858) {
        assert!(s.ends_with("caf\u{e9}\n"), "{s:?}");
    }
    // `cut -b1-8` of a box-drawing line: only the character it cut is lost.
    assert_eq!(decode_output(b"\xe2\x94\x80\xe2\x94\x80\xe2\x94\n".to_vec()), "\u{2500}\u{2500}\u{fffd}\n");
}

#[test]
fn a_snapshot_closes_the_capture_to_later_bytes() {
    struct Fed(mpsc::Receiver<Vec<u8>>);
    impl Read for Fed {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            match self.0.recv() {
                Ok(chunk) => {
                    buf[..chunk.len()].copy_from_slice(&chunk);
                    Ok(chunk.len())
                }
                Err(_) => Ok(0),
            }
        }
    }
    let (tx, rx) = mpsc::channel();
    let (sink, done) = capture_from_cap(Fed(rx), 1024);
    tx.send(b"early".to_vec()).unwrap();
    let t = Instant::now();
    while sink.data.lock().unwrap().head.len() < 5 && t.elapsed() < Duration::from_secs(30) {
        std::thread::sleep(Duration::from_millis(5));
    }
    let (data, _) = snapshot(&sink);
    assert_eq!(data, b"early");
    // a daemon that keeps writing after the call returned must not grow a hidden buffer
    tx.send(b"late".to_vec()).unwrap();
    drop(tx);
    done.recv_timeout(Duration::from_secs(30)).unwrap();
    assert!(sink.data.lock().is_ok_and(|b| b.head.is_empty() && b.tail.is_empty()), "bytes after the snapshot were buffered");
}
