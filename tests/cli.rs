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
