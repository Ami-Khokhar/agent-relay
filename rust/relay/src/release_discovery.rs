use regex::Regex;
use serde_json::{json, Value};
use std::{cmp::Ordering, sync::OnceLock};

const MAX_TAG: usize = 256;
const API_URL: &str = "https://api.github.com/repos/Ami-Khokhar/agent-relay/releases?per_page=20";
pub const RELEASES_PAGE_URL: &str = "https://github.com/Ami-Khokhar/agent-relay/releases";
const RELEASE_URL: &str = "https://github.com/Ami-Khokhar/agent-relay/releases/tag/";

fn version_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^v?(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?$").unwrap())
}
fn decimal_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\p{Nd}$").unwrap())
}
fn control_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[\p{Cc}\p{Cf}--[\n\t]]").unwrap())
}

fn decimal(c: char) -> u32 {
    if c.is_ascii_digit() {
        return c as u32 - '0' as u32;
    }
    let mut start = c as u32;
    while start > 0
        && char::from_u32(start - 1).is_some_and(|p| decimal_re().is_match(&p.to_string()))
    {
        start -= 1;
    }
    (c as u32 - start) % 10
}

fn number(s: &str) -> String {
    let digits: String = s
        .chars()
        .map(|c| char::from_digit(decimal(c), 10).unwrap())
        .collect();
    let trimmed = digits.trim_start_matches('0');
    if trimmed.is_empty() {
        "0".into()
    } else {
        trimmed.into()
    }
}

#[derive(Debug, Eq, PartialEq)]
struct Version {
    core: [String; 3],
    pre: Vec<String>,
}
impl Version {
    fn parse(value: &str) -> Result<Self, String> {
        let caps = version_re()
            .captures(value)
            .ok_or("release version is not semantic versioning")?;
        let pre: Vec<String> = caps.get(4).map_or_else(Vec::new, |m| {
            m.as_str().split('.').map(str::to_owned).collect()
        });
        if pre
            .iter()
            .any(|s| s.len() > 1 && s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit()))
        {
            return Err("release version has a leading zero".into());
        }
        Ok(Self {
            core: [number(&caps[1]), number(&caps[2]), number(&caps[3])],
            pre,
        })
    }
}
fn numeric_cmp(a: &str, b: &str) -> Ordering {
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}
impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        for (a, b) in self.core.iter().zip(&other.core) {
            let cmp = numeric_cmp(a, b);
            if cmp != Ordering::Equal {
                return cmp;
            }
        }
        if self.pre.is_empty() || other.pre.is_empty() {
            return self.pre.is_empty().cmp(&other.pre.is_empty());
        }
        for (a, b) in self.pre.iter().zip(&other.pre) {
            let an = a.bytes().all(|c| c.is_ascii_digit());
            let bn = b.bytes().all(|c| c.is_ascii_digit());
            let cmp = match (an, bn) {
                (true, true) => numeric_cmp(&number(a), &number(b)),
                (true, false) => Ordering::Less,
                (false, true) => Ordering::Greater,
                (false, false) => a.cmp(b),
            };
            if cmp != Ordering::Equal {
                return cmp;
            }
        }
        self.pre.len().cmp(&other.pre.len())
    }
}
impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

pub fn read_releases(input: impl std::io::Read) -> Result<Value, String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    input
        .take(512 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read release JSON: {e}"))?;
    if bytes.len() > 512 * 1024 {
        return Err("release metadata exceeded the response size limit".into());
    }
    serde_json::from_slice(&bytes).map_err(|e| format!("invalid release JSON: {e}"))
}

pub fn validate_stable(tag: &str) -> Result<(), String> {
    if tag.chars().count() > MAX_TAG || !Version::parse(tag)?.pre.is_empty() {
        return Err("release tag must be a stable version of at most 256 characters".into());
    }
    Ok(())
}

pub fn validate_installed(installed: &str) -> Result<(), String> {
    Version::parse(installed).map(|_| ())
}

/// Ordering shared with signed-release verification (A2) and the release
/// notice store (B). Reuses `Version` so `1.10.0 > 1.9.0` follows the same
/// semver rules as discovery; no duplicate semver logic.
pub(crate) fn compare_versions(a: &str, b: &str) -> Result<Ordering, String> {
    Ok(Version::parse(a)?.cmp(&Version::parse(b)?))
}

/// Alias used by the notice store.
pub(crate) fn version_cmp(a: &str, b: &str) -> Result<Ordering, String> {
    compare_versions(a, b)
}

/// Major component as its normalized decimal string (e.g. `"1"` for `1.3.0`).
pub(crate) fn major_version(version: &str) -> Result<String, String> {
    Ok(Version::parse(version)?.core[0].clone())
}

/// Numeric major component used by the notice store.
pub(crate) fn version_major(version: &str) -> Result<u64, String> {
    major_version(version)?
        .parse::<u64>()
        .map_err(|_| "release major version is too large".to_string())
}

pub fn fetch_releases() -> Result<Value, String> {
    fetch_from(API_URL)
}

pub(crate) fn transport() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .redirects(0)
        .timeout(std::time::Duration::from_secs(5))
        .build()
}

fn fetch_from(url: &str) -> Result<Value, String> {
    let agent = transport();
    let response = match agent
        .get(url)
        .set("Accept", "application/vnd.github+json")
        .set("User-Agent", "agent-relay-release-check")
        .call()
    {
        Ok(response) => response,
        Err(ureq::Error::Status(code, _)) if (300..400).contains(&code) => {
            return Err("release service redirected; refusing non-canonical metadata".into());
        }
        Err(ureq::Error::Status(code, _)) => {
            return Err(format!(
                "release service unavailable (HTTP {code}); try again later"
            ));
        }
        Err(ureq::Error::Transport(e)) => {
            // Not `e` itself: its text starts with the URL, which may hold credentials.
            let cause = std::error::Error::source(&e).map_or_else(String::new, |s| format!(": {s}"));
            return Err(format!(
                "release service unavailable ({}{cause}); check connectivity and try again",
                e.kind()
            ));
        }
    };
    if (300..400).contains(&response.status()) {
        return Err("release service redirected; refusing non-canonical metadata".into());
    }
    let releases = read_releases(response.into_reader()).map_err(|error| {
        if error.starts_with("invalid release JSON") {
            "release service returned invalid JSON".to_string()
        } else if error.starts_with("cannot read release JSON") {
            "release service returned an incomplete response; try again later".to_string()
        } else {
            error
        }
    })?;
    if !releases.is_array() {
        return Err("release service returned an invalid release list".into());
    }
    Ok(releases)
}

pub fn discover(
    installed: &str,
    include_prereleases: bool,
    releases: &Value,
) -> Result<Value, String> {
    let installed = Version::parse(installed)?;
    let releases = releases
        .as_array()
        .ok_or("release input must be a JSON array")?;
    let mut best: Option<(Version, Value)> = None;
    for release in releases {
        let (Some(false), Some(prerelease), Some(tag)) = (
            release.get("draft").and_then(Value::as_bool),
            release.get("prerelease").and_then(Value::as_bool),
            release.get("tag_name").and_then(Value::as_str),
        ) else {
            continue;
        };
        if tag.chars().count() > MAX_TAG {
            continue;
        }
        let Ok(version) = Version::parse(tag) else {
            continue;
        };
        if (!include_prereleases && (prerelease || !version.pre.is_empty()))
            || release.get("html_url").and_then(Value::as_str)
                != Some(&format!("{RELEASE_URL}{tag}"))
            || version <= installed
            || best.as_ref().is_some_and(|(v, _)| version <= *v)
        {
            continue;
        }
        let body = release.get("body").and_then(Value::as_str).unwrap_or("");
        let notes = control_re().replace_all(body, "");
        let truncated = notes.chars().count() > 2000;
        let notes: String = notes.chars().take(2000).collect();
        best = Some((
            version,
            json!({"version": tag, "url": format!("{RELEASE_URL}{tag}"), "notes": notes, "notesTruncated": truncated}),
        ));
    }
    Ok(best.map_or(Value::Null, |(_, offer)| offer))
}

/// For test servers: take the whole request before replying, because closing a connection
/// with unread data resets it under the reply.
#[cfg(test)]
pub(crate) fn read_request(stream: &mut impl std::io::Read) -> String {
    let mut request = [0; 4096];
    let mut n = 0;
    while !request[..n].ends_with(b"\r\n\r\n") {
        let read = stream.read(&mut request[n..]).unwrap();
        assert!(read > 0, "request ended before its headers did");
        n += read;
    }
    String::from_utf8_lossy(&request[..n]).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn release(tag: &str, notes: &str) -> Value {
        json!({"tag_name": tag, "draft": false, "prerelease": false, "html_url": format!("{RELEASE_URL}{tag}"), "body": notes})
    }
    fn serve(response: Vec<u8>) -> (String, std::thread::JoinHandle<String>) {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "http://{}/releases?per_page=20",
            listener.local_addr().unwrap()
        );
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let request = read_request(&mut stream);
            stream.write_all(&response).unwrap();
            request
        });
        (url, handle)
    }
    fn response(status: &str, body: &[u8]) -> Vec<u8> {
        let mut response = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        response.extend_from_slice(body);
        response
    }
    #[test]
    fn fetches_metadata_with_expected_headers_and_selects_offer() {
        let body = json!([release("1.2.0", "hello"), release("1.3.0-rc.1", "preview")]).to_string();
        let (url, server) = serve(response("200 OK", body.as_bytes()));
        let data = fetch_from(&url).unwrap();
        assert_eq!(discover("1.0.0", false, &data).unwrap()["version"], "1.2.0");
        assert_eq!(
            discover("1.0.0", true, &data).unwrap()["version"],
            "1.3.0-rc.1"
        );
        let request = server.join().unwrap().to_ascii_lowercase();
        assert!(request.starts_with("get /releases?per_page=20 "));
        assert!(request.contains("accept: application/vnd.github+json"));
        assert!(request.contains("user-agent: agent-relay-release-check"));
        assert!(!request.contains("authorization:"));
    }
    #[test]
    fn rejects_redirects_status_bad_json_and_oversized_responses() {
        for (status, body, error) in [
            ("302 Found", b"[]".to_vec(), "redirected"),
            ("403 Forbidden", b"[]".to_vec(), "HTTP 403"),
            ("200 OK", b"{".to_vec(), "invalid JSON"),
            ("200 OK", b"{}".to_vec(), "invalid release list"),
            ("200 OK", vec![b' '; 512 * 1024 + 1], "size limit"),
        ] {
            let (url, server) = serve(response(status, &body));
            assert!(fetch_from(&url).unwrap_err().contains(error));
            server.join().unwrap();
        }
    }
    #[test]
    fn transport_failure_names_its_cause_without_the_url() {
        // Port 1 has no listener. A port picked and freed here can go to a test running beside
        // this one, which then answers and resets the connection.
        let error = fetch_from("http://owner:hunter2@127.0.0.1:1/releases").unwrap_err();
        assert!(error.contains("Connection refused"), "{error}");
        assert!(!error.contains("hunter2") && !error.contains("/releases"), "{error}");
    }
    #[test]
    fn ordering_and_opt_in() {
        let releases = json!([
            release("1.0.0-rc.2", ""),
            release("1.0.0-rc.10", ""),
            release("1.0.0", "")
        ]);
        assert_eq!(
            discover("0.9.0", false, &releases).unwrap()["version"],
            "1.0.0"
        );
        assert_eq!(
            discover("1.0.0-rc.2", true, &json!([release("1.0.0-rc.10", "")])).unwrap()["version"],
            "1.0.0-rc.10"
        );
        assert!(discover("1.0.0", true, &releases).unwrap().is_null());
        assert!(discover("01.0.0", false, &releases).is_err());
    }
    #[test]
    fn input_size_boundary() {
        let mut input = b"[]".to_vec();
        input.resize(512 * 1024, b' ');
        assert_eq!(read_releases(input.as_slice()).unwrap(), json!([]));
        input.push(b' ');
        assert!(read_releases(input.as_slice()).is_err());
    }
    #[test]
    fn filters_and_bounds_notes() {
        let notes = format!("a\u{200b}\u{1b}\n\t{}", "x".repeat(1997));
        let mut invalid = release("9.0.0", "");
        invalid["html_url"] = json!("https://example.com");
        let offer = discover("1.0.0", false, &json!([null, release("not-semver", ""), invalid, release("1.1.0", &notes)])).unwrap();
        assert_eq!(offer["version"], "1.1.0");
        assert_eq!(offer["notes"], format!("a\n\t{}", "x".repeat(1997)));
        assert_eq!(offer["notesTruncated"], false);
        let over = format!("{notes}x");
        let offer = discover("1.0.0", false, &json!([release("1.1.0", &over)])).unwrap();
        assert_eq!(offer["notes"].as_str().unwrap().chars().count(), 2000);
        assert_eq!(offer["notesTruncated"], true);
    }
}
