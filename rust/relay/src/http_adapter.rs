use serde_json::{json, Value};
use std::{
    io::Read,
    net::IpAddr,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

const LIMIT: usize = 1024 * 1024;
static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
struct Slot;
impl Drop for Slot {
    fn drop(&mut self) {
        IN_FLIGHT.fetch_sub(1, Ordering::SeqCst);
    }
}
fn failure(status: &str, error: &str) -> Value {
    json!({"status":status,"output":"","error":error})
}

/// HTTP requests still occupying a capacity slot, including detached ones
/// whose caller already cancelled. A slot is released only when the request
/// thread finishes, never when the caller stops waiting.
pub(crate) fn in_flight() -> usize {
    IN_FLIGHT.load(Ordering::SeqCst)
}

pub fn probe_session(agent: &Value, sid: &str, href: &str, ws: &str) -> Option<Value> {
    let url = url::Url::parse(agent.get("url")?.as_str()?).ok()?;
    let host = url.host_str().unwrap_or("").trim_matches(&['[', ']'][..]);
    if url.scheme() != "http"
        || !host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    if IN_FLIGHT.fetch_add(1, Ordering::SeqCst) >= 32 {
        IN_FLIGHT.fetch_sub(1, Ordering::SeqCst);
        return None;
    }
    let _slot = Slot;
    let client = ureq::AgentBuilder::new()
        .redirects(0)
        .try_proxy_from_env(false)
        .timeout(Duration::from_millis(crate::session_capability::TIMEOUT_MS))
        .build();
    let document = json!({"protocolVersion":"relay.adapter/v1","operation":"probeSession","sessionId":sid,"harnessRef":href,"workspace":ws,"timeoutMs":crate::session_capability::TIMEOUT_MS});
    let response = client
        .post(url.as_str())
        .set("content-type", "application/json")
        .send_json(document)
        .ok()?;
    let mut bytes = Vec::new();
    response
        .into_reader()
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > LIMIT {
        return None;
    }
    crate::session_capability::valid_probe(&serde_json::from_slice::<Value>(&bytes).ok()?)
}
pub fn run(agent: &Value, task: &Value, cancel: &AtomicBool) -> Value {
    if cancel.load(Ordering::Relaxed) {
        return failure("cancelled", "Task cancelled");
    }
    let Some(raw_url) = agent.get("url").and_then(Value::as_str) else {
        return failure("failed", "Invalid adapter URL");
    };
    let Ok(url) = url::Url::parse(raw_url) else {
        return failure("failed", "Invalid adapter URL");
    };
    let host = url.host_str().unwrap_or("").trim_matches(&['[', ']'][..]);
    if url.scheme() != "http"
        || !host
            .parse::<IpAddr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(false)
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return failure("failed", "Adapter URL must use a literal loopback address");
    }
    let timeout_ms = task
        .get("timeoutMs")
        .and_then(Value::as_u64)
        .unwrap_or(30000)
        .max(1);
    let timeout = Duration::from_millis(timeout_ms);
    let deadline = Instant::now() + timeout;
    let timed_out = move || failure("timed_out", &crate::adapter::overrun(timeout_ms, &[]));
    let broken = move |error: &str| {
        if Instant::now() >= deadline {
            timed_out()
        } else {
            failure("failed", error)
        }
    };
    let url = url.to_string();
    let mut document = json!({"protocolVersion":"relay.adapter/v1", "task": {"id":task.get("id"),"sessionId":task.get("sessionId"),"input":task.get("input"),"timeoutMs":task.get("timeoutMs")}});
    if let Some(role) = task
        .get("role")
        .filter(|r| r.get("delivery").and_then(Value::as_str) == Some("adapter"))
    {
        document["role"] = json!({"id":role.get("id"),"instructions":role.get("instructions")});
    }
    let mut active = IN_FLIGHT.load(Ordering::SeqCst);
    loop {
        if active >= 32 {
            return failure("failed", "HTTP adapter capacity exceeded");
        }
        match IN_FLIGHT.compare_exchange(active, active + 1, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => break,
            Err(actual) => active = actual,
        }
    }
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let _slot = Slot;
        let client = ureq::AgentBuilder::new()
            .redirects(0)
            .try_proxy_from_env(false)
            .timeout(timeout)
            .build();
        let response = match client
            .post(&url)
            .set("content-type", "application/json")
            .send_json(document)
        {
            Ok(r) | Err(ureq::Error::Status(_, r)) => r,
            Err(_) => {
                let _ = tx.send(broken("HTTP adapter request failed"));
                return;
            }
        };
        let code = response.status();
        if (300..400).contains(&code) {
            let _ = tx.send(failure(
                "failed",
                "HTTP adapter redirected; redirects are not followed",
            ));
            return;
        }
        let is_json = response
            .header("content-type")
            .unwrap_or("")
            .to_ascii_lowercase()
            .contains("application/json");
        let mut bytes = Vec::new();
        if response
            .into_reader()
            .take((LIMIT + 1) as u64)
            .read_to_end(&mut bytes)
            .is_err()
        {
            let _ = tx.send(broken("HTTP adapter response read failed"));
            return;
        }
        let truncated = bytes.len() > LIMIT;
        bytes.truncate(LIMIT);
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let ok = (200..300).contains(&code);
        let result = if is_json {
            if truncated {
                failure("failed", "Adapter response exceeded output limit")
            } else if let Ok(v) = serde_json::from_str::<Value>(&text) {
                if v.get("protocolVersion").and_then(Value::as_str) != Some("relay.adapter/v1")
                    || !matches!(
                        v.get("status").and_then(Value::as_str),
                        Some("completed" | "failed")
                    )
                    || v.get("output").is_some_and(|x| !x.is_string())
                    || v.get("error").is_some_and(|x| !x.is_string())
                    || v.get("usage").is_some_and(|usage| {
                        let Some(object) = usage.as_object() else {
                            return true;
                        };
                        object.iter().any(|(key, value)| match key.as_str() {
                            "inputTokens" | "outputTokens" | "totalTokens" => value.as_u64().is_none(),
                            "costUsd" => !value.as_f64().is_some_and(|n| n.is_finite() && n >= 0.0),
                            _ => true,
                        })
                    })
                {
                    failure(
                        "failed",
                        "HTTP adapter returned an invalid relay.adapter/v1 response",
                    )
                } else if v["status"] == "failed"
                    && v.get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .is_empty()
                {
                    failure("failed", "Adapter reported failure without an error")
                } else {
                    let mut out = json!({"status":if ok {v["status"].as_str().unwrap()} else {"failed"},"output":v.get("output").and_then(Value::as_str).unwrap_or("")});
                    if let Some(e) = v.get("error") {
                        out["error"] = e.clone();
                    } else if !ok {
                        out["error"] = json!(format!("HTTP agent returned {code}"));
                    }
                    if let Some(u) = v.get("usage") {
                        out["usage"] = u.clone();
                    }
                    out
                }
            } else {
                failure("failed", "HTTP adapter returned invalid JSON")
            }
        } else {
            let mut out = json!({"status":if ok {"completed"} else {"failed"},"output":text});
            if !ok {
                out["error"] = json!(format!("HTTP agent returned {code}"));
            }
            if truncated {
                out["outputTruncated"] = json!(true);
            }
            out
        };
        let _ = tx.send(result);
    });
    loop {
        if cancel.load(Ordering::Relaxed) {
            return failure("cancelled", "Task cancelled");
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return timed_out();
        }
        match rx.recv_timeout(remaining.min(Duration::from_millis(25))) {
            Ok(v) => return v,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return failure("failed", "HTTP adapter request failed")
            }
            Err(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::{TcpListener, TcpStream},
        sync::{Arc, Mutex},
    };

    fn read_request(stream: &mut TcpStream) -> String {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let (mut buf, mut chunk) = (Vec::new(), [0u8; 4096]);
        let header_end = loop {
            match stream.read(&mut chunk) {
                Ok(0) | Err(_) => break buf.len(),
                Ok(n) => {
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") { break pos + 4; }
                }
            }
        };
        let head = String::from_utf8_lossy(&buf[..header_end]).to_ascii_lowercase();
        let len: usize = head.lines().filter_map(|l| l.strip_prefix("content-length:")).next().and_then(|v| v.trim().parse().ok()).unwrap_or(0);
        while buf.len() < header_end + len {
            match stream.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
        }
        String::from_utf8_lossy(&buf[..(header_end + len).min(buf.len())]).into_owned()
    }

    fn delayed_fixture() -> (u16, Arc<Mutex<Vec<String>>>, mpsc::Sender<()>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let seen = captured.clone();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        std::thread::spawn(move || {
            let mut first = true;
            for conn in listener.incoming() {
                let Ok(mut stream) = conn else { break };
                let raw = read_request(&mut stream);
                seen.lock().unwrap().push(raw);
                if first {
                    first = false;
                    let _ = release_rx.recv();
                }
                let body = r#"{"protocolVersion":"relay.adapter/v1","status":"completed","output":"fixture-ok"}"#;
                let response = format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}", body.len(), body);
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        (port, captured, release_tx)
    }

    fn wait_captured(captured: &Arc<Mutex<Vec<String>>>, count: usize) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while captured.lock().unwrap().len() < count {
            assert!(Instant::now() < deadline, "fixture never received request {count}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn cancelled_caller_returns_fast_but_slot_is_held_until_response() {
        let baseline = in_flight();
        let (port, captured, release) = delayed_fixture();
        let agent = json!({"url": format!("http://127.0.0.1:{port}/agent"), "env": {"FIXTURE_SECRET": "fixture-env-secret-marker-c4"}});
        std::env::set_var("RELAY_HTTP_FIXTURE_SECRET", "fixture-env-secret-marker-c4");
        let task = json!({"id":"t-delayed","sessionId":"s1","input":"delayed-probe-input","timeoutMs":10000});
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel::<Value>();
        let (agent2, task2, cancel2) = (agent.clone(), task.clone(), cancel.clone());
        std::thread::spawn(move || {
            let _ = tx.send(run(&agent2, &task2, &cancel2));
        });
        wait_captured(&captured, 1);
        assert_eq!(in_flight(), baseline + 1);
        cancel.store(true, Ordering::SeqCst);
        let result = rx.recv_timeout(Duration::from_secs(2)).expect("cancel must return without waiting for the delayed response");
        assert_eq!(result["status"], "cancelled");
        assert_eq!(in_flight(), baseline + 1, "capacity slot must be held until the actual HTTP request finishes");
        let raw = captured.lock().unwrap()[0].clone();
        for marker in ["owner-token-marker-c4", "worker-token-marker-c4", "fixture-env-secret-marker-c4", "AGENT_RELAY_WORKER_TOKEN", "AGENT_RELAY_TOKEN"] {
            assert!(!raw.contains(marker), "{marker} leaked into HTTP request: {raw}");
        }
        assert!(raw.contains("delayed-probe-input"), "{raw}");
        std::env::remove_var("RELAY_HTTP_FIXTURE_SECRET");
        let _ = release.send(());
        let deadline = Instant::now() + Duration::from_secs(5);
        while in_flight() != baseline {
            assert!(Instant::now() < deadline, "in-flight slot never released");
            std::thread::sleep(Duration::from_millis(10));
        }
        let second = run(&agent, &json!({"id":"t-second","input":"second-input","timeoutMs":5000}), &AtomicBool::new(false));
        assert_eq!(second["status"], "completed", "{second}");
        assert_eq!(second["output"], "fixture-ok");
    }

    #[test]
    fn rejects_non_loopback() {
        assert_eq!(
            run(
                &json!({"url":"http://localhost/"}),
                &json!({}),
                &AtomicBool::new(false)
            )["status"],
            "failed"
        );
    }
    #[test]
    fn cancelled_before_request() {
        assert_eq!(
            run(&json!({}), &json!({}), &AtomicBool::new(true))["status"],
            "cancelled"
        );
    }
}
