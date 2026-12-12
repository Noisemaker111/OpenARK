// JSON equivalence tests for `virtual_ucas`: characterization of the old
// hand-written parser's accepted inputs and error behavior, kept intact
// across the serde migration.
use super::test_fixtures::{probe_health_body, stream_cfg};
use super::*;

// --- JSON equivalence characterization (written against the hand parser, kept for serde) ---

#[test]
fn ark_stream_json_equivalence_valid_inputs() {
    // Minimal config: listen_addr + containers fall back to defaults.
    let cfg = stream_cfg(r#"{"origin_url":"http://127.0.0.1:8088"}"#).unwrap();
    assert_eq!(cfg.origin_url, "http://127.0.0.1:8088");
    assert_eq!(cfg.listen_addr.to_string(), DEFAULT_STREAM_LISTEN_ADDR);
    assert_eq!(cfg.virtual_containers, vec![DEFAULT_VIRTUAL_UCAS_FILE.to_string()]);

    // Full config: dedup (case-insensitive), blank entries dropped, bare names gain `.ucas`.
    let cfg = stream_cfg(
        r#"{"schema_version":1,"stream_enabled":true,"origin_url":"  http://127.0.0.1:8088  ",
            "listen_addr":"localhost:9999",
            "virtual_containers":["pakchunk0-Windows.pak","PAKCHUNK0-WINDOWS.PAK","  ","pakchunk1"]}"#,
    )
    .unwrap();
    assert_eq!(cfg.origin_url, "http://127.0.0.1:8088");
    assert_eq!(cfg.listen_addr.to_string(), "127.0.0.1:9999");
    assert_eq!(
        cfg.virtual_containers,
        vec!["pakchunk0-Windows.pak".to_string(), "pakchunk1.ucas".to_string()]
    );

    // Escapes: \uXXXX, \/, \" and \\ decode before validation/dedup.
    let cfg = stream_cfg(
        r#"{"origin_url":"http:\/\/127.0.0.1:8088\/a?x=\"q\"","virtual_container":"pak\u0063hunk0-Windows.ucas","note":"tab\t nl\n uni\u00e9"}"#,
    )
    .unwrap();
    assert_eq!(cfg.origin_url, r#"http://127.0.0.1:8088/a?x="q""#);
    assert_eq!(cfg.virtual_containers, vec!["pakchunk0-Windows.ucas".to_string()]);

    // Unknown fields (incl. nested arrays/objects, float/exponent/negative numbers) are ignored.
    let cfg = stream_cfg(
        r#"{"origin_url":"http://127.0.0.1:8088","meta":{"tags":[[1,2.5,-3e2],{"a":[true,null]}]},"big":1234567890123,"neg":-0.5}"#,
    )
    .unwrap();
    assert_eq!(cfg.virtual_containers, vec![DEFAULT_VIRTUAL_UCAS_FILE.to_string()]);

    // Duplicate keys: last value wins.
    let cfg = stream_cfg(
        r#"{"schema_version":99,"schema_version":1,"stream_enabled":false,"stream_enabled":true,
            "origin_url":"http://bad host","origin_url":"http://127.0.0.1:8088"}"#,
    )
    .unwrap();
    assert_eq!(cfg.origin_url, "http://127.0.0.1:8088");

    // Explicit nulls behave like missing fields for listen_addr / containers.
    let cfg = stream_cfg(
        r#"{"origin_url":"http://127.0.0.1:8088","listen_addr":null,"virtual_containers":null,"virtual_container":"x.pak"}"#,
    )
    .unwrap();
    assert_eq!(cfg.listen_addr.to_string(), DEFAULT_STREAM_LISTEN_ADDR);
    assert_eq!(cfg.virtual_containers, vec!["x.pak".to_string()]);

    // Empty containers array falls back to the singular key; empty singular falls back to default file.
    let cfg = stream_cfg(
        r#"{"origin_url":"http://127.0.0.1:8088","virtual_containers":["","  "],"virtual_container":"y.pak"}"#,
    )
    .unwrap();
    assert_eq!(cfg.virtual_containers, vec!["y.pak".to_string()]);
    let cfg = stream_cfg(r#"{"origin_url":"http://127.0.0.1:8088","virtual_container":"  "}"#).unwrap();
    assert_eq!(cfg.virtual_containers, vec![DEFAULT_VIRTUAL_UCAS_FILE.to_string()]);

    // A malformed singular key is ignored when the plural array is valid and non-empty.
    let cfg =
        stream_cfg(r#"{"origin_url":"http://127.0.0.1:8088","virtual_containers":["a.ucas"],"virtual_container":5}"#)
            .unwrap();
    assert_eq!(cfg.virtual_containers, vec!["a.ucas".to_string()]);

    // listen_addr: http:// prefix + trailing slash stripped; 0.0.0.0 normalizes to loopback.
    let cfg = stream_cfg(r#"{"origin_url":"http://127.0.0.1:8088","listen_addr":"http://0.0.0.0:9998/"}"#).unwrap();
    assert_eq!(cfg.listen_addr.to_string(), "127.0.0.1:9998");

    // UTF-8 BOM prefix and surrounding whitespace are accepted.
    let cfg = stream_cfg("\u{FEFF}  {\"origin_url\":\"http://127.0.0.1:8088\"}  ").unwrap();
    assert_eq!(cfg.origin_url, "http://127.0.0.1:8088");

    // Nesting boundary: scalar inside 31 arrays (value level 32) still parses.
    let deep_ok = format!(
        "{{\"origin_url\":\"http://127.0.0.1:8088\",\"meta\":{}1{}}}",
        "[".repeat(31),
        "]".repeat(31)
    );
    assert!(stream_cfg(&deep_ok).is_ok(), "31-deep nesting should parse: {deep_ok}");
}

#[test]
fn ark_stream_json_equivalence_invalid_inputs() {
    let cases: &[(&str, &str)] = &[
        ("", "file is empty"),
        ("   ", "file is empty"),
        ("[1,2]", "root JSON value must be an object"),
        ("123", "root JSON value must be an object"),
        (r#""str""#, "root JSON value must be an object"),
        ("null", "root JSON value must be an object"),
        ("true", "root JSON value must be an object"),
        (r#"{}"#, "missing required origin_url"),
        (r#"{"origin_url":null}"#, "origin_url must be a string"),
        (r#"{"origin_url":123}"#, "origin_url must be a string"),
        (r#"{"origin_url":true}"#, "origin_url must be a string"),
        (r#"{"origin_url":""}"#, "invalid origin_url ''"),
        (
            r#"{"origin_url":"ftp://127.0.0.1"}"#,
            "invalid origin_url 'ftp://127.0.0.1'",
        ),
        (r#"{"origin_url":"http://"}"#, "invalid origin_url 'http://'"),
        (
            r#"{"origin_url":"http://ho st/"}"#,
            "invalid origin_url 'http://ho st/'",
        ),
        (
            r#"{"schema_version":2,"origin_url":"http://127.0.0.1:8088"}"#,
            "unsupported ark-stream.json schema_version=2 (expected 1)",
        ),
        (
            r#"{"schema_version":0,"origin_url":"http://127.0.0.1:8088"}"#,
            "unsupported ark-stream.json schema_version=0 (expected 1)",
        ),
        (
            r#"{"schema_version":-1,"origin_url":"http://127.0.0.1:8088"}"#,
            "unsupported ark-stream.json schema_version=-1 (expected 1)",
        ),
        // `-0`: old parser yielded Int(0) ("unsupported =0"); serde yields float -0.0.
        // Both reject fail-closed; only the message differs.
        (
            r#"{"schema_version":-0,"origin_url":"http://127.0.0.1:8088"}"#,
            "schema_version must be integer 1",
        ),
        (
            r#"{"schema_version":1.0,"origin_url":"http://127.0.0.1:8088"}"#,
            "schema_version must be integer 1",
        ),
        (
            r#"{"schema_version":1e2,"origin_url":"http://127.0.0.1:8088"}"#,
            "schema_version must be integer 1",
        ),
        (
            r#"{"schema_version":"1","origin_url":"http://127.0.0.1:8088"}"#,
            "schema_version must be integer 1",
        ),
        (
            r#"{"schema_version":null,"origin_url":"http://127.0.0.1:8088"}"#,
            "schema_version must be integer 1",
        ),
        (
            r#"{"schema_version":true,"origin_url":"http://127.0.0.1:8088"}"#,
            "schema_version must be integer 1",
        ),
        (
            r#"{"stream_enabled":false,"origin_url":"http://127.0.0.1:8088"}"#,
            "ark-stream.json has stream_enabled=false",
        ),
        (
            r#"{"stream_enabled":null,"origin_url":"http://127.0.0.1:8088"}"#,
            "stream_enabled must be boolean",
        ),
        (
            r#"{"stream_enabled":"true","origin_url":"http://127.0.0.1:8088"}"#,
            "stream_enabled must be boolean",
        ),
        (
            r#"{"stream_enabled":1,"origin_url":"http://127.0.0.1:8088"}"#,
            "stream_enabled must be boolean",
        ),
        (
            r#"{"origin_url":"http://127.0.0.1:8088","listen_addr":""}"#,
            "listen_addr must be a non-empty host:port string",
        ),
        (
            r#"{"origin_url":"http://127.0.0.1:8088","listen_addr":123}"#,
            "listen_addr must be a non-empty host:port string",
        ),
        (
            r#"{"origin_url":"http://127.0.0.1:8088","listen_addr":"example.com:8080"}"#,
            "invalid listen_addr",
        ),
        (
            r#"{"origin_url":"http://127.0.0.1:8088","listen_addr":"127.0.0.1"}"#,
            "invalid listen_addr",
        ),
        (
            r#"{"origin_url":"http://127.0.0.1:8088","listen_addr":"localhost:abc"}"#,
            "invalid port in listen_addr",
        ),
        (
            r#"{"origin_url":"http://127.0.0.1:8088","virtual_containers":"x.ucas"}"#,
            "virtual_containers must be an array of strings",
        ),
        (
            r#"{"origin_url":"http://127.0.0.1:8088","virtual_containers":[123]}"#,
            "virtual_containers elements must be strings",
        ),
        (
            r#"{"origin_url":"http://127.0.0.1:8088","virtual_containers":[null]}"#,
            "virtual_containers elements must be strings",
        ),
        (
            r#"{"origin_url":"http://127.0.0.1:8088","virtual_containers":[["a"]]}"#,
            "virtual_containers elements must be strings",
        ),
        (
            r#"{"origin_url":"http://127.0.0.1:8088","virtual_container":5}"#,
            "virtual_container must be a string",
        ),
        // Syntax errors: fail-closed as malformed (exact inner wording may come from serde).
        (
            r#"{"origin_url":"http://127.0.0.1:8088"} trailing"#,
            "malformed ark-stream.json",
        ),
        (
            r#"{"origin_url":"http://127.0.0.1:8088",}"#,
            "malformed ark-stream.json",
        ),
        (r#"{'origin_url':"http://127.0.0.1:8088"}"#, "malformed ark-stream.json"),
        (r#"{origin_url:"http://127.0.0.1:8088"}"#, "malformed ark-stream.json"),
        (
            r#"{"schema_version":01,"origin_url":"http://127.0.0.1:8088"}"#,
            "malformed ark-stream.json",
        ),
        (
            r#"{"schema_version":+1,"origin_url":"http://127.0.0.1:8088"}"#,
            "malformed ark-stream.json",
        ),
        (
            r#"{"schema_version":.5,"origin_url":"http://127.0.0.1:8088"}"#,
            "malformed ark-stream.json",
        ),
        (
            r#"{"schema_version":1.,"origin_url":"http://127.0.0.1:8088"}"#,
            "malformed ark-stream.json",
        ),
        (
            r#"{"schema_version":1e,"origin_url":"http://127.0.0.1:8088"}"#,
            "malformed ark-stream.json",
        ),
        (
            r#"{"origin_url":"http://127.0.0.1:8088","meta":NaN}"#,
            "malformed ark-stream.json",
        ),
        (
            r#"{"origin_url":"http://127.0.0.1:8088" /*c*/}"#,
            "malformed ark-stream.json",
        ),
        (r#"{"origin_url":"http://127.0.0.1:8088}"#, "malformed ark-stream.json"),
        (
            r#"{"origin_url":"http://127.0.0.1:8088\x"}"#,
            "malformed ark-stream.json",
        ),
        (
            r#"{"origin_url":"http://127.0.0.1:8088"}"#,
            "malformed ark-stream.json",
        ),
        (
            r#"{"origin_url":"http://127.0.0.1:8088","meta":"\uD800"}"#,
            "malformed ark-stream.json",
        ),
        (
            r#"{"origin_url":"http://127.0.0.1:8088","meta":"\uD83D\uDE00"}"#,
            "malformed ark-stream.json",
        ),
        (
            r#"{"origin_url":"http://127.0.0.1:8088","meta":10000000000000000000}"#,
            "malformed ark-stream.json",
        ),
    ];
    for (raw, expected) in cases {
        let err = stream_cfg(raw).expect_err(&format!("expected error for {raw}"));
        assert!(
            err.contains(expected),
            "input {raw}: error '{err}' should contain '{expected}'"
        );
    }
    // Raw control character (literal newline) inside a string.
    let err = stream_cfg("{\"origin_url\":\"http://127.0.0.1:8088/\n\"}").unwrap_err();
    assert!(err.contains("malformed ark-stream.json"), "control char: {err}");
    // Nesting boundary: scalar inside 32 arrays (value level 33) is too deep.
    let deep_bad = format!(
        "{{\"origin_url\":\"http://127.0.0.1:8088\",\"meta\":{}1{}}}",
        "[".repeat(32),
        "]".repeat(32)
    );
    let err = stream_cfg(&deep_bad).unwrap_err();
    assert!(err.contains("malformed ark-stream.json"), "deep nesting: {err}");
}

#[test]
fn health_response_equivalence() {
    assert_eq!(
        probe_health_body(r#"{"ok":true,"service":"asa-client-stream","pid":777}"#),
        Ok(true)
    );
    assert_eq!(probe_health_body(r#"{"ok":true}"#), Ok(true));
    // Non-string `service` is ignored, exactly like the old parser.
    assert_eq!(probe_health_body(r#"{"ok":true,"service":123}"#), Ok(true));
    // Duplicate keys: last wins.
    assert_eq!(probe_health_body(r#"{"ok":false,"ok":true}"#), Ok(true));
    // UTF-8 BOM prefix accepted.
    assert_eq!(probe_health_body("\u{FEFF}{\"ok\":true}"), Ok(true));

    for (body, expected) in [
        (
            r#"{"ok":true,"service":"other"}"#,
            "belongs to unexpected service 'other'",
        ),
        (r#"{"ok":false}"#, "reported ok!=true"),
        (r#"{"ok":"true"}"#, "reported ok!=true"),
        (r#"{"ok":null}"#, "reported ok!=true"),
        (r#"{"service":"asa-client-stream"}"#, "reported ok!=true"),
        ("[1,2]", "reported ok!=true"),
        ("not json", "non-JSON /health response"),
        (r#"{"ok":true} trailing"#, "non-JSON /health response"),
        ("", "non-JSON /health response"),
    ] {
        let err = probe_health_body(body).expect_err(&format!("expected error for {body}"));
        assert!(
            err.contains(expected),
            "body {body}: error '{err}' should contain '{expected}'"
        );
    }
}
