use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_remember")
}

fn temp_dir(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "remember-cli-{test}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn run(db: &Path, args: &[&str]) -> String {
    let output = Command::new(bin())
        .arg("--db")
        .arg(db)
        .args(args)
        .output()
        .expect("run remember");
    assert!(
        output.status.success(),
        "args={args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).to_string()
}

#[test]
fn cli_remember_recall_forget_roundtrip() {
    let dir = temp_dir("roundtrip");
    let db = dir.join("memory.json");

    let out = run(
        &db,
        &[
            "add",
            "User prefers concise answers",
            "--kind",
            "semantic",
            "--tag",
            "preference,user",
            "--importance",
            "0.9",
        ],
    );
    assert!(out.contains("remembered m_"), "unexpected output: {out}");
    let id = out
        .split_whitespace()
        .nth(1)
        .expect("id in output")
        .to_string();

    let out = run(&db, &["recall", "concise preference"]);
    assert!(out.contains("User prefers concise answers"), "{out}");
    assert!(!out.contains("no memories matched"), "{out}");

    let out = run(&db, &["stats"]);
    assert!(out.contains("semantic: 1"), "{out}");

    let out = run(&db, &["forget", &id]);
    assert!(out.contains("forgot"), "{out}");
    let out = run(&db, &["stats"]);
    assert!(out.contains("total: 0"), "{out}");
}

#[test]
fn bench_on_sample_locomo() {
    let dir = temp_dir("bench");
    let db = dir.join("memory.json");
    let dataset = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample_locomo.json");
    let out = run(
        &db,
        &[
            "bench",
            "--dataset",
            dataset.to_str().unwrap(),
            "--format",
            "locomo",
            "--reader",
            "extractive",
            "--topk",
            "3",
        ],
    );
    assert!(out.contains("format: locomo"), "{out}");
    assert!(out.contains("questions: 4"), "{out}");
    assert!(out.contains("retrieval Recall@3:"), "{out}");
    assert!(out.contains("temporal:"), "{out}");
    assert!(out.contains("single-hop:"), "{out}");
}

#[test]
fn bench_reader_mode_validation() {
    let dir = temp_dir("reader-mode-validation");
    let db = dir.join("memory.json");
    let dataset = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample_locomo.json");
    let dataset = dataset.to_str().unwrap();

    let bogus = Command::new(bin())
        .arg("--db")
        .arg(&db)
        .args([
            "bench",
            "--dataset",
            dataset,
            "--format",
            "locomo",
            "--reader",
            "extractive",
            "--reader-mode",
            "bogus",
        ])
        .output()
        .expect("run remember");
    assert!(!bogus.status.success(), "bogus reader-mode must fail");
    let stderr = String::from_utf8_lossy(&bogus.stderr);
    assert!(stderr.contains("unknown --reader-mode"), "{stderr}");

    let mismatch = Command::new(bin())
        .arg("--db")
        .arg(&db)
        .args([
            "bench",
            "--dataset",
            dataset,
            "--format",
            "locomo",
            "--reader",
            "extractive",
            "--reader-mode",
            "timeline",
        ])
        .output()
        .expect("run remember");
    assert!(
        !mismatch.status.success(),
        "prompt style needs --reader llm"
    );
    let stderr = String::from_utf8_lossy(&mismatch.stderr);
    assert!(stderr.contains("only applies to --reader llm"), "{stderr}");
}

/// Spawn a local OpenAI-compatible mock that answers `count` requests with
/// `Final: test answer` and returns the captured request bodies.
#[cfg(feature = "llm")]
fn spawn_mock_llm(count: usize) -> (String, std::thread::JoinHandle<Vec<String>>) {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = std::thread::spawn(move || {
        let mut bodies = Vec::new();
        for _ in 0..count {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buf = [0u8; 16384];
            loop {
                let n = stream.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    break;
                }
                request.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&request);
                if let Some(header_end) = text.find("\r\n\r\n") {
                    let length = text
                        .lines()
                        .find(|l| l.to_ascii_lowercase().starts_with("content-length:"))
                        .and_then(|l| l.split(':').nth(1))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if request.len() >= header_end + 4 + length {
                        break;
                    }
                }
            }
            let text = String::from_utf8_lossy(&request).to_string();
            let body_start = text.find("\r\n\r\n").map(|i| i + 4).unwrap_or(0);
            bodies.push(text[body_start..].to_string());
            let response = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\r\n\
                            {\"choices\":[{\"message\":{\"content\":\"Final: test answer\"}}]}";
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
        bodies
    });
    std::thread::sleep(std::time::Duration::from_millis(100));
    (format!("http://127.0.0.1:{port}"), handle)
}

#[cfg(feature = "llm")]
#[test]
fn bench_llm_reader_mode_and_env_are_reflected_in_config() {
    let dir = temp_dir("llm-reader-mode");
    let db = dir.join("memory.json");
    let dataset = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample_locomo.json");

    // 1. --reader-mode temporal sets the prompt style without any env var,
    //    and the report config names the prompt that actually ran.
    let (base, server) = spawn_mock_llm(4);
    let out = Command::new(bin())
        .current_dir(&dir)
        .arg("--db")
        .arg(&db)
        .args([
            "bench",
            "--dataset",
            dataset.to_str().unwrap(),
            "--format",
            "locomo",
            "--reader",
            "llm",
            "--reader-mode",
            "temporal",
            "--topk",
            "3",
        ])
        .env("REMEMBER_LLM_BASE_URL", &base)
        .env("REMEMBER_LLM_MODEL", "mock")
        .env("REMEMBER_LLM_API_KEY", "test")
        .env_remove("REMEMBER_READER_PROMPT")
        .output()
        .expect("run remember");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stderr: {stderr}");
    assert!(stdout.contains("reader=temporal"), "{stdout}");
    let bodies = server.join().unwrap();
    assert_eq!(bodies.len(), 4);
    assert!(
        bodies[0].contains("never guess a date"),
        "temporal prompt reached the model: {}",
        bodies[0]
    );

    // 2. REMEMBER_READER_PROMPT without the flag is also reported truthfully.
    let (base, server) = spawn_mock_llm(4);
    let out = Command::new(bin())
        .current_dir(&dir)
        .arg("--db")
        .arg(&db)
        .args([
            "bench",
            "--dataset",
            dataset.to_str().unwrap(),
            "--format",
            "locomo",
            "--reader",
            "llm",
            "--topk",
            "3",
        ])
        .env("REMEMBER_LLM_BASE_URL", &base)
        .env("REMEMBER_LLM_MODEL", "mock")
        .env("REMEMBER_LLM_API_KEY", "test")
        .env("REMEMBER_READER_PROMPT", "timeline")
        .output()
        .expect("run remember");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stderr: {stderr}");
    assert!(stdout.contains("reader=timeline"), "{stdout}");
    let bodies = server.join().unwrap();
    assert_eq!(bodies.len(), 4);
    assert!(
        bodies[0].contains("oldest to newest"),
        "timeline prompt reached the model: {}",
        bodies[0]
    );
}

#[test]
fn doctor_passes_on_fresh_and_populated_stores() {
    let dir = temp_dir("doctor-ok");
    let db = dir.join("memory.json");

    let out = run(&db, &["doctor"]);
    assert!(out.contains("doctor: all checks passed"), "{out}");

    run(&db, &["add", "doctor probe memory"]);
    let out = run(&db, &["doctor"]);
    assert!(out.contains("store-dup-ids"), "{out}");
    assert!(out.contains("doctor: all checks passed"), "{out}");
}

#[test]
fn doctor_fails_with_exit_1_on_corrupt_store() {
    let dir = temp_dir("doctor-fail");
    let db = dir.join("memory.json");
    run(&db, &["add", "will be corrupted"]);

    // Corrupt the store on purpose.
    fs::write(&db, "{not json").unwrap();

    let output = Command::new(bin())
        .arg("--db")
        .arg(&db)
        .args(["doctor"])
        .output()
        .expect("run remember");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!output.status.success(), "must exit non-zero: {stdout}");
    assert!(stdout.contains("[fail] store-load"), "{stdout}");
}

#[test]
fn doctor_json_output_is_parseable_and_carries_exit_code() {
    let dir = temp_dir("doctor-json");
    let db = dir.join("memory.json");
    run(&db, &["add", "doctor json probe"]);

    let out = run(&db, &["doctor", "--json"]);
    let value: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");
    let findings = value["findings"].as_array().expect("findings array");
    assert!(
        findings
            .iter()
            .all(|f| f["check"].is_string() && f["status"].is_string() && f["detail"].is_string()),
        "{value}"
    );
    assert!(
        findings
            .iter()
            .any(|f| f["check"] == "store-load" && f["status"] == "ok"),
        "{value}"
    );
}

#[test]
fn doctor_warns_on_stale_tmp_files() {
    let dir = temp_dir("doctor-tmp");
    let db = dir.join("memory.json");
    run(&db, &["add", "tmp leftover probe"]);
    fs::write(dir.join("memory.json.tmp"), "stale save").unwrap();

    let out = run(&db, &["doctor"]);
    assert!(out.contains("[warning] tmp-leftovers"), "{out}");
    assert!(out.contains("memory.json.tmp"), "{out}");
}

#[test]
fn compare_builds_table_from_saved_reports() {
    let dir = temp_dir("compare");
    let db = dir.join("memory.json");
    let dataset = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample_locomo.json");

    // Two runs with one differing knob each, saved to distinct files.
    let a = run(
        &db,
        &[
            "bench",
            "--dataset",
            dataset.to_str().unwrap(),
            "--format",
            "locomo",
            "--reader",
            "extractive",
            "--topk",
            "3",
            "--out",
            dir.join("a.json").to_str().unwrap(),
        ],
    );
    assert!(a.contains("format: locomo"), "{a}");
    let b = run(
        &db,
        &[
            "bench",
            "--dataset",
            dataset.to_str().unwrap(),
            "--format",
            "locomo",
            "--reader",
            "extractive",
            "--topk",
            "3",
            "--temporal-bias",
            "4",
            "--out",
            dir.join("b.json").to_str().unwrap(),
        ],
    );
    assert!(b.contains("format: locomo"), "{b}");

    // Compare by config (must show both tbias values).
    let table = run(
        &db,
        &[
            "compare",
            dir.join("a.json").to_str().unwrap(),
            dir.join("b.json").to_str().unwrap(),
        ],
    );
    assert!(table.contains("variant"), "{table}");
    assert!(table.contains("tbias=0"), "{table}");
    assert!(table.contains("tbias=4"), "{table}");
    assert!(table.contains("R@k"), "{table}");

    // Compare by file name (--key name uses the file stem). Rows are
    // whitespace-padded, so match the stem as a whole word.
    let by_name = run(
        &db,
        &[
            "compare",
            "--key",
            "name",
            dir.join("a.json").to_str().unwrap(),
            dir.join("b.json").to_str().unwrap(),
        ],
    );
    let stem_lines: Vec<&str> = by_name
        .lines()
        .filter(|l| l.starts_with("a ") || l.starts_with("b "))
        .collect();
    assert_eq!(stem_lines.len(), 2, "both stems must appear: {by_name}");
}

#[test]
fn rune_script_can_use_memory_api() {
    let dir = temp_dir("script");
    let db = dir.join("memory.json");
    let script = dir.join("agent.rn");
    fs::write(
        &script,
        r#"
pub fn main() {
    mem_remember("The launch window is Friday", "episodic", ["launch"], 0.8);
    let hits = mem_recall("launch friday", 3);
    for hit in hits {
        println!("hit: {}", hit.content);
    }
    println!("count: {}", mem_count());
}
"#,
    )
    .unwrap();

    let out = run(&db, &["run", script.to_str().unwrap()]);
    assert!(out.contains("hit: The launch window is Friday"), "{out}");
    assert!(out.contains("count: 1"), "{out}");

    // Persisted by the host, visible to a later CLI invocation.
    let out = run(&db, &["list", "--limit", "5"]);
    assert!(out.contains("launch window is Friday"), "{out}");
}

// --- Multi-tenant -----------------------------------------------------------

fn run_out(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new(bin())
        .arg("--tenants-root")
        .arg(dir)
        .args(args)
        .output()
        .expect("run remember")
}

fn out_ok(dir: &Path, args: &[&str]) -> String {
    let out = run_out(dir, args);
    assert!(
        out.status.success(),
        "args={args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

#[test]
fn tenants_are_isolated_and_listable() {
    let dir = temp_dir("tenants");

    out_ok(
        &dir,
        &[
            "--tenant",
            "alice",
            "add",
            "Alice prefers tea",
            "--kind",
            "semantic",
        ],
    );

    out_ok(
        &dir,
        &[
            "--tenant",
            "bob",
            "add",
            "Bob prefers coffee",
            "--kind",
            "semantic",
        ],
    );

    // Isolation: alice's recall must not surface bob's memory, and vice versa.
    let out = out_ok(&dir, &["--tenant", "alice", "recall", "coffee"]);
    assert!(out.contains("no memories matched"), "{out}");
    let out = out_ok(&dir, &["--tenant", "bob", "recall", "tea"]);
    assert!(out.contains("no memories matched"), "{out}");

    let out = out_ok(&dir, &["--tenant", "alice", "recall", "tea"]);
    assert!(out.contains("Alice prefers tea"), "{out}");

    // Tenant listing shows both with counts.
    let out = out_ok(&dir, &["tenants", "list"]);
    assert!(out.contains("alice"), "{out}");
    assert!(out.contains("bob"), "{out}");
    assert!(out.contains("total=1"), "{out}");

    // Deletion removes the store file.
    let out = out_ok(&dir, &["tenants", "delete", "alice"]);
    assert!(out.contains("deleted tenant alice"), "{out}");
    let out = out_ok(&dir, &["tenants", "list"]);
    assert!(out.contains("bob"));
    assert!(!out.contains("alice"));

    // Tenant ids are validated: traversal must fail cleanly.
    let out = run_out(&dir, &["--tenant", "../evil", "add", "nope"]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("tenant id"), "{err}");
}

// --- MCP server over stdio --------------------------------------------------

#[test]
fn mcp_serve_roundtrip_over_stdio() {
    let dir = temp_dir("mcp");
    let mut requests = String::new();
    requests.push_str(
        &serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}})
            .to_string(),
    );
    requests.push('\n');
    requests.push_str(
        &serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"}).to_string(),
    );
    requests.push('\n');
    requests.push_str(
        &serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}})
            .to_string(),
    );
    requests.push('\n');
    requests.push_str(
        &serde_json::json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {
            "name": "remember_add",
            "arguments": {"content": "MCP likes tea", "kind": "semantic", "tenant": "mcp-tenant"}
        }})
        .to_string(),
    );
    requests.push('\n');
    requests.push_str(
        &serde_json::json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {
            "name": "remember_recall",
            "arguments": {"query": "mcp tea", "tenant": "mcp-tenant"}
        }})
        .to_string(),
    );
    requests.push('\n');
    requests.push_str(
        &serde_json::json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {
            "name": "remember_recall",
            "arguments": {"query": "mcp tea", "tenant": "other-tenant"}
        }})
        .to_string(),
    );
    requests.push('\n');

    use std::io::Write;
    use std::process::Stdio;
    let mut child = Command::new(bin())
        .arg("--tenants-root")
        .arg(&dir)
        .arg("serve")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn remember serve");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(requests.as_bytes())
        .unwrap();
    let output = child.wait_with_output().expect("collect serve output");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<&str> = stdout.lines().filter(|l| !l.is_empty()).collect();
    // The notification gets no response: 5 requests in, 5 responses out
    // (initialize, tools/list, add, recall, recall).
    assert_eq!(lines.len(), 5, "stdout was: {stdout}");

    let init: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(init["result"]["protocolVersion"], "2024-11-05");
    assert!(init["result"]["serverInfo"]["name"].is_string());

    let tools: serde_json::Value = serde_json::from_str(lines[1]).unwrap();
    let tool_names: Vec<String> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    assert!(tool_names.contains(&"remember_add".to_string()));
    assert!(tool_names.contains(&"remember_recall".to_string()));

    let added: serde_json::Value = serde_json::from_str(lines[2]).unwrap();
    let added_inner: serde_json::Value =
        serde_json::from_str(added["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(added_inner["kind"], "semantic");
    let entry_id = added_inner["id"].as_str().unwrap().to_string();

    let recall: serde_json::Value = serde_json::from_str(lines[3]).unwrap();
    let recall_inner: serde_json::Value =
        serde_json::from_str(recall["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(recall_inner["results"][0]["id"], entry_id.as_str());

    // Tenant isolation through the MCP surface too.
    let other: serde_json::Value = serde_json::from_str(lines[4]).unwrap();
    let other_inner: serde_json::Value =
        serde_json::from_str(other["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(other_inner["results"].as_array().unwrap().is_empty());

    // The MCP write is durable: visible to a later CLI invocation.
    let out = out_ok(&dir, &["--tenant", "mcp-tenant", "list"]);
    assert!(out.contains("MCP likes tea"), "{out}");
}

#[test]
fn mcp_serve_unknown_tool_is_error() {
    let dir = temp_dir("mcp-err");
    use std::io::Write;
    use std::process::Stdio;
    let mut child = Command::new(bin())
        .arg("--tenants-root")
        .arg(&dir)
        .arg("serve")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn remember serve");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(
            serde_json::json!({"jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": {
                "name": "no_such_tool", "arguments": {}
            }})
            .to_string()
            .as_bytes(),
        )
        .unwrap();
    let output = child.wait_with_output().expect("collect serve output");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let resp: serde_json::Value = serde_json::from_str(stdout.lines().next().unwrap()).unwrap();
    assert_eq!(resp["error"]["code"], -32_603);
    assert!(resp["error"]["message"]
        .as_str()
        .unwrap()
        .contains("unknown tool"));
}
