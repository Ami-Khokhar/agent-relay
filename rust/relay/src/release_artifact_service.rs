//! Inspect and restart only the installer's native artifact service.
use crate::{service_definition::Artifacts, service_manager::Order};
use serde_json::Value;
use std::{
    io::Read,
    path::Path,
    time::{Duration, Instant},
};

pub(crate) fn inspect(home: &Path, binary: &Path, kind: &str) -> Result<Option<Artifacts>, String> {
    let service = crate::service_definition::installed_artifacts(home, kind)?;
    if service.as_ref().is_some_and(|service| service.program != binary) {
        return Err("the artifact service runs another program".into());
    }
    Ok(service)
}

pub(crate) fn restart(home: &Path, binary: &Path, receipt: &Value) -> Result<(), String> {
    let kind = receipt["kind"].as_str().ok_or("invalid artifact service receipt")?;
    let unchanged = || -> Result<Artifacts, String> {
        inspect(home, binary, kind)?
            .filter(|service| &service.receipt() == receipt)
            .ok_or_else(|| "artifact service definition changed; recovery required".into())
    };
    unchanged()?.job.order(Order::Restart, &mut crate::service_manager::manager(kind))?;
    unchanged().map(|_| ())
}

fn health_url(port: u16) -> String {
    format!("http://127.0.0.1:{port}/healthz")
}

fn check(url: &str, commit: Option<&str>, timeout: Duration) -> Result<(), String> {
    let agent = ureq::AgentBuilder::new()
        .try_proxy_from_env(false)
        .redirects(0)
        .timeout(timeout)
        .max_idle_connections(0)
        .build();
    let response = agent
        .get(url)
        .call()
        .map_err(|_| "artifact health check unavailable")?;
    if response.status() != 200 {
        return Err("artifact health check unavailable".into());
    }
    let mut raw = Vec::new();
    response
        .into_reader()
        .take(8193)
        .read_to_end(&mut raw)
        .map_err(|_| "invalid artifact health response")?;
    if raw.len() > 8192 {
        return Err("invalid artifact health response".into());
    }
    let crate::release_manifest::Strict(value) =
        serde_json::from_slice(&raw).map_err(|_| "invalid artifact health response")?;
    if commit.is_some_and(|c| value["revision"]["commit"].as_str() != Some(c))
        || value["ok"] != true
    {
        return Err("artifact service revision or health differs".into());
    }
    Ok(())
}

pub(crate) fn prior_revision(port: u16) -> Option<String> {
    let agent = ureq::AgentBuilder::new()
        .try_proxy_from_env(false)
        .redirects(0)
        .timeout(Duration::from_secs(1))
        .build();
    let response = agent.get(&health_url(port)).call().ok()?;
    let mut raw = Vec::new();
    response
        .into_reader()
        .take(8193)
        .read_to_end(&mut raw)
        .ok()?;
    if raw.len() > 8192 {
        return None;
    }
    let crate::release_manifest::Strict(value) = serde_json::from_slice(&raw).ok()?;
    if value["ok"] != true {
        return None;
    }
    value["revision"]["commit"]
        .as_str()
        .filter(|s| {
            s.len() == 40
                && s.bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        })
        .map(str::to_owned)
}

pub(crate) fn wait_health(port: u16, commit: Option<&str>, timeout: Duration) -> Result<(), String> {
    if commit.is_some_and(|commit| {
        commit.len() != 40
            || !commit
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    }) {
        return Err("invalid artifact target revision".into());
    }
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("artifact service did not become healthy with the target revision".into());
        }
        if check(
            &health_url(port),
            commit,
            remaining.min(Duration::from_secs(1)),
        )
        .is_ok()
        {
            return Ok(());
        }
        std::thread::sleep(
            deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(50)),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        thread,
    };

    #[test]
    fn health_requires_success_and_the_expected_revision() {
        fn response(body: &str, status: &str, commit: &str) -> bool {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let message = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let server = thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0; 1024];
                let _ = stream.read(&mut request);
                stream.write_all(message.as_bytes()).unwrap();
            });
            let result = check(
                &format!("http://{addr}/healthz"),
                Some(commit),
                Duration::from_secs(2),
            )
            .is_ok();
            server.join().unwrap();
            result
        }
        let commit = "a".repeat(40);
        let good = format!(r#"{{"ok":true,"revision":{{"commit":"{commit}"}}}}"#);
        assert!(response(&good, "200 OK", &commit));
        assert!(!response(&good, "200 OK", &"b".repeat(40)));
        assert!(!response(&good, "302 Found", &commit));
        assert!(!response(r#"{"ok":true,"ok":true}"#, "200 OK", &commit));
    }
}
