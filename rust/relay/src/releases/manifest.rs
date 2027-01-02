use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, fmt, io::Read};

const MAX_BYTES: usize = 512 * 1024;
const MAX_FILES: usize = 5000;

// Deserialize all objects ourselves so duplicate keys are rejected at every depth.
pub(crate) struct Strict(pub(crate) Value);
impl<'de> Deserialize<'de> for Strict {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct StrictVisitor;
        impl<'de> Visitor<'de> for StrictVisitor {
            type Value = Strict;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("valid JSON")
            }
            fn visit_bool<E: de::Error>(self, v: bool) -> Result<Strict, E> {
                Ok(Strict(json!(v)))
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Strict, E> {
                Ok(Strict(json!(v)))
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Strict, E> {
                Ok(Strict(json!(v)))
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Strict, E> {
                if !v.is_finite() {
                    return Err(E::custom("non-finite number"));
                }
                Ok(Strict(json!(v)))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Strict, E> {
                Ok(Strict(json!(v)))
            }
            fn visit_string<E: de::Error>(self, v: String) -> Result<Strict, E> {
                Ok(Strict(json!(v)))
            }
            fn visit_none<E: de::Error>(self) -> Result<Strict, E> {
                Ok(Strict(Value::Null))
            }
            fn visit_unit<E: de::Error>(self) -> Result<Strict, E> {
                Ok(Strict(Value::Null))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Strict, A::Error> {
                let mut values = Vec::new();
                while let Some(Strict(value)) = seq.next_element()? {
                    values.push(value);
                }
                Ok(Strict(Value::Array(values)))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Strict, A::Error> {
                let mut values = Map::new();
                while let Some(key) = map.next_key::<String>()? {
                    if values.contains_key(&key) {
                        return Err(de::Error::custom("duplicate JSON key"));
                    }
                    let Strict(value) = map.next_value()?;
                    values.insert(key, value);
                }
                Ok(Strict(Value::Object(values)))
            }
        }
        deserializer.deserialize_any(StrictVisitor)
    }
}
fn hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
pub fn validate(input: impl Read, tag: &str, commit: &str) -> Result<Value, String> {
    let (manifest, digest) = parse(input, tag, commit)?;
    Ok(json!({"sha256": digest, "fileCount": manifest["files"].as_array().unwrap().len()}))
}
pub(crate) fn parse(input: impl Read, tag: &str, commit: &str) -> Result<(Value, String), String> {
    crate::releases::discovery::validate_stable(tag)?;
    if !hex(commit, 40) {
        return Err("commit must be 40 lowercase hexadecimal characters".into());
    }
    let mut raw = Vec::new();
    input
        .take((MAX_BYTES + 1) as u64)
        .read_to_end(&mut raw)
        .map_err(|e| format!("cannot read release manifest: {e}"))?;
    if raw.len() > MAX_BYTES {
        return Err("release manifest exceeds size limit".into());
    }
    let Strict(manifest) =
        serde_json::from_slice(&raw).map_err(|e| format!("invalid release manifest JSON: {e}"))?;
    let object = manifest
        .as_object()
        .ok_or("release manifest must be an object")?;
    for (key, expected) in [
        ("schema", "agent-relay.update/v1"),
        ("repository", "Ami-Khokhar/agent-relay"),
        ("version", tag),
        ("tag", tag),
        ("commit", commit),
    ] {
        if object.get(key).and_then(Value::as_str) != Some(expected) {
            return Err(format!(
                "release manifest {key} does not match expected value"
            ));
        }
    }
    let files = object
        .get("files")
        .and_then(Value::as_array)
        .ok_or("manifest files must be an array")?;
    if files.is_empty() || files.len() > MAX_FILES {
        return Err("manifest file inventory is empty or too large".into());
    }
    let mut paths = HashSet::new();
    for entry in files {
        let entry = entry
            .as_object()
            .ok_or("manifest file entry must be an object")?;
        let path = entry
            .get("path")
            .and_then(Value::as_str)
            .ok_or("invalid manifest file path")?;
        if path.is_empty()
            || path.starts_with('~')
            || path.contains('\\')
            || path.chars().any(|c| c < ' ')
            || path
                .split('/')
                .any(|c| c.is_empty() || c == "." || c == "..")
            || !paths.insert(path)
        {
            return Err("manifest file path is unsafe, aliased, or duplicated".into());
        }
        if !matches!(
            entry.get("mode").and_then(Value::as_str),
            Some("100644" | "100755")
        ) {
            return Err("invalid manifest file mode".into());
        }
        if !entry
            .get("sha256")
            .and_then(Value::as_str)
            .is_some_and(|s| hex(s, 64))
        {
            return Err("invalid manifest file sha256".into());
        }
    }
    Ok((manifest, format!("{:x}", Sha256::digest(&raw))))
}

#[cfg(test)]
mod tests {
    use super::*;
    const TAG: &str = "v1.2.3";
    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
    fn manifest() -> Value {
        json!({"schema":"agent-relay.update/v1", "repository":"Ami-Khokhar/agent-relay", "version":TAG, "tag":TAG, "commit":COMMIT, "files":[{"path":"src/main.rs", "mode":"100644", "sha256":"a".repeat(64)}]})
    }
    fn check(v: &Value) -> Result<Value, String> {
        validate(v.to_string().as_bytes(), TAG, COMMIT)
    }
    #[test]
    fn validates_identity_and_raw_digest() {
        let raw = manifest().to_string();
        let result = validate(raw.as_bytes(), TAG, COMMIT).unwrap();
        assert_eq!(result["fileCount"], 1);
        assert_eq!(
            result["sha256"],
            format!("{:x}", Sha256::digest(raw.as_bytes()))
        );
        assert!(validate(raw.as_bytes(), "v1.2.3-rc.1", COMMIT).is_err());
        assert!(validate(raw.as_bytes(), TAG, &"A".repeat(40)).is_err());
        for key in ["schema", "repository", "version", "tag", "commit", "files"] {
            let mut v = manifest();
            v[key] = json!(null);
            assert!(check(&v).is_err(), "{key}");
        }
    }
    #[test]
    fn rejects_duplicate_keys_and_invalid_json_at_any_depth() {
        for raw in [
            r#"{"x":1,"x":2}"#,
            r#"{"x":{"a":1,"a":2}}"#,
            r#"{"x":NaN}"#,
            "[]",
            "\u{feff}{}",
        ] {
            assert!(validate(raw.as_bytes(), TAG, COMMIT).is_err());
        }
    }
    #[test]
    fn rejects_duplicate_files_key() {
        let raw = manifest().to_string();
        let files = manifest()["files"].to_string();
        let invalid = raw.replacen("{", &format!("{{\"files\":{files},"), 1);
        assert!(validate(invalid.as_bytes(), TAG, COMMIT)
            .unwrap_err()
            .contains("duplicate"));
    }
    #[test]
    fn rejects_duplicate_nested_path_key() {
        let raw = manifest().to_string();
        let invalid = raw.replacen("\"path\":", "\"path\":\"../unsafe\",\"path\":", 1);
        assert!(validate(invalid.as_bytes(), TAG, COMMIT)
            .unwrap_err()
            .contains("duplicate"));
    }
    #[test]
    fn rejects_prereleases_and_long_tags() {
        for tag in [
            "v1.2.3-rc.1".to_string(),
            format!("v{}.0.0", "1".repeat(252)),
        ] {
            let mut v = manifest();
            v["tag"] = json!(tag);
            v["version"] = json!(tag);
            assert!(validate(v.to_string().as_bytes(), &tag, COMMIT).is_err());
        }
    }
    #[test]
    fn rejects_uppercase_file_hash() {
        let mut v = manifest();
        v["files"][0]["sha256"] = json!("A".repeat(64));
        assert!(check(&v).is_err());
    }
    #[test]
    fn rejects_uppercase_commit() {
        let upper = "A".repeat(40);
        let mut v = manifest();
        v["commit"] = json!(upper);
        assert!(validate(v.to_string().as_bytes(), TAG, &upper).is_err());
    }
    #[test]
    fn rejects_bad_files_and_aliases() {
        for path in [
            "", "/a", "~a", "./a", "a/../b", "a/./b", "a//b", "a/", "a\\b", "a\nb",
        ] {
            let mut v = manifest();
            v["files"][0]["path"] = json!(path);
            assert!(check(&v).is_err(), "{path}");
        }
        let mut v = manifest();
        let duplicate = v["files"][0].clone();
        v["files"].as_array_mut().unwrap().push(duplicate);
        assert!(check(&v).is_err());
        for (key, value) in [("mode", "100777"), ("sha256", "A")] {
            let mut v = manifest();
            v["files"][0][key] = json!(value);
            assert!(check(&v).is_err());
        }
    }
    #[test]
    fn bounds_raw_input_and_inventory() {
        let mut raw = manifest().to_string().into_bytes();
        raw.resize(MAX_BYTES, b' ');
        assert!(validate(raw.as_slice(), TAG, COMMIT).is_ok());
        raw.push(b' ');
        assert!(validate(raw.as_slice(), TAG, COMMIT).is_err());
        let mut v = manifest();
        v["files"] = json!([]);
        assert!(check(&v).is_err());
        v["files"] = json!(vec![manifest()["files"][0].clone(); MAX_FILES + 1]);
        assert!(check(&v).is_err());
    }
}
