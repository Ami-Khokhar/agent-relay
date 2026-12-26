//! An agent's `options`: per-task choices that select fixed arguments from the registry.
//! Their order in the registry is the order of the arguments, as in src/server.py.
use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{json, Map, Value};

/// The registry as `_check_options` in src/server.py refuses it.
pub(crate) fn check(id: &str, options: &Value) -> Result<(), String> {
    let bad = |problem: String| Err(format!("Invalid options: agent {id}: {problem}"));
    let Some(options) = options.as_object() else {
        return bad("options must be an object".into());
    };
    for (name, values) in options {
        if name.is_empty() {
            return bad("option names must be non-empty strings".into());
        }
        let Some(values) = values.as_object() else {
            return bad(format!("option {name} must be an object"));
        };
        if values.is_empty() {
            return bad(format!("option {name} must declare at least one value"));
        }
        for (value, args) in values {
            if value.is_empty() {
                return bad(format!("option {name} has an empty value name"));
            }
            if !args
                .as_array()
                .is_some_and(|a| a.iter().all(Value::is_string))
            {
                return bad(format!(
                    "option {name} value {value} must be an array of strings"
                ));
            }
        }
    }
    Ok(())
}

/// The keys of a JSON text in the order it gives them, which `serde_json::Value` does not keep.
/// Array items are keyed by their index, and a repeated key keeps its first place and last value.
#[derive(Default)]
struct Keys(Vec<(String, Keys)>);

impl Keys {
    fn get(&self, key: &str) -> Option<&Keys> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }
}

impl<'de> Deserialize<'de> for Keys {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Keys;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("JSON")
            }
            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Keys, M::Error> {
                let mut keys: Vec<(String, Keys)> = Vec::new();
                while let Some((key, value)) = map.next_entry::<String, Keys>()? {
                    match keys.iter_mut().find(|(k, _)| *k == key) {
                        Some(entry) => entry.1 = value,
                        None => keys.push((key, value)),
                    }
                }
                Ok(Keys(keys))
            }
            fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Keys, S::Error> {
                let mut keys = Vec::new();
                while let Some(value) = seq.next_element::<Keys>()? {
                    keys.push((keys.len().to_string(), value));
                }
                Ok(Keys(keys))
            }
            fn visit_bool<E>(self, _: bool) -> Result<Keys, E> {
                Ok(Keys::default())
            }
            fn visit_i64<E>(self, _: i64) -> Result<Keys, E> {
                Ok(Keys::default())
            }
            fn visit_u64<E>(self, _: u64) -> Result<Keys, E> {
                Ok(Keys::default())
            }
            fn visit_f64<E>(self, _: f64) -> Result<Keys, E> {
                Ok(Keys::default())
            }
            fn visit_str<E>(self, _: &str) -> Result<Keys, E> {
                Ok(Keys::default())
            }
            fn visit_unit<E>(self) -> Result<Keys, E> {
                Ok(Keys::default())
            }
        }
        d.deserialize_any(V)
    }
}

/// Turns each loaded agent's checked `options` into `[[name, [[value, args]]]]` in the order of the
/// registry text. `agents` is in that text's order.
pub(crate) fn order(agents: &mut [Value], registry: &[u8]) -> Result<(), String> {
    let keys: Keys = serde_json::from_slice(registry).map_err(|e| e.to_string())?;
    for (index, agent) in agents.iter_mut().enumerate() {
        let Some(options) = agent.get("options") else {
            continue;
        };
        let names = keys
            .get("agents")
            .and_then(|a| a.get(&index.to_string()))
            .and_then(|a| a.get("options"));
        let ordered: Vec<Value> = names
            .into_iter()
            .flat_map(|names| &names.0)
            .map(|(name, values)| {
                let values: Vec<Value> = values
                    .0
                    .iter()
                    .map(|(value, _)| json!([value, options[name][value]]))
                    .collect();
                json!([name, values])
            })
            .collect();
        agent["options"] = json!(ordered);
    }
    Ok(())
}

fn pairs(list: &Value) -> impl Iterator<Item = (&str, &Value)> {
    list.as_array()
        .into_iter()
        .flatten()
        .filter_map(|pair| Some((pair[0].as_str()?, &pair[1])))
}

/// The public view: option names and the values each allows, never the arguments behind them.
pub(crate) fn listing(agent: &Value) -> Option<Value> {
    let listed: Map<String, Value> = pairs(&agent["options"])
        .map(|(name, values)| (name.into(), pairs(values).map(|v| json!(v.0)).collect()))
        .collect();
    (!listed.is_empty()).then(|| Value::Object(listed))
}

/// The registry arguments a task's `options` select, as `_resolve_options` in src/server.py does it.
/// Only registry text is returned: a caller's value chooses an entry and is never passed on.
pub(crate) fn resolve(agent: &Value, requested: &Value) -> Result<Vec<Value>, (u16, Value)> {
    let refuse =
        |error: &str, message: String| Err((400, json!({"error":error,"message":message})));
    if requested.is_null() || requested.as_object().is_some_and(Map::is_empty) {
        return Ok(Vec::new());
    }
    let Some(requested) = requested
        .as_object()
        .filter(|o| o.iter().all(|(k, v)| !k.is_empty() && v.is_string()))
    else {
        return refuse(
            "invalid_options",
            "options must be an object of option names to value strings".into(),
        );
    };
    let id = agent["id"].as_str().unwrap_or("");
    let declared: Vec<(&str, &Value)> = pairs(&agent["options"]).collect();
    if declared.is_empty() {
        return refuse("unknown_option", format!("agent {id} declares no options"));
    }
    let names = |list: &[(&str, &Value)]| list.iter().map(|p| p.0).collect::<Vec<_>>().join(", ");
    for (name, value) in requested {
        let value = value.as_str().unwrap_or("");
        let Some((_, values)) = declared.iter().find(|p| p.0 == name) else {
            let allowed = names(&declared);
            return refuse(
                "unknown_option",
                format!("unknown option {name} for agent {id}; allowed options: {allowed}"),
            );
        };
        let values: Vec<_> = pairs(values).collect();
        if !values.iter().any(|v| v.0 == value) {
            let allowed = names(&values);
            return refuse(
                "invalid_option_value",
                format!("option {name} does not allow '{value}'; allowed values: {allowed}"),
            );
        }
    }
    Ok(declared
        .iter()
        .filter_map(|(name, values)| {
            let chosen = requested.get(*name)?.as_str()?;
            pairs(values).find(|v| v.0 == chosen)?.1.as_array()
        })
        .flatten()
        .cloned()
        .collect())
}
