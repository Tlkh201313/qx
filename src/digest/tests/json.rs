use super::*;

#[test]
fn json_is_minified() {
    let raw = "{\n  \"a\": 1,\n  \"b\": [1, 2]\n}\n";
    let (out, _) = json_min("curl http://x", raw).unwrap();
    assert_eq!(out.trim(), "{\"a\":1,\"b\":[1,2]}");
}

#[test]
fn json_min_refuses_text_that_is_not_json() {
    // Padded so the whitespace saving is large: only the validity check can say no.
    let hole = format!("{{\"a\":{}}}", " ".repeat(200));
    let trailing = format!("{{\"a\":1{}}} x", " ".repeat(200));
    let truncated = format!("[1,{}2,", " ".repeat(200));
    for bad in [hole, trailing, truncated] {
        assert!(json_min("curl http://x", &bad).is_none(), "{bad:?}");
    }
}

#[test]
fn a_file_the_agent_reads_is_not_minified() {
    let raw = "{\n  \"a\": 1,\n  \"b\": [1, 2]\n}\n";
    assert!(json_min("cat package.json", raw).is_none());
    assert!(json_min("jq . x.json", raw).is_none());
    assert!(json_min("curl http://x", raw).is_some());
}

#[test]
fn a_json_array_of_objects_shows_one_record_per_line() {
    let pretty = |n: usize, wrap: bool| {
        let v: Vec<serde_json::Value> = (0..n).map(|i| serde_json::json!({"id": i, "name": format!("user-{i:04}"), "tags": ["a", "b"]})).collect();
        if wrap { serde_json::to_string_pretty(&serde_json::json!({ "items": v })).unwrap() } else { serde_json::to_string_pretty(&v).unwrap() }
    };
    let (out, hidden) = json_min("curl http://x", &pretty(300, false)).unwrap();
    assert!(out.starts_with("[\n[qx] records as rows: id,name (every row shown: tags=[\"a\",\"b\"])\n0,\"user-0000\"\n"), "{out}");
    assert!(out.contains("\n7,\"user-0007\"\n"), "{out}");
    assert!(out.ends_with("\n299,\"user-0299\"\n]\n"), "{out}");
    assert!(hidden > 0 && out.contains(&format!("[qx] {hidden} of 300 records not shown\n")), "{out}");
    assert!(!out.contains("\n150,") && out.len() <= JSON_RECORD_BYTES + 200, "{} bytes", out.len());
    assert_eq!(out.lines().filter(|l| l.starts_with(|c: char| c.is_ascii_digit())).count() + hidden, 300);
    // Few records all show, and the text is still the same valid JSON.
    let (out, hidden) = json_min("curl http://x", &pretty(3, true)).unwrap();
    assert!(out.starts_with("{\"items\":[\n{\"id\":0,") && out.ends_with("]}\n") && hidden == 0, "{out}");
    let (a, b): (serde_json::Value, serde_json::Value) = (serde_json::from_str(&out).unwrap(), serde_json::from_str(&pretty(3, true)).unwrap());
    assert_eq!(a, b);
    // The digest spools what the budget cut.
    let d = digest("curl http://x", &pretty(300, true), "", 0).unwrap();
    assert!(d.profile == "json" && d.lossy() && d.stdout.contains("\n299,\"user-0299\"\n"), "{}", d.stdout);
}

#[test]
fn records_left_out_show_as_a_table_of_one_shape() {
    let rec = |i: usize| serde_json::json!({"id": i, "addr": {"city": "X", "zip": format!("Z{i}")}, "on": i % 2 == 0});
    let raw = serde_json::to_string_pretty(&(0..300).map(rec).collect::<Vec<_>>()).unwrap();
    let (out, hidden) = json_min("curl http://x", &raw).unwrap();
    assert!(out.starts_with("[\n[qx] records as rows: addr.zip,id,on (every row shown: addr.city=\"X\")\n\"Z0\",0,true\n"), "{out}");
    assert!(out.ends_with("\n\"Z299\",299,false\n]\n") && hidden > 0, "{out}");
    // Records of another shape, or a key a header cannot name, stay JSON lines.
    for other in [raw.replacen("\"on\": true", "\"off\": true", 1), raw.replace("\"on\"", "\"o.n\"")] {
        let (out, _) = json_min("curl http://x", &other).unwrap();
        assert!(out.starts_with("[\n{\"addr\":{\"city\":\"X\",\"zip\":\"Z0\"},\"id\":0,"), "{out}");
    }
    let m = json_members("{\"a\":[1,{\"b\":2}],\"c\":\"x,y\"}").unwrap();
    assert_eq!(m, vec![("a", "[1,{\"b\":2}]"), ("c", "\"x,y\"")]);
}

#[test]
fn a_long_file_read_shows_its_records_and_a_short_one_stays_whole() {
    let recs = |n: usize| serde_json::to_string_pretty(&(0..n).map(|i| serde_json::json!({"id": i, "tags": ["a", "b"]})).collect::<Vec<_>>()).unwrap();
    let (out, hidden) = json_min("cat data.json", &recs(300)).unwrap();
    assert!(hidden > 0 && out.contains("\n299\n"), "{out}");
    assert!(json_min("cat data.json", &recs(3)).is_none());
    // Long but not records (one array of numbers): `cat` keeps its plain compaction.
    let numbers = serde_json::to_string_pretty(&serde_json::json!({ "a": (0..300).collect::<Vec<_>>() })).unwrap();
    assert!(numbers.lines().count() > JSON_READ_LINES && json_min("cat a.json", &numbers).is_none());
}
