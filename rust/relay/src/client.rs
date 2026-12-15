use std::io::Read;
use std::time::Duration;
use url::Url;

fn env_first(names: &[&str]) -> Option<String> {
    names
        .iter()
        .filter_map(|n| std::env::var(n).ok())
        .find(|v| !v.is_empty())
}

fn token() -> Result<String, String> {
    if let Some(v) = env_first(&["AGENT_RELAY_TOKEN", "A2A_RELAY_TOKEN"]) {
        if !v.trim().is_empty() {
            return Ok(v.trim().to_owned());
        }
    }
    let path = env_first(&["AGENT_RELAY_TOKEN_FILE", "A2A_RELAY_TOKEN_FILE"])
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(|h| std::path::PathBuf::from(h).join(".config/agent-relay/token"))
        })
        .ok_or("relay token unavailable")?;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .map_err(|_| "relay token unavailable")?;
    let m = f.metadata().map_err(|_| "relay token unavailable")?;
    if !m.is_file()
        || m.uid() != unsafe { libc::geteuid() }
        || m.mode() & 0o077 != 0
        || m.len() > 8192
    {
        return Err("unsafe relay token file".into());
    }
    let mut s = String::new();
    f.read_to_string(&mut s)
        .map_err(|_| "relay token unavailable")?;
    let s = s.trim();
    if s.is_empty() {
        return Err("relay token unavailable".into());
    }
    Ok(s.to_owned())
}

fn base_url() -> Result<Url, String> {
    let raw = env_first(&["AGENT_RELAY_URL", "A2A_RELAY_URL"]).unwrap_or_else(|| {
        let host = env_first(&["AGENT_RELAY_HOST", "A2A_RELAY_HOST"])
            .unwrap_or_else(|| "127.0.0.1".into());
        let host = if host == "0.0.0.0" {
            "127.0.0.1"
        } else {
            &host
        };
        let port =
            env_first(&["AGENT_RELAY_PORT", "A2A_RELAY_PORT"]).unwrap_or_else(|| "43124".into());
        format!("http://{host}:{port}")
    });
    validate_base_url(&raw)
}

fn validate_base_url(raw: &str) -> Result<Url, String> {
    let u = Url::parse(raw).map_err(|_| "invalid relay URL")?;
    let loopback = match u.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        _ => false,
    };
    if u.scheme() != "http"
        || !loopback
        || !u.username().is_empty()
        || u.password().is_some()
        || u.query().is_some()
        || u.fragment().is_some()
        || u.path() != "/"
    {
        return Err("relay URL must be a loopback HTTP origin".into());
    }
    Ok(u)
}

pub fn request(
    method: &str,
    path: &str,
    body: Option<&serde_json::Value>,
) -> Result<serde_json::Value, String> {
    if [
        "AGENT_RELAY_WORKER_TOKEN",
        "AGENT_RELAY_TEAM_TOKEN",
        "AGENT_RELAY_PARENT_TASK_ID",
    ]
    .iter()
    .any(|n| std::env::var_os(n).is_some())
    {
        return Err("owner API unavailable in worker or team context".into());
    }
    if !path.starts_with('/')
        || path.starts_with("//")
        || path.contains('#')
        || path.contains('\\')
        || path.chars().any(char::is_control)
    {
        return Err("invalid relay path".into());
    }
    let base = base_url()?;
    let url = base.join(path).map_err(|_| "invalid relay path")?;
    if url.origin() != base.origin() {
        return Err("invalid relay path".into());
    }
    let credential = token()?;
    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .try_proxy_from_env(false)
        .timeout(Duration::from_secs(10))
        .build();
    let req = agent
        .request(method, url.as_str())
        .set("Authorization", &format!("Bearer {credential}"));
    let response = match body {
        Some(v) => req.send_json(v),
        None => req.call(),
    };
    let response = match response {
        Ok(r) => r,
        Err(ureq::Error::Status(code, _)) => return Err(format!("relay returned HTTP {code}")),
        Err(_) => return Err("relay request failed".into()),
    };
    let mut data = Vec::new();
    response
        .into_reader()
        .take(8 * 1024 * 1024 + 1)
        .read_to_end(&mut data)
        .map_err(|_| "failed to read relay response")?;
    if data.len() > 8 * 1024 * 1024 {
        return Err("relay response too large".into());
    }
    serde_json::from_slice(&data).map_err(|_| "invalid relay JSON response".into())
}

#[cfg(test)]
mod tests {
    use super::validate_base_url;

    #[test]
    fn accepts_only_loopback_http_origins() {
        for value in [
            "http://127.0.0.1:43124",
            "http://127.1.2.3",
            "http://[::1]:43124",
        ] {
            assert!(validate_base_url(value).is_ok(), "{value}");
        }
        for value in [
            "http://localhost",
            "http://example.com",
            "https://127.0.0.1",
            "http://127.0.0.1@evil.example",
            "http://127.0.0.1/path",
            "http://127.0.0.1/?x=1",
            "http://127.0.0.1/#x",
        ] {
            assert!(validate_base_url(value).is_err(), "{value}");
        }
    }
}
