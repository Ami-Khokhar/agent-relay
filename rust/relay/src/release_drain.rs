use serde_json::{json, Value};
use std::{io::Read, path::Path};

const DRAIN: &str = "/v1/admin/update/drain";

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.~-".contains(&b))
}
pub(crate) fn state(v: &Value, transaction: &str, revision: &str) -> Result<bool, String> {
    let q = v["quiesced"].as_bool().ok_or("invalid drain state")?;
    let mut idle = true;
    for key in ["active", "queued", "workflows"] {
        idle &= v[key].as_u64().ok_or("invalid drain counts")? == 0;
    }
    if v["transactionId"] != transaction
        || v["revision"] != revision
        || v["held"] != true
        || q != idle
    {
        return Err("invalid drain state".into());
    }
    Ok(q)
}
pub fn rehearse(
    input: impl Read,
    stage: &Path,
    installation: &Path,
    transaction: Option<String>,
) -> Result<Value, String> {
    let state_dir = crate::release_consent::state_dir()?;
    let staging = crate::release_checkout::private_dir(&state_dir.join("staging"))?;
    let stage = crate::release_checkout::private_dir(stage)?;
    if stage.parent() != Some(staging.as_path()) {
        return Err("stage must be directly inside state/staging".into());
    }
    let (receipt, _) = crate::release_receipt::verify_bound(input, &stage)?;
    let checkout = crate::release_checkout::inspect(installation)?;
    if receipt["sourceRoot"] != checkout["root"] || receipt["sourceCommit"] != checkout["commit"] {
        return Err("stage does not match the current installation and revision".into());
    }
    crate::release_consent::check_consumed(
        &state_dir,
        Path::new(checkout["root"].as_str().ok_or("invalid checkout")?),
        &receipt["identity"],
    )?;
    let transaction =
        transaction.unwrap_or_else(|| format!("drain-{}", uuid::Uuid::new_v4().simple()));
    if !valid_id(&transaction) {
        return Err("invalid transaction ID".into());
    }
    let acquired = acquire(
        &transaction,
        checkout["commit"].as_str().ok_or("invalid checkout")?,
    )?;
    let revision = acquired["revision"].as_str().unwrap();
    let cap = acquired["capability"].as_str().unwrap();
    let params = json!({"transactionId": transaction, "revision": revision, "capability": cap});
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("transactionId", &transaction)
        .append_pair("revision", revision)
        .append_pair("capability", cap)
        .finish();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
    let status = state(&acquired, &transaction, revision).and_then(|_| loop {
        let result = crate::client::owner_request(
            "GET",
            &format!("{DRAIN}?{query}"),
            None,
            deadline
                .saturating_duration_since(std::time::Instant::now())
                .min(std::time::Duration::from_secs(5))
                .max(std::time::Duration::from_millis(1)),
        );
        match result {
            Ok(v) => match state(&v, &transaction, revision) {
                Ok(true) => break Ok(true),
                Ok(false) if std::time::Instant::now() < deadline => {}
                Ok(false) => break Ok(false),
                Err(e) => break Err(e),
            },
            Err(e) if e.transport && std::time::Instant::now() < deadline => {}
            Err(_) => break Err("drain status failed".into()),
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    });
    let released = crate::client::request("DELETE", DRAIN, Some(&params))
        .map_err(|_| "release failed; the hold may remain until relay restart")?;
    if released["released"] != true || released["transactionId"] != transaction {
        return Err("release was not acknowledged; the hold may remain until relay restart".into());
    }
    if !status? {
        return Err("drain was not quiescent; hold was released".into());
    }
    Ok(
        json!({"transactionId": transaction, "revision": revision, "quiesced": true, "released": true}),
    )
}

pub(crate) fn acquire(transaction: &str, expected_revision: &str) -> Result<Value, String> {
    let health = crate::client::request("GET", "/healthz", None)?;
    let revision = health["revision"]
        .as_str()
        .or_else(|| health["revision"]["commit"].as_str())
        .ok_or("relay revision unknown")?;
    if expected_revision != revision {
        return Err("running relay revision does not match the staged source".into());
    }
    let request_id = uuid::Uuid::new_v4().simple().to_string();
    let acquire =
        json!({"transactionId": transaction, "revision": revision, "requestId": request_id});
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    let mut ambiguous = false;
    let acquired = loop {
        match crate::client::owner_request("POST", DRAIN, Some(&acquire), deadline.saturating_duration_since(std::time::Instant::now()).min(std::time::Duration::from_secs(5)).max(std::time::Duration::from_millis(1))) {
            Ok(v) => break v,
            Err(e) if (e.transport || e.code.as_deref() == Some("drain_held")) && std::time::Instant::now() < deadline => { ambiguous |= e.transport; std::thread::sleep(std::time::Duration::from_millis(200)); },
            Err(_) => return Err("acquire failed; if the request reached the relay its hold may remain until relay restart".into()),
        }
    };
    let ownership = (
        acquired["reacquired"].as_bool(),
        acquired["recovered"].as_bool(),
    );
    if ownership != (Some(false), Some(false))
        && !(ambiguous && ownership == (Some(true), Some(true)))
    {
        return Err("acquire did not establish a new hold; existing hold left in place".into());
    }
    acquired["capability"]
        .as_str()
        .filter(|s| {
            s.len() == 64
                && s.bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        })
        .ok_or("acquire returned invalid capability; hold may remain until relay restart")?;
    if acquired["transactionId"] != transaction
        || acquired["revision"] != revision
        || acquired["held"] != true
    {
        return Err(
            "acquire returned invalid ownership; hold may remain until relay restart".into(),
        );
    }
    let mut acquired = acquired;
    acquired["createdHere"] = json!(true);
    Ok(acquired)
}

pub(crate) fn release(transaction: &str, acquired: &Value) -> Result<(), String> {
    let params = json!({"transactionId": transaction, "revision": acquired["revision"], "capability": acquired["capability"]});
    let result = crate::client::request("DELETE", DRAIN, Some(&params))
        .map_err(|_| "release failed; the hold may remain until relay restart")?;
    if result["released"] != true || result["transactionId"] != transaction {
        return Err("release was not acknowledged; the hold may remain until relay restart".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_requires_matching_ownership_and_complete_consistent_counts() {
        let good = json!({"transactionId":"t", "revision":"r", "held":true, "quiesced":true, "active":0, "queued":0, "workflows":0});
        assert_eq!(state(&good, "t", "r"), Ok(true));
        for key in [
            "active",
            "queued",
            "workflows",
            "quiesced",
            "held",
            "revision",
            "transactionId",
        ] {
            let mut malformed = good.clone();
            malformed.as_object_mut().unwrap().remove(key);
            assert!(state(&malformed, "t", "r").is_err(), "{key}");
        }
        let mut inconsistent = good;
        inconsistent["active"] = json!(1);
        assert!(state(&inconsistent, "t", "r").is_err());
    }
}
