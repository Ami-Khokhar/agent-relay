//! `prepare_feedback`, mirrored from `src/feedback.py`: a bounded issue draft for a person to
//! review and submit. It reads nothing and sends nothing.
use regex::Regex;
use serde_json::{json, Map, Value};
use std::sync::LazyLock;

const FORM: &str = "https://github.com/Ami-Khokhar/agent-relay/issues/new";
const LIMIT: usize = 250;
const VERSION_LIMIT: usize = 80;

static SECRET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)(?:\b(?:AKIA|ASIA)[A-Z0-9]{16}\b|",
        r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----|",
        r"\b[a-z][a-z0-9+.-]*://[^/@\s]+@|",
        r"\b[A-Z0-9_-]*(?:SECRET|TOKEN|PASSWORD|PASSWD|CREDENTIAL|",
        r"API[_-]?KEY|ACCESS[_-]?KEY|PRIVATE[_-]?KEY|AUTH[_-]?KEY)",
        r"[A-Z0-9_-]*\b\s*[:=]\s*[^,;\s]+|",
        r"gh[pousr]_[A-Za-z0-9_]{20,}|github_pat_[A-Za-z0-9_]{20,}|",
        r"sk-[A-Za-z0-9_-]{20,}|",
        r"xox[baprs]-[A-Za-z0-9-]{10,})"
    ))
    .unwrap()
});
static BEARER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)Bearer\s+").unwrap());
static CONTROL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\p{Cc}\p{Cf}]").unwrap());
static VERSION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:unknown|[0-9a-fA-F]{7,40}|v?(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)(?:-[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?)$").unwrap()
});

/// A Bearer value of 16 or more characters, or of 6 or more with a digit in it. The regex
/// crate has no lookahead, so this half of Python's pattern is read by hand.
fn has_bearer(text: &str) -> bool {
    BEARER.find_iter(text).any(|scheme| {
        let value: Vec<char> = text[scheme.end()..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || "._~+/=-".contains(*c))
            .collect();
        value.len() >= 16 || (value.len() >= 6 && value.iter().any(char::is_ascii_digit))
    })
}

fn field<'a>(value: &'a str, name: &str, limit: usize) -> Result<&'a str, String> {
    // Python's strip() also takes the four ASCII separators.
    let stripped =
        value.trim_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c));
    if value.chars().count() > limit || stripped.is_empty() {
        return Err(format!(
            "invalid {name}: provide text up to {limit} characters"
        ));
    }
    Ok(stripped)
}

fn free_text<'a>(value: &'a str, name: &str, limit: usize) -> Result<&'a str, String> {
    let value = field(value, name, limit)?;
    if CONTROL.is_match(value) {
        return Err(format!(
            "unsupported control or bidirectional character in {name}"
        ));
    }
    if SECRET.is_match(value) || has_bearer(value) {
        return Err(
            "draft contains a credential-like value; remove it before preparing a report".into(),
        );
    }
    Ok(value)
}

/// Encode as Python's `urlencode` does, so both runtimes give the same link.
fn quote_plus(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b' ' => "+".into(),
            b if b.is_ascii_alphanumeric() || b"_.-~".contains(&b) => char::from(b).to_string(),
            b => format!("%{b:02X}"),
        })
        .collect()
}

pub(crate) fn prepare(args: &Map<String, Value>) -> Result<Value, String> {
    let given = |key: &str| args.get(key).and_then(Value::as_str).unwrap_or("");
    if given("blockedAction").is_empty() || given("workaround").is_empty() {
        return Err("a concrete blocked action and workaround actually used are required".into());
    }
    for (key, max) in [
        ("category", LIMIT),
        ("operation", LIMIT),
        ("system", LIMIT),
        ("version", VERSION_LIMIT),
        ("blockedAction", LIMIT),
        ("workaround", LIMIT),
    ] {
        if given(key).is_empty() || given(key).chars().count() > max {
            return Err(format!(
                "{key} must be a non-empty string of at most {max} characters"
            ));
        }
    }
    let choice = |key: &str, choices: &[&str]| {
        let value = field(given(key), key, LIMIT)?;
        if !choices.contains(&value) {
            return Err(format!("invalid {key}: choose a supported value"));
        }
        Ok(value)
    };
    let category = choice(
        "category",
        &["crash", "incorrect_behavior", "unavailable", "other"],
    )?;
    let operation = choice(
        "operation",
        &[
            "start", "delegate", "wait", "cancel", "workflow", "mcp", "other",
        ],
    )?;
    let system = choice("system", &["Linux", "macOS", "Windows", "Other"])?;
    let version = free_text(given("version"), "version", VERSION_LIMIT)?;
    if !VERSION.is_match(version) {
        return Err("version must be SemVer, a 7-40 character hex revision, or unknown".into());
    }
    let blocked = free_text(given("blockedAction"), "blocked action", LIMIT)?;
    let workaround = free_text(given("workaround"), "workaround", LIMIT)?;
    let title = format!("[Relay problem] {}", category.replace('_', " "));
    let body = format!("## Error category\n{category}\n\n## Operation\n{operation}\n\n## Agent-relay version\n{version}\n\n## OS family\n{system}\n\n## Blocked action\n{blocked}\n\n## Workaround used\n{workaround}\n\nReview all public contents in GitHub before clicking Submit.\n");
    let url = format!(
        "{FORM}?title={}&body={}",
        quote_plus(&title),
        quote_plus(&body)
    );
    Ok(json!({"title":title,"body":body,"formUrl":url}))
}
