//! Unauthenticated loopback readiness comparison; no update or service mutation.
use serde_json::{json, Value};
use std::{io::Read, time::Duration};

fn valid(commit: &str) -> bool {
    commit.len() == 40
        && commit
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn compare(commit: &str, base: &url::Url) -> Result<Value, String> {
    if !valid(commit) {
        return Err("local build revision is unavailable or unverified".into());
    }
    let url = base.join("/healthz").map_err(|_| "invalid relay URL")?;
    let agent = ureq::AgentBuilder::new()
        .try_proxy_from_env(false)
        .redirects(0)
        .timeout(Duration::from_secs(5))
        .max_idle_connections(0)
        .build();
    let response = agent
        .get(url.as_str())
        .call()
        .map_err(|_| "native health check unavailable")?;
    if response.status() != 200 {
        return Err("native health check unavailable".into());
    }
    let mut bytes = Vec::new();
    response
        .into_reader()
        .take(8193)
        .read_to_end(&mut bytes)
        .map_err(|_| "invalid native health response")?;
    if bytes.len() > 8192 {
        return Err("invalid native health response".into());
    }
    let health = serde_json::from_slice::<crate::release_manifest::Strict>(&bytes)
        .map_err(|_| "invalid or unknown native health revision")?
        .0;
    let reported = health
        .get("revision")
        .and_then(|v| v.get("commit"))
        .and_then(Value::as_str)
        .filter(|s| valid(s))
        .ok_or("invalid or unknown native health revision")?;
    // Accept the legacy shape and the current shape, which adds this
    // build's data schema and limits. Any other field, or a schema that is not
    // this build's, is an unknown health revision.
    let legacy = json!({"ok":true,"revision":{"commit":reported}});
    let current = json!({"ok":true,"revision":{"commit":reported},"schema":crate::release_schema::CURRENT_DATA_SCHEMA});
    let mut shape = health.clone();
    if shape["limits"].is_object() {
        shape.as_object_mut().map(|o| o.remove("limits"));
    }
    if shape != legacy && shape != current {
        return Err("invalid or unknown native health revision".into());
    }
    if reported != commit {
        return Err("running native revision does not match this binary".into());
    }
    Ok(json!({"ready":true,"commit":commit}))
}
pub(crate) fn check() -> Result<Value, String> {
    let commit =
        crate::revision::commit().ok_or("local build revision is unavailable or unverified")?;
    if crate::client::env_first(&["AGENT_RELAY_URL", "A2A_RELAY_URL"]).is_none()
        && crate::client::env_first(&["AGENT_RELAY_HOST", "A2A_RELAY_HOST"]).as_deref()
            == Some("0.0.0.0")
    {
        return Err("relay URL must be a loopback HTTP origin".into());
    }
    compare(commit, &crate::client::base_url()?)
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        thread,
    };
    fn probe(status: &str, body: &str, local: &str) -> (Result<Value, String>, String) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = url::Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let worker = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0; 4096];
            let n = s.read(&mut buf).unwrap();
            s.write_all(response.as_bytes()).unwrap();
            String::from_utf8_lossy(&buf[..n]).into_owned()
        });
        let result = compare(local, &url);
        (result, worker.join().unwrap())
    }
    #[test]
    fn matching_health_has_no_credentials_or_redirects() {
        let id = "a".repeat(40);
        let (result, headers) = probe(
            "200 OK",
            &format!(r#"{{"ok":true,"revision":{{"commit":"{id}"}}}}"#),
            &id,
        );
        assert_eq!(result.unwrap()["commit"], id);
        let (with_schema, _) = probe(
            "200 OK",
            &format!(r#"{{"ok":true,"revision":{{"commit":"{id}"}},"schema":{}}}"#, crate::release_schema::CURRENT_DATA_SCHEMA),
            &id,
        );
        assert_eq!(with_schema.unwrap()["commit"], id);
        let (with_limits, _) = probe(
            "200 OK",
            &format!(r#"{{"ok":true,"revision":{{"commit":"{id}"}},"schema":{},"limits":{{"maxWaitMs":1}}}}"#, crate::release_schema::CURRENT_DATA_SCHEMA),
            &id,
        );
        assert_eq!(with_limits.unwrap()["commit"], id);
        assert!(!headers.to_ascii_lowercase().contains("authorization:"));
        assert!(headers.starts_with("GET /healthz "));
        assert!(probe(
            "302 Found",
            &format!(r#"{{"ok":true,"revision":{{"commit":"{id}"}}}}"#),
            &id
        )
        .0
        .is_err());
    }
    #[test]
    fn refuses_mismatch_unknown_wrong_shape_and_duplicates() {
        let id = "a".repeat(40);
        for body in [
            format!(
                r#"{{"ok":true,"revision":{{"commit":"{}"}}}}"#,
                "b".repeat(40)
            ),
            r#"{"ok":true,"revision":{"commit":null}}"#.into(),
            r#"{"revision":{"commit":"a"}}"#.into(),
            format!(r#"{{"ok":true,"ok":true,"revision":{{"commit":"{id}"}}}}"#),
            format!(r#"{{"ok":true,"revision":{{"commit":"{id}"}},"schema":99}}"#),
            format!(r#"{{"ok":true,"revision":{{"commit":"{id}"}},"schema":"{}"}}"#, crate::release_schema::CURRENT_DATA_SCHEMA),
            format!(r#"{{"ok":true,"revision":{{"commit":"{id}"}},"extra":true}}"#),
            format!(r#"{{"ok":true,"revision":{{"commit":"{id}"}},"limits":{{}},"extra":true}}"#),
        ] {
            assert!(probe("200 OK", &body, &id).0.is_err());
        }
        assert!(!valid(""));
    }
}
