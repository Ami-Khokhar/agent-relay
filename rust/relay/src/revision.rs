//! Revision is embedded at build time; runtime never asks Git.
pub(crate) fn commit() -> Option<&'static str> {
    let value = env!("AGENT_RELAY_BUILD_COMMIT");
    if value.len() == 40
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    {
        Some(value)
    } else {
        None
    }
}

pub(crate) fn report() -> serde_json::Value {
    serde_json::json!({"commit": commit(), "version": crate::owner_tools::installed_version().ok()})
}
