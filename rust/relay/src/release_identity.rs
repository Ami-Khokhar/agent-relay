use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::Read;

const BASE: &str = "https://api.github.com/repos/Ami-Khokhar/agent-relay";
const REPO: &str = "Ami-Khokhar/agent-relay";
const LIMIT: usize = 512 * 1024;

fn download_url(location: &str) -> bool {
    let Ok(url) = url::Url::parse(location) else {
        return false;
    };
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && matches!(
            url.host_str(),
            Some("objects.githubusercontent.com" | "release-assets.githubusercontent.com")
        )
}

/// One GET under the release address rules: no credentials, and only an asset
/// request may follow one redirect, to a GitHub asset host.
pub(crate) fn open(agent: &ureq::Agent, url: &str, asset: bool) -> Result<ureq::Response, String> {
    let mut current = url.to_string();
    let mut redirect = asset;
    loop {
        let response = match agent
            .get(&current)
            .set(
                "Accept",
                if asset {
                    "application/octet-stream"
                } else {
                    "application/vnd.github+json"
                },
            )
            .set("User-Agent", "agent-relay-release-update")
            .call()
        {
            Ok(r) => r,
            Err(ureq::Error::Status(code, r)) if (300..400).contains(&code) => r,
            Err(ureq::Error::Status(code, _)) => {
                return Err(format!("release service unavailable (HTTP {code})"))
            }
            Err(_) => {
                return Err("release service unavailable; check connectivity and try again".into())
            }
        };
        if (300..400).contains(&response.status()) {
            let target = response.header("Location").unwrap_or("");
            if !redirect || !download_url(target) {
                return Err("release service redirected to a non-canonical URL".into());
            }
            current = target.to_owned();
            redirect = false;
            continue;
        }
        return Ok(response);
    }
}
pub(crate) fn fetch(url: &str, asset: bool) -> Result<Vec<u8>, String> {
    let response = open(&crate::release_discovery::transport(), url, asset)?;
    let mut bytes = Vec::new();
    response
        .into_reader()
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read release response: {e}"))?;
    if bytes.len() > LIMIT {
        return Err("release response exceeded the size limit".into());
    }
    Ok(bytes)
}
/// `fetch`, answered from the controlled feed in debug builds.
pub(crate) fn lookup(url: &str, asset: bool) -> Result<Vec<u8>, String> {
    #[cfg(debug_assertions)]
    if let Some(bytes) = crate::release_notices::controlled_lookup(url)? {
        return Ok(bytes);
    }
    fetch(url, asset)
}
fn object(raw: &[u8]) -> Result<Value, String> {
    let crate::release_manifest::Strict(value) =
        serde_json::from_slice(raw).map_err(|e| format!("invalid release JSON: {e}"))?;
    if !value.is_object() {
        return Err("release JSON must be an object".into());
    }
    Ok(value)
}
fn sha(v: &Value) -> Result<&str, String> {
    let s = v.as_str().ok_or("invalid git object id")?;
    if s.len() != 40
        || !s
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    {
        return Err("invalid git object id".into());
    }
    Ok(s)
}
fn positive(v: &Value) -> Result<u64, String> {
    v.as_u64()
        .filter(|n| *n > 0)
        .ok_or_else(|| "invalid release or asset id".into())
}
fn stamp(v: &Value) -> Result<&str, String> {
    v.as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing identity timestamp".into())
}

fn resolve<F: FnMut(&str, bool) -> Result<Vec<u8>, String>>(
    tag: &str,
    mut get: F,
) -> Result<(Value, Vec<u8>), String> {
    crate::release_discovery::validate_stable(tag)?;
    // Encode even valid semantic versions before placing them in a path segment.
    let encoded: String = url::form_urlencoded::byte_serialize(tag.as_bytes()).collect();
    let release = object(&get(&format!("{BASE}/releases/tags/{encoded}"), false)?)?;
    if release["tag_name"] != tag
        || release["draft"] != false
        || release["prerelease"] != false
        || release["html_url"] != format!("https://github.com/{REPO}/releases/tag/{tag}")
    {
        return Err("release is not the requested stable published release".into());
    }
    let asset = release["assets"]
        .as_array()
        .and_then(|a| a.iter().find(|v| v["name"] == "agent-relay-manifest.json"))
        .ok_or("release has no manifest asset")?;
    let asset_id = positive(&asset["id"])?;
    let ref_data = object(&get(&format!("{BASE}/git/ref/tags/{encoded}"), false)?)?;
    let obj = &ref_data["object"];
    let id = sha(&obj["sha"])?;
    let commit = match obj["type"].as_str() {
        Some("commit") => id.to_owned(),
        Some("tag") => {
            let peeled = object(&get(&format!("{BASE}/git/tags/{id}"), false)?)?;
            if peeled["object"]["type"] != "commit" {
                return Err("annotated tag does not point at a commit".into());
            }
            sha(&peeled["object"]["sha"])?.to_owned()
        }
        _ => return Err("tag is not a lightweight or annotated tag".into()),
    };
    let raw = get(&format!("{BASE}/releases/assets/{asset_id}"), true)?;
    if raw.len() > LIMIT {
        return Err("release manifest exceeds size limit".into());
    }
    crate::release_manifest::validate(raw.as_slice(), tag, &commit)?;
    Ok((
        json!({"repository": REPO, "releaseId": positive(&release["id"])?, "tag": tag, "commit": commit, "assetId": asset_id, "manifestDigest": format!("{:x}", Sha256::digest(&raw)), "publishedAt": stamp(&release["published_at"])?, "assetUpdatedAt": stamp(&asset["updated_at"])?}),
        raw,
    ))
}
/// Download one release asset by its GitHub asset id (used for the signed
/// release-metadata envelope asset; never a package artifact).
pub(crate) fn fetch_asset(id: u64) -> Result<Vec<u8>, String> {
    if id == 0 {
        return Err("invalid release asset id".into());
    }
    fetch(&asset_url(id), true)
}
pub(crate) fn asset_url(id: u64) -> String {
    format!("{BASE}/releases/assets/{id}")
}

pub fn inspect(tag: &str) -> Result<Value, String> {
    Ok(resolve(tag, fetch)?.0)
}
pub(crate) fn resolve_release(tag: &str) -> Result<(Value, Vec<u8>), String> {
    resolve(tag, fetch)
}
pub(crate) fn resolve_release_with<F: FnMut(&str, bool) -> Result<Vec<u8>, String>>(
    tag: &str,
    get: F,
) -> Result<(Value, Vec<u8>), String> {
    resolve(tag, get)
}

#[path = "release_binding.rs"]
pub(crate) mod binding;

#[cfg(test)]
mod tests {
    use super::*;
    const COMMIT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const TAG_OBJECT: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    fn fixture(path: &str, _: bool) -> Result<Vec<u8>, String> {
        let v = if path.contains("releases/tags/") {
            json!({"tag_name":"1.2.3", "draft":false, "prerelease":false, "html_url":"https://github.com/Ami-Khokhar/agent-relay/releases/tag/1.2.3", "id":1, "published_at":"now", "assets":[{"name":"agent-relay-manifest.json", "id":2, "updated_at":"now"}]})
        } else if path.contains("git/ref/") {
            json!({"object":{"type":"commit", "sha":COMMIT}})
        } else {
            json!({"schema":"agent-relay.update/v1", "repository":REPO, "version":"1.2.3", "tag":"1.2.3", "commit":COMMIT, "files":[{"path":"a", "mode":"100644", "sha256":"b".repeat(64)}]})
        };
        Ok(v.to_string().into_bytes())
    }
    #[test]
    fn resolves_lightweight_and_annotated_tags() {
        assert_eq!(resolve("1.2.3", fixture).unwrap().0["commit"], COMMIT);
        let result = resolve("1.2.3", |path, asset| {
            if path.contains("git/ref/") {
                Ok(json!({"object":{"type":"tag", "sha":TAG_OBJECT}})
                    .to_string()
                    .into_bytes())
            } else if path.contains("git/tags/") {
                assert!(path.ends_with(TAG_OBJECT));
                Ok(json!({"object":{"type":"commit", "sha":COMMIT}})
                    .to_string()
                    .into_bytes())
            } else {
                fixture(path, asset)
            }
        })
        .unwrap();
        assert_eq!(result.0["assetId"], 2);
        assert_eq!(result.0["commit"], COMMIT);
    }
    #[test]
    fn refuses_invalid_inputs_and_metadata() {
        assert!(resolve("1.2.3-rc.1", fixture).is_err());
        for body in [r#"{"draft":false,"draft":false}"#, "[]", "{}"] {
            assert!(resolve("1.2.3", |_, _| Ok(body.as_bytes().to_vec())).is_err());
        }
        assert!(resolve("1.2.3", |path, asset| {
            if path.contains("git/ref/") || path.contains("git/tags/") {
                Ok(json!({"object":{"type":"tag", "sha":COMMIT}})
                    .to_string()
                    .into_bytes())
            } else {
                fixture(path, asset)
            }
        })
        .is_err());
        assert!(resolve("1.2.3", |path, asset| if asset {
            Ok(vec![b' '; LIMIT + 1])
        } else {
            fixture(path, asset)
        })
        .is_err());
    }
    #[test]
    fn transport_refuses_redirects_and_oversized_bodies() {
        use std::io::{Read, Write};
        for (asset, response) in [
            (false, "HTTP/1.1 302 Found\r\nLocation: https://objects.githubusercontent.com/x\r\nContent-Length: 0\r\n\r\n".to_string()),
            (true, "HTTP/1.1 302 Found\r\nLocation: https://evil.example/x\r\nContent-Length: 0\r\n\r\n".to_string()),
            (false, format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}", LIMIT + 1, " ".repeat(LIMIT + 1))),
        ] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let thread = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0; 4096];
                assert!(stream.read(&mut request).unwrap() > 0);
                let _ = stream.write_all(response.as_bytes());
            });
            assert!(fetch(&url, asset).is_err());
            thread.join().unwrap();
        }
    }
    #[test]
    fn restricts_asset_redirect_targets() {
        assert!(download_url(
            "https://objects.githubusercontent.com/path?token=x"
        ));
        assert!(download_url(
            "https://release-assets.githubusercontent.com/path"
        ));
        for url in [
            "http://objects.githubusercontent.com/x",
            "https://evil.com/x",
            "https://user@objects.githubusercontent.com/x",
            "https://objects.githubusercontent.com:444/x",
            "https://objects.githubusercontent.com.evil.com/x",
        ] {
            assert!(!download_url(url));
        }
    }
}
