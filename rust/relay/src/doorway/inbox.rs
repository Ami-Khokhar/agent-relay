//! Single-use imported job authorization via the private loopback inbox.
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    fs::File,
    io::Read,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

struct Grant {
    authorized: bool,
    binding: Option<String>,
    valid_until: Option<i64>,
}
impl<'de> Deserialize<'de> for Grant {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Grant;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an inbox grant")
            }
            fn visit_map<M: serde::de::MapAccess<'de>>(self, mut m: M) -> Result<Grant, M::Error> {
                use serde::de::Error;
                let mut authorized = None;
                let mut binding = None;
                let mut valid_until = None;
                while let Some(key) = m.next_key::<String>()? {
                    match key.as_str() {
                        "authorized" if authorized.is_none() => {
                            authorized = Some(m.next_value::<bool>()?)
                        }
                        "binding" if binding.is_none() => binding = Some(m.next_value::<String>()?),
                        "validUntil" if valid_until.is_none() => {
                            valid_until = Some(m.next_value::<i64>()?)
                        }
                        _ => return Err(M::Error::custom("duplicate or unexpected field")),
                    }
                }
                Ok(Grant {
                    authorized: authorized.ok_or_else(|| M::Error::custom("missing authorized"))?,
                    binding,
                    valid_until,
                })
            }
        }
        d.deserialize_map(V)
    }
}

pub(crate) fn authorize(root: &Path, port: u16, job: &Value, request_id: &str) -> Result<bool, ()> {
    let mut salt = [0u8; 32];
    File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut salt))
        .map_err(|_| ())?;
    let salt = salt.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let binding =
        crate::doorway::read::fingerprint(&json!([job["approvalDigest"], salt])).map_err(|_| ())?;
    let body = json!({"operation":"authorize", "jobId":job["job"], "connectorId":job["connectorId"], "profile":job["profile"], "requestId":request_id, "expires":job["expires"], "binding":binding});
    let bytes = call(root, port, &body)?;
    let grant: Grant = serde_json::from_slice(&bytes).map_err(|_| ())?;
    if !grant.authorized && grant.binding.is_none() && grant.valid_until.is_none() {
        // Reject explicitly present null fields too.
        let raw: Value = serde_json::from_slice(&bytes).map_err(|_| ())?;
        return if raw.as_object().is_some_and(|o| o.len() == 1) {
            Ok(false)
        } else {
            Err(())
        };
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| ())?
        .as_secs() as i64;
    let expiry = job["expires"].as_i64().ok_or(())?;
    if grant.authorized
        && grant.binding.as_deref() == Some(&binding)
        && grant
            .valid_until
            .is_some_and(|v| now < v && v <= expiry.min(now + 5))
    {
        Ok(true)
    } else {
        Err(())
    }
}

pub(crate) fn call(root: &Path, port: u16, body: &Value) -> Result<Vec<u8>, ()> {
    let key = runner_key(root)?;
    let agent = ureq::AgentBuilder::new()
        .try_proxy_from_env(false)
        .redirects(0)
        .timeout(Duration::from_secs(4))
        .max_idle_connections(0)
        .build();
    let response = agent
        .post(&format!("http://127.0.0.1:{port}/runner/v1"))
        .set("Authorization", &format!("Bearer {key}"))
        .set("Content-Type", "application/json")
        .send_json(body)
        .map_err(|_| ())?;
    let lengths = response.all("Content-Length");
    if response.status() != 200
        || response.all("Content-Type") != ["application/json"]
        || !response.all("Transfer-Encoding").is_empty()
        || lengths.len() != 1
        || lengths[0].is_empty()
        || lengths[0].len() > 4
        || !lengths[0].bytes().all(|b| b.is_ascii_digit())
    {
        return Err(());
    }
    let len: usize = lengths[0].parse().map_err(|_| ())?;
    if len == 0 || len > 8192 {
        return Err(());
    }
    let mut bytes = Vec::new();
    response
        .into_reader()
        .take((len + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| ())?;
    if bytes.len() != len {
        return Err(());
    }
    Ok(bytes)
}

pub(crate) fn runner_key(root: &Path) -> Result<String, ()> {
    let key = crate::doorway::read::private_file(&root.join("runner.key"), 128).map_err(|_| ())?;
    let key = std::str::from_utf8(&key).map_err(|_| ())?.trim();
    let suffix = key.strip_prefix("runner_").ok_or(())?;
    if suffix.len() != 43
        || !suffix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
    {
        return Err(());
    }
    Ok(key.to_owned())
}

#[cfg(test)]
mod tests {
    use super::Grant;

    #[test]
    fn grant_rejects_duplicates_extra_fields_and_invalid_types() {
        for body in [
            r#"{"authorized":false,"authorized":false}"#,
            r#"{"authorized":false,"binding":null}"#,
            r#"{"authorized":true,"binding":"x","validUntil":true}"#,
            r#"{"authorized":false,"other":1}"#,
        ] {
            assert!(serde_json::from_str::<Grant>(body).is_err());
        }
        assert!(serde_json::from_str::<Grant>(r#"{"authorized":false}"#).is_ok());
    }
}
