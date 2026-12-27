//! #874 integration proof: five 50 KiB worker reports move to a synthesis
//! worker by scoped reference pages only. The lead polls with
//! `includeOutput=false`, previews oversized/short inputs with zero launches,
//! submits a short synthesis task with `inputReferences`, and a real worker
//! child reads every granted page with its scoped token. Expiry, pinned
//! consumer grants and requestId replay close the proof.
use serde_json::{json, Value};
use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const TOKEN: &str = "large-handoff-e2e-owner-token";
const BIN: &str = env!("CARGO_BIN_EXE_agent-relay");
const REPORT_BYTES: u64 = 51_200;

fn dechunk(body: &str) -> String {
    let (mut out, mut rest) = (String::new(), body);
    while let Some(end) = rest.find("\r\n") {
        let Ok(size) = usize::from_str_radix(rest[..end].trim().split(';').next().unwrap_or(""), 16) else { break };
        if size == 0 { break }
        let Some(chunk) = rest.get(end + 2..end + 2 + size) else { break };
        out.push_str(chunk);
        rest = rest.get(end + 2 + size + 2..).unwrap_or("");
    }
    out
}
fn try_http(port: u16, method: &str, path: &str, token: Option<&str>, body: &str) -> Option<(u16, String)> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(20)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(20)));
    let auth = token.map_or_else(String::new, |t| format!("Authorization: Bearer {t}\r\n"));
    let request = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    stream.write_all(request.as_bytes()).ok()?;
    let (mut bytes, mut buf) = (Vec::new(), [0u8; 16384]);
    loop {
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => bytes.extend_from_slice(&buf[..n]),
        }
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let (head, rest) = text.split_once("\r\n\r\n")?;
    let status: u16 = head.split_whitespace().nth(1)?.parse().ok()?;
    let body = if head.to_ascii_lowercase().contains("transfer-encoding: chunked") { dechunk(rest) } else { rest.to_owned() };
    Some((status, body))
}
fn http_json(port: u16, method: &str, path: &str, token: Option<&str>, body: &str) -> (u16, String, Value) {
    let (status, text) = try_http(port, method, path, token, body).unwrap_or_else(|| panic!("no response for {method} {path}"));
    let value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("invalid JSON for {method} {path}: {e}: {text}"));
    (status, text, value)
}
fn write_script(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}
fn python3() -> String {
    if let Ok(path) = std::env::var("PATH") {
        for dir in path.split(':') {
            let candidate = Path::new(dir).join("python3");
            if candidate.is_file() { return candidate.to_string_lossy().into_owned(); }
        }
    }
    "python3".to_owned()
}
struct Server { child: Child, dir: PathBuf, port: u16 }
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.dir);
    }
}
fn start_server(root: &Path, registry: &Path) -> Server {
    let port = TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
    fs::create_dir_all(root.join("state")).unwrap();
    let log = root.join("server.log");
    let log_file = fs::OpenOptions::new().create(true).write(true).truncate(true).open(&log).unwrap();
    let mut child = Command::new(BIN).arg("serve")
        .env("AGENT_RELAY_AGENTS_FILE", registry).env("AGENT_RELAY_STATE_DIR", root.join("state"))
        .env("AGENT_RELAY_TOKEN", TOKEN).env("AGENT_RELAY_TOKEN_FILE", root.join("token"))
        .env("AGENT_RELAY_PORT", port.to_string()).env("AGENT_RELAY_HOST", "127.0.0.1")
        .env("AGENT_RELAY_PREFERENCES_FILE", root.join("preferences.json"))
        .env("AGENT_RELAY_OUTPUT_STORE", "persistent")
        .env("AGENT_RELAY_MAX_COMMAND_INPUT_BYTES", "4096")
        .env("HOME", root.join("home")).env("XDG_STATE_HOME", root.join("xdg"))
        .env_remove("AGENT_RELAY_WORKER_TOKEN").env_remove("AGENT_RELAY_TEAM_TOKEN").env_remove("AGENT_RELAY_PARENT_TASK_ID")
        .env_remove("AGENT_RELAY_URL").env_remove("A2A_RELAY_URL")
        .current_dir(root).stdout(Stdio::from(log_file.try_clone().unwrap())).stderr(Stdio::from(log_file)).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("server exited {status}: {}", fs::read_to_string(&log).unwrap_or_default());
        }
        if matches!(try_http(port, "GET", "/healthz", None, ""), Some((200, _))) { break }
        assert!(Instant::now() < deadline, "server did not start: {}", fs::read_to_string(&log).unwrap_or_default());
        std::thread::sleep(Duration::from_millis(50));
    }
    Server { child, dir: root.to_owned(), port }
}

#[test]
fn large_handoff_by_reference_pages_without_lead_copying_bodies() {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let raw_root = std::env::temp_dir().join(format!("relay-large-handoff-e2e-{}-{}", std::process::id(), nanos));
    fs::create_dir_all(&raw_root).unwrap();
    let root = fs::canonicalize(&raw_root).unwrap();
    for d in ["home", "state"] { fs::create_dir_all(root.join(d)).unwrap(); }

    // Reporter worker: argv input "REPORT <n>" -> exactly 51200 bytes with a unique marker.
    let reporter = root.join("reporter.py");
    write_script(&reporter, &format!(r#"#!/usr/bin/env python3
import sys
n = sys.argv[1].split()[-1]
marker = ("REPORT-%s-MARKER " % n).encode()
body = (marker * (({n} // len(marker)) + 1))[:{n}-1] + b"x"
sys.stdout.buffer.write(body)
"#, n = REPORT_BYTES));
    // Synthesis worker: parse manifest refIds from argv input, inspect + page-read
    // each granted ref with the scoped worker token, verify byte count and sha,
    // attempt the unrelated ref from a file, print a short proof line.
    let synth = root.join("synth.py");
    write_script(&synth, r#"#!/usr/bin/env python3
import base64, hashlib, json, os, sys, time, urllib.request, urllib.error
text = sys.argv[1]
if "SLOW" in text:
    time.sleep(3)
base = os.environ["AGENT_RELAY_URL"].rstrip("/")
token = os.environ["AGENT_RELAY_WORKER_TOKEN"]
def get(path):
    req = urllib.request.Request(base + path, headers={"Authorization": "Bearer " + token})
    return urllib.request.urlopen(req, timeout=10).read()
refs = []
inside = False
for line in text.splitlines():
    if line.startswith("[relay:granted-input-references]"): inside = True; continue
    if line.startswith("[/relay:granted-input-references]"): inside = False
    if inside and line.startswith("refId="):
        refs.append(line.split()[0].split("=", 1)[1])
total = 0
for r in refs:
    meta = json.loads(get("/v1/output-references/%s/metadata" % r))
    data = b""
    off = 0
    while True:
        page = json.loads(get("/v1/output-references/%s?offset=%d&limit=8192" % (r, off)))
        data += base64.b64decode(page["contentBase64"])
        if page["eof"]: break
        off = page["nextOffset"]
    assert len(data) == meta["byteLen"], (len(data), meta["byteLen"])
    assert hashlib.sha256(data).hexdigest() == meta["sha256"]
    total += len(data)
unrelated_denied = False
ufile = os.environ.get("SYNTH_UNRELATED_FILE", "")
if ufile and os.path.exists(ufile):
    uref = open(ufile).read().strip()
    try:
        get("/v1/output-references/%s/metadata" % uref)
    except urllib.error.HTTPError as e:
        unrelated_denied = e.code in (403, 404)
print("synth ok refs=%d bytes=%d unrelated_denied=%s" % (len(refs), total, "true" if unrelated_denied else "false"))
"#);
    let unrelated_file = root.join("unrelated-ref.txt");
    let s = |p: &Path| p.to_str().unwrap().to_owned();
    let python = python3();
    let registry = root.join("agents.json");
    fs::write(&registry, json!({"agents": [
        {"id": "reporter", "type": "command", "command": python.clone(), "args": [s(&reporter)], "cwd": s(&root), "harness": "report-harness", "provider": "local", "model": "reporter-1"},
        {"id": "synth", "type": "command", "command": python.clone(), "args": [s(&synth)], "cwd": s(&root), "harness": "synth-harness", "provider": "local", "model": "synth-model-1", "env": {"SYNTH_UNRELATED_FILE": s(&unrelated_file)}},
        {"id": "web", "type": "http", "url": "http://127.0.0.1:9/agent", "harness": "web", "provider": "remote", "model": "web-1"}
    ]}).to_string()).unwrap();

    let mut server = start_server(&root, &registry);
    let port = server.port;
    let mut lead_texts: Vec<String> = Vec::new();
    let markers: Vec<String> = (1..=6).map(|i| format!("REPORT-{i}-MARKER")).collect();

    let task_count = |port: u16| -> usize {
        let (st, _, v) = http_json(port, "GET", "/v1/tasks?limit=200", Some(TOKEN), "");
        assert_eq!(st, 200, "{v}");
        v["tasks"].as_array().unwrap().len()
    };
    let wait_done = |port: u16, id: &str, record: &mut Vec<String>| -> Value {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let (st, text, v) = http_json(port, "GET", &format!("/v1/tasks/{id}?includeOutput=false"), Some(TOKEN), "");
            assert_eq!(st, 200, "{v}");
            record.push(text);
            if v["status"] == "completed" { return v; }
            assert!(!matches!(v["status"].as_str(), Some("failed" | "cancelled" | "timed_out")) && Instant::now() < deadline, "task {id}: {v}");
            std::thread::sleep(Duration::from_millis(40));
        }
    };

    assert_eq!(task_count(port), 0);
    // Five reports from five disposable workers; lead never sees bodies.
    let mut object_ids: Vec<String> = Vec::new();
    for i in 1..=6u64 {
        let (st, text, task) = http_json(port, "POST", "/v1/tasks", Some(TOKEN), &json!({"agentId": "reporter", "input": format!("REPORT {i}")}).to_string());
        assert!(matches!(st, 200 | 202), "{st} {task}");
        lead_texts.push(text);
        let id = task["id"].as_str().unwrap().to_owned();
        let done = wait_done(port, &id, &mut lead_texts);
        assert!(done.get("output").is_none(), "includeOutput=false must omit output: {done}");
        assert_eq!(done["outputBytes"], json!(REPORT_BYTES), "{done}");
        let oid = done["outputObjectId"].as_str().unwrap_or_else(|| panic!("no outputObjectId: {done}")).to_owned();
        if i <= 5 { object_ids.push(oid.clone()); }
        if i == 6 {
            // sixth report exists only as the unrelated reference
            let (st, text, r6) = http_json(port, "POST", "/v1/output-references", Some(TOKEN), &json!({"objectId": oid, "scopeKind": "delegator", "scopeId": "lead"}).to_string());
            assert_eq!(st, 201, "{r6}");
            lead_texts.push(text);
            fs::write(&unrelated_file, r6["refId"].as_str().unwrap()).unwrap();
        }
    }
    // Each stored output is exactly one payload file with owner-only perms.
    let objects_dir = server.dir.join("state/outputs/objects");
    for oid in &object_ids {
        let p = objects_dir.join(format!("{oid}.bin"));
        let md = fs::metadata(&p).unwrap();
        assert_eq!(md.len(), REPORT_BYTES, "{p:?}");
        assert_eq!(md.permissions().mode() & 0o777, 0o600, "{p:?}");
    }
    let bin_count = fs::read_dir(&objects_dir).unwrap().filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().ends_with(".bin")).count();
    assert_eq!(bin_count, 6, "five granted reports plus the unrelated sixth");

    // Lead creates five refs from metadata only.
    let mut ref_ids: Vec<String> = Vec::new();
    for oid in &object_ids {
        let (st, text, r) = http_json(port, "POST", "/v1/output-references", Some(TOKEN), &json!({"objectId": oid, "scopeKind": "delegator", "scopeId": "lead"}).to_string());
        assert_eq!(st, 201, "{r}");
        lead_texts.push(text);
        assert_eq!(r["byteLen"], json!(REPORT_BYTES));
        ref_ids.push(r["refId"].as_str().unwrap().to_owned());
    }
    for text in &lead_texts {
        for m in &markers { assert!(!text.contains(m), "lead saw a report marker: {text}"); }
        assert!(!text.contains(&s(&server.dir)), "lead saw a raw path");
    }
    let lead_bytes: usize = lead_texts.iter().map(|t| t.len()).sum();
    assert!(lead_bytes < 200_000, "lead-visible bytes {lead_bytes} must stay well under 250 KiB");

    // Preview oversized inline: exact counts, supported alternative, zero launches.
    let before = task_count(port);
    let big = "x".repeat(256_000);
    let (st, text, pv) = http_json(port, "POST", "/v1/tasks/preview", Some(TOKEN), &json!({"agentId": "synth", "input": big}).to_string());
    lead_texts.push(text);
    assert_eq!(st, 200, "{pv}");
    assert_eq!(pv["canRun"], json!(false), "{pv}");
    assert_eq!(pv["actualBytes"], json!(256_000), "{pv}");
    assert_eq!(pv["allowedBytes"], json!(4096), "{pv}");
    assert_eq!(pv["overBy"], json!(256_000 - 4096), "{pv}");
    assert_eq!(pv["identity"]["provider"], json!("local"), "{pv}");
    assert_eq!(pv["identity"]["model"], json!("synth-model-1"), "{pv}");
    assert_eq!(pv["identity"]["harness"], json!("synth-harness"), "{pv}");
    assert!(pv["supportedAlternatives"].as_array().unwrap().iter().any(|a| a["kind"] == "inputReferences"), "{pv}");
    assert_eq!(task_count(port), before, "preview launched work");

    // POST oversized inline: 413 actionable counts, zero launches.
    let (st, text, err) = http_json(port, "POST", "/v1/tasks", Some(TOKEN), &json!({"agentId": "synth", "input": big}).to_string());
    lead_texts.push(text);
    assert_eq!(st, 413, "{err}");
    assert_eq!(err["error"], json!("command_input_too_large"), "{err}");
    assert_eq!(err["actualBytes"], json!(256_000), "{err}");
    assert_eq!(err["allowedBytes"], json!(4096), "{err}");
    assert_eq!(task_count(port), before, "oversized POST launched work");

    // Preview short synthesis with five references: within limit, metadata only.
    let refs_json: Vec<Value> = ref_ids.iter().map(|r| json!(r)).collect();
    let (st, text, pv) = http_json(port, "POST", "/v1/tasks/preview", Some(TOKEN), &json!({"agentId": "synth", "input": "Synthesize the selected reports.", "inputReferences": refs_json}).to_string());
    lead_texts.push(text.clone());
    assert_eq!(st, 200, "{pv}");
    assert_eq!(pv["canRun"], json!(true), "{pv}");
    assert!(pv["actualBytes"].as_u64().unwrap() <= 4096, "{pv}");
    assert_eq!(pv["actualBytes"].as_u64().unwrap(), pv["inputBytes"].as_u64().unwrap() + pv["manifestBytes"].as_u64().unwrap(), "{pv}");
    assert_eq!(pv["references"].as_array().unwrap().len(), 5, "{pv}");
    for r in pv["references"].as_array().unwrap() {
        assert!(r.get("contentBase64").is_none() && r.get("content").is_none() && r.get("text").is_none(), "metadata only: {r}");
        assert_eq!(r["byteLen"], json!(REPORT_BYTES));
    }
    assert_eq!(pv["delivery"]["transfer"], json!("local"), "{pv}");
    assert_eq!(pv["delivery"]["externalApprovalRequired"], json!(false), "{pv}");
    assert!(!text.contains(&s(&server.dir)), "preview leaked a path");
    assert_eq!(task_count(port), before, "reference preview launched work");

    // HTTP adapters are never offered reference delivery.
    let (st, _, pv) = http_json(port, "POST", "/v1/tasks/preview", Some(TOKEN), &json!({"agentId": "web", "input": "hello", "inputReferences": refs_json}).to_string());
    assert_eq!(st, 200, "{pv}");
    assert_eq!(pv["canRun"], json!(false), "{pv}");
    assert_eq!(pv["refusal"]["code"], json!("input_references_unsupported_adapter"), "{pv}");
    assert_eq!(pv["delivery"]["externalApprovalRequired"], json!(true), "{pv}");

    // Submit the short synthesis task; the real worker reads pages by scoped token.
    let (st, text, task) = http_json(port, "POST", "/v1/tasks", Some(TOKEN), &json!({"agentId": "synth", "input": "Synthesize the selected reports.", "requestId": "synth-1", "inputReferences": refs_json}).to_string());
    assert!(matches!(st, 200 | 202), "{st} {task}");
    lead_texts.push(text);
    let synth_id = task["id"].as_str().unwrap().to_owned();
    let done = wait_done(port, &synth_id, &mut lead_texts);
    let bindings = done["inputReferenceBindings"].as_array().unwrap().clone();
    assert_eq!(bindings.len(), 5, "{done}");
    for (b, src) in bindings.iter().zip(&ref_ids) {
        assert_ne!(b["consumerRefId"].as_str().unwrap(), src.as_str(), "consumer ref must be independent: {b}");
        assert_eq!(b["sourceRefId"].as_str().unwrap(), src.as_str());
    }
    // Full output (default) carries the worker's proof line.
    let (st, text, full) = http_json(port, "GET", &format!("/v1/tasks/{synth_id}"), Some(TOKEN), "");
    assert_eq!(st, 200, "{full}");
    lead_texts.push(text);
    let out = full["output"].as_str().unwrap_or("");
    assert!(out.contains("refs=5"), "{full}");
    assert!(out.contains("bytes=256000"), "{full}");
    assert!(out.contains("unrelated_denied=true"), "{full}");
    for m in &markers { assert!(!out.contains(m), "synth output leaked a marker: {out}"); }

    // Consumer grants are revoked at the terminal transition.
    let consumer0 = bindings[0]["consumerRefId"].as_str().unwrap().to_owned();
    let (st, _, denied) = http_json(port, "GET", &format!("/v1/output-references/{consumer0}/metadata"), Some(TOKEN), "");
    assert_eq!(st, 403, "{denied}");

    // Replay with the same requestId returns the same task and pinned versions.
    let (st, text, replay) = http_json(port, "POST", "/v1/tasks", Some(TOKEN), &json!({"agentId": "synth", "input": "Synthesize the selected reports.", "requestId": "synth-1", "inputReferences": refs_json}).to_string());
    lead_texts.push(text);
    assert_eq!(st, 200, "{replay}");
    assert_eq!(replay["id"].as_str().unwrap(), synth_id.as_str(), "{replay}");
    assert_eq!(replay["inputReferenceBindings"], json!(bindings), "{replay}");

    // Regression (#874 review): consumer references minted at admission must
    // be revoked when admission then fails, or idempotent replay mints a
    // throwaway set. A requestId conflict after mint must not leave live
    // worker-scoped refs behind.
    let live_worker_refs = |dir: &Path| -> i64 {
        let db = dir.join("state/outputs/outputs.sqlite3");
        let script = "import os, sqlite3, sys\nfor _ in range(50):\n    try:\n        c = sqlite3.connect('file:%s?mode=ro' % os.environ['LEAK_DB'], uri=True)\n        print(c.execute(\"SELECT count(*) FROM refs WHERE scope_kind='worker' AND revoked=0\").fetchone()[0])\n        break\n    except sqlite3.OperationalError:\n        import time; time.sleep(0.1)\nelse:\n    sys.exit('db locked')\n";
        let out = Command::new(python3()).arg("-c").arg(script).env("LEAK_DB", &db).output().unwrap();
        assert!(out.status.success(), "ref count failed: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().parse().unwrap()
    };
    let (st, _, first) = http_json(port, "POST", "/v1/tasks", Some(TOKEN), &json!({"agentId": "synth", "input": "Synthesize one report.", "requestId": "conflict-check", "inputReferences": [ref_ids[0].clone()]}).to_string());
    assert!(matches!(st, 200 | 202), "{st} {first}");
    let first_id = first["id"].as_str().unwrap().to_owned();
    let first_done = wait_done(port, &first_id, &mut lead_texts);
    let first_bindings = first_done["inputReferenceBindings"].clone();
    let live_before = live_worker_refs(&server.dir);
    // Restart so the original task is no longer in memory: the in-memory
    // requestId pre-check misses and the conflict surfaces at
    // intake.reserve_normal, after consumer refs were minted for a fresh id.
    let _ = server.child.kill();
    let _ = server.child.wait();
    std::mem::forget(server);
    let server = start_server(&root, &registry);
    let port = server.port;
    // Same requestId, changed body: admission mints two consumer refs for a
    // fresh id, then reserve_normal returns Conflict -> 409, refs revoked.
    let (st, _, conflict) = http_json(port, "POST", "/v1/tasks", Some(TOKEN), &json!({"agentId": "synth", "input": "Synthesize two different reports.", "requestId": "conflict-check", "inputReferences": [ref_ids[0].clone(), ref_ids[1].clone()]}).to_string());
    assert_eq!(st, 409, "{conflict}");
    assert_eq!(conflict["error"], json!("request_id_conflict"), "{conflict}");
    assert_eq!(live_worker_refs(&server.dir), live_before, "conflict leaked live worker-scoped consumer refs");
    // Idempotent replay of the original body still returns the original task
    // and its persisted bindings, and its throwaway mint is revoked too.
    let (st, _, replay2) = http_json(port, "POST", "/v1/tasks", Some(TOKEN), &json!({"agentId": "synth", "input": "Synthesize one report.", "requestId": "conflict-check", "inputReferences": [ref_ids[0].clone()]}).to_string());
    assert_eq!(st, 200, "{replay2}");
    assert_eq!(replay2["id"].as_str().unwrap(), first_id.as_str(), "{replay2}");
    assert_eq!(replay2["inputReferenceBindings"], first_bindings, "{replay2}");
    assert_eq!(live_worker_refs(&server.dir), live_before, "replay leaked live worker-scoped consumer refs");

    // Expiry: a 1-second source reference denies metadata, preview and new
    // submission with 410 before cleanup; an already-admitted slow task's
    // independent pin still reads the exact version after the source expires.
    let (st, _, short) = http_json(port, "POST", "/v1/output-references", Some(TOKEN), &json!({"objectId": object_ids[0], "scopeKind": "delegator", "scopeId": "shortlived", "retention": {"kind": "ttl_seconds", "ttlSeconds": 2}}).to_string());
    assert_eq!(st, 201, "{short}");
    let short_ref = short["refId"].as_str().unwrap().to_owned();
    let (st, text, slow) = http_json(port, "POST", "/v1/tasks", Some(TOKEN), &json!({"agentId": "synth", "input": "SLOW Synthesize the selected reports.", "inputReferences": [short_ref.clone()]}).to_string());
    assert!(matches!(st, 200 | 202), "{st} {slow}");
    lead_texts.push(text);
    let slow_id = slow["id"].as_str().unwrap().to_owned();
    std::thread::sleep(Duration::from_millis(2600));
    let (st, _, denied) = http_json(port, "GET", &format!("/v1/output-references/{short_ref}/metadata"), Some(TOKEN), "");
    assert_eq!(st, 410, "{denied}");
    let (st, _, pv) = http_json(port, "POST", "/v1/tasks/preview", Some(TOKEN), &json!({"agentId": "synth", "input": "Synthesize.", "inputReferences": [short_ref.clone()]}).to_string());
    assert_eq!(st, 410, "{pv}");
    assert_eq!(pv["error"], json!("expired"), "{pv}");
    let before = task_count(port);
    let (st, _, err) = http_json(port, "POST", "/v1/tasks", Some(TOKEN), &json!({"agentId": "synth", "input": "Synthesize.", "inputReferences": [short_ref.clone()]}).to_string());
    assert_eq!(st, 410, "{err}");
    assert_eq!(task_count(port), before, "expired submission launched work");
    // The admitted slow task read its pinned version after source expiry.
    let slow_done = wait_done(port, &slow_id, &mut lead_texts);
    assert_eq!(slow_done["status"], json!("completed"), "{slow_done}");
    let (st, _, full) = http_json(port, "GET", &format!("/v1/tasks/{slow_id}"), Some(TOKEN), "");
    assert_eq!(st, 200, "{full}");
    let out = full["output"].as_str().unwrap_or("");
    assert!(out.contains("refs=1") && out.contains(&format!("bytes={REPORT_BYTES}")), "{full}");

    // Lead-visible traffic never carried a report body or a raw path.
    let joined = lead_texts.join("\n");
    for m in &markers { assert!(!joined.contains(m), "lead saw {m}"); }
    assert!(!joined.contains(&s(&server.dir)), "lead saw a raw path");
    drop(server);
}
