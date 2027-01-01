use regex::Regex;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

pub(crate) const MAX_STEPS: usize = 64;
pub(crate) const MAX_FOREACH: usize = 32;

fn templates(s: &str) -> Result<Vec<String>, String> {
    let re = Regex::new(r"\{\{\s*([^{}]*?)\s*\}\}").unwrap();
    let rest = re.replace_all(s, "");
    if rest.contains("{{") || rest.contains("}}") {
        return Err("malformed placeholder".into());
    }
    Ok(re
        .captures_iter(s)
        .map(|c| c[1].trim().to_string())
        .collect())
}

pub fn validate(spec: &Value) -> Result<(), String> {
    let obj = spec.as_object().ok_or("workflow must be an object")?;
    for k in obj.keys() {
        if !["name", "sessionId", "requestId", "steps"].contains(&k.as_str()) {
            return Err(format!("Unknown workflow field: {k}"));
        }
    }
    for k in ["name", "sessionId", "requestId"] {
        if let Some(v) = obj.get(k).filter(|v| !v.is_null()) {
            if !v
                .as_str()
                .is_some_and(|s| !s.is_empty() && s.chars().count() <= 128)
            {
                return Err(format!("invalid {k}"));
            }
        }
    }
    let steps = obj
        .get("steps")
        .and_then(Value::as_array)
        .filter(|s| !s.is_empty())
        .ok_or("steps must be a non-empty array")?;
    if steps.len() > MAX_STEPS {
        return Err(format!("steps exceeds limit of {MAX_STEPS}"));
    }
    let id_re = Regex::new(r"^[A-Za-z0-9_.~-]{1,128}$").unwrap();
    let mut deps: HashMap<String, Vec<String>> = HashMap::new();
    for step in steps {
        let o = step.as_object().ok_or("step must be an object")?;
        for k in o.keys() {
            if ![
                "id",
                "agentId",
                "input",
                "needs",
                "needsPolicy",
                "foreach",
                "timeoutMs",
                "cwd",
                "options",
                "readOnly",
                "retries",
                "repeat",
                "failIfOutputMatches",
            ]
            .contains(&k.as_str())
            {
                return Err(format!("Unknown step field: {k}"));
            }
        }
        let id = o
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| id_re.is_match(s))
            .ok_or("invalid step id")?;
        if deps.contains_key(id) {
            return Err(format!("Duplicate step id: {id}"));
        }
        for k in ["agentId", "input"] {
            if !o
                .get(k)
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
            {
                return Err(format!("Step {id} requires {k}"));
            }
        }
        let mut d = Vec::new();
        if let Some(v) = o.get("needs") {
            for dep in v.as_array().ok_or("invalid needs")? {
                let dep = dep.as_str().ok_or("invalid needs")?.to_string();
                if dep == id || d.contains(&dep) {
                    return Err("invalid or cyclic needs".into());
                }
                d.push(dep);
            }
        }
        if let Some(v) = o.get("needsPolicy").filter(|v| !v.is_null()) {
            let p = v.as_str().ok_or("invalid needsPolicy")?;
            if !["any", "all"].contains(&p) || (p == "any" && d.is_empty()) {
                return Err("invalid needsPolicy".into());
            }
        }
        let foreach = o.get("foreach").filter(|v| !v.is_null());
        if let Some(v) = foreach {
            let a = v
                .as_array()
                .filter(|a| !a.is_empty())
                .ok_or("invalid foreach")?;
            if a.len() > MAX_FOREACH {
                return Err(format!("foreach exceeds limit of {MAX_FOREACH}"));
            }
            if !a.iter().all(|x| {
                x.as_str()
                    .is_some_and(|s| !s.is_empty() && s.chars().count() <= 1024)
            }) {
                return Err("invalid foreach item".into());
            }
        }
        if let Some(v) = o.get("retries") {
            if !v.as_u64().is_some_and(|n| n <= 5) {
                return Err("invalid retries".into());
            }
        }
        if let Some(v) = o.get("timeoutMs").filter(|v| !v.is_null()) {
            if !v.as_u64().is_some_and(|n| n > 0) {
                return Err("invalid timeoutMs".into());
            }
        }
        if let Some(v) = o.get("failIfOutputMatches").filter(|v| !v.is_null()) {
            pattern(v)?;
        }
        if let Some(v) = o.get("repeat").filter(|v| !v.is_null()) {
            let r = v.as_object().ok_or("invalid repeat")?;
            if foreach.is_some()
                || r.keys().any(|k| k != "max" && k != "untilOutputMatches")
                || !r
                    .get("max")
                    .and_then(Value::as_u64)
                    .is_some_and(|n| (1..=10).contains(&n))
            {
                return Err("invalid repeat".into());
            }
            pattern(
                r.get("untilOutputMatches")
                    .ok_or("missing repeat pattern")?,
            )?;
        }
        deps.insert(id.into(), d);
    }
    for d in deps.values() {
        for id in d {
            if !deps.contains_key(id) {
                return Err(format!("unknown step {id}"));
            }
        }
    }
    let mut resolved = HashSet::new();
    loop {
        let old = resolved.len();
        for (id, d) in &deps {
            if d.iter().all(|x| resolved.contains(x)) {
                resolved.insert(id.clone());
            }
        }
        if old == resolved.len() {
            break;
        }
    }
    if resolved.len() != deps.len() {
        return Err("dependency cycle".into());
    }
    for step in steps {
        let id = step["id"].as_str().unwrap();
        let mut ancestors = HashSet::new();
        let mut todo = deps[id].clone();
        while let Some(d) = todo.pop() {
            if ancestors.insert(d.clone()) {
                todo.extend(deps[&d].clone());
            }
        }
        let foreach = step.get("foreach").is_some_and(|v| !v.is_null());
        for r in templates(step["input"].as_str().unwrap())? {
            if ["item", "index", "foreach.item", "foreach.index"].contains(&r.as_str()) && foreach {
                continue;
            }
            let name = r.strip_suffix(".output").unwrap_or(&r);
            if !ancestors.contains(name) {
                return Err(format!("invalid template reference: {r}"));
            }
        }
    }
    Ok(())
}
/// The shape of the fields a step hands to its task, refused as src/workflows.py refuses them.
pub fn step_fields(step: &Value, position: usize) -> Result<(), (&'static str, String)> {
    let id = step["id"].as_str().unwrap_or("");
    let cwd = &step["cwd"];
    if !cwd.is_null() {
        let Some(cwd) = cwd.as_str().filter(|s| !s.is_empty()) else {
            return Err((
                "invalid_cwd",
                format!("Step {id}.cwd must be a non-empty string"),
            ));
        };
        if cwd.contains('\0') {
            return Err((
                "invalid_cwd",
                format!("steps[{position}].cwd must be a path that is UTF-8 text without a NUL"),
            ));
        }
    }
    let options = &step["options"];
    if !options.is_null()
        && !options
            .as_object()
            .is_some_and(|o| o.iter().all(|(k, v)| !k.is_empty() && v.is_string()))
    {
        return Err(("invalid_options", format!("Step {id}.options must be an object of option names to value strings; list_agents shows what each agent allows")));
    }
    // Present but not a boolean (even null) is refused: a safety flag must not fall back to writable.
    if step.get("readOnly").is_some_and(|v| !v.is_boolean()) {
        return Err((
            "invalid_read_only",
            format!("Step {id}.readOnly must be true or false"),
        ));
    }
    Ok(())
}
fn pattern(v: &Value) -> Result<(), String> {
    let s = v
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("invalid regex")?;
    Regex::new(s).map_err(|e| e.to_string())?;
    Ok(())
}

pub fn render(
    template: &str,
    steps: &[Value],
    item: Option<&str>,
    index: usize,
    any: bool,
) -> Result<String, String> {
    templates(template)?;
    let re = Regex::new(r"\{\{\s*([^{}]*?)\s*\}\}").unwrap();
    let mut out = String::new();
    let mut last = 0;
    for c in re.captures_iter(template) {
        let m = c.get(0).unwrap();
        out.push_str(&template[last..m.start()]);
        let key = c[1].trim();
        let value = if let Some(item) = item.filter(|_| ["item", "foreach.item"].contains(&key)) {
            item.to_string()
        } else if item.is_some() && ["index", "foreach.index"].contains(&key) {
            index.to_string()
        } else {
            let id = key.strip_suffix(".output").unwrap_or(key);
            let step = steps
                .iter()
                .find(|s| s["id"].as_str() == Some(id))
                .ok_or_else(|| format!("unresolved template reference: {key}"))?;
            let status = step["status"].as_str().unwrap_or("");
            if status == "completed" {
                step["output"].as_str().unwrap_or("").to_string()
            } else if any && ["failed", "timed_out", "skipped", "cancelled"].contains(&status) {
                let error = step["error"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(status);
                format!(
                    "[{id} did not complete: status={status} error={}]",
                    error.chars().take(200).collect::<String>()
                )
            } else {
                String::new()
            }
        };
        out.push_str(&value);
        last = m.end();
    }
    out.push_str(&template[last..]);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn dag_and_render() {
        let s = json!({"steps":[{"id":"a","agentId":"x","input":"hi"},{"id":"b","agentId":"x","needs":["a"],"input":"{{a.output}} {{item}}","foreach":["x"]}]});
        assert!(validate(&s).is_ok());
        assert_eq!(
            render(
                "{{a}} {{item}}",
                &[json!({"id":"a","status":"completed","output":"ok"})],
                Some("x"),
                0,
                false
            )
            .unwrap(),
            "ok x"
        );
    }
    #[test]
    fn a_bad_workflow_is_refused_with_its_reason() {
        let step = json!({"id":"a","agentId":"x","input":"x"});
        let with = |changes: Value| {
            let mut step = step.clone();
            step.as_object_mut()
                .unwrap()
                .extend(changes.as_object().unwrap().clone());
            json!({"steps":[{"id":"z","agentId":"x","input":"x"}, step]})
        };
        let many = |count: usize| {
            (0..count)
                .map(|n| json!({"id":format!("s{n}"),"agentId":"x","input":"x"}))
                .collect::<Vec<_>>()
        };
        assert!(validate(&json!({"steps":many(MAX_STEPS)})).is_ok());
        assert!(validate(&with(json!({"needs":["z"],"needsPolicy":"any","retries":5,"input":"{{z}}"}))).is_ok());
        let cases = [
            (json!([]), "workflow must be an object"),
            (json!({"steps":[]}), "steps must be a non-empty array"),
            (json!({"steps":[step], "bogus":1}), "Unknown workflow field: bogus"),
            (json!({"steps":[step], "sessionId":""}), "invalid sessionId"),
            (json!({"steps":["a"]}), "step must be an object"),
            (json!({"steps":[step, step]}), "Duplicate step id: a"),
            (json!({"steps":many(MAX_STEPS + 1)}), "steps exceeds limit of 64"),
            (with(json!({"nope":1})), "Unknown step field: nope"),
            (with(json!({"id":"a b"})), "invalid step id"),
            (with(json!({"input":""})), "Step a requires input"),
            (with(json!({"agentId":null})), "Step a requires agentId"),
            (with(json!({"needs":"z"})), "invalid needs"),
            (with(json!({"needs":["a"]})), "invalid or cyclic needs"),
            (with(json!({"needs":["missing"]})), "unknown step missing"),
            (with(json!({"needsPolicy":"any"})), "invalid needsPolicy"),
            (with(json!({"needs":["z"],"needsPolicy":"some"})), "invalid needsPolicy"),
            (with(json!({"foreach":[]})), "invalid foreach"),
            (with(json!({"foreach":vec!["x"; MAX_FOREACH + 1]})), "foreach exceeds limit of 32"),
            (with(json!({"foreach":["x", 1]})), "invalid foreach item"),
            (with(json!({"retries":6})), "invalid retries"),
            (with(json!({"timeoutMs":0})), "invalid timeoutMs"),
            (with(json!({"failIfOutputMatches":"["})), "regex parse error"),
            (with(json!({"repeat":{"max":11,"untilOutputMatches":"x"}})), "invalid repeat"),
            (with(json!({"repeat":{"max":2}})), "missing repeat pattern"),
            (with(json!({"repeat":{"max":2,"untilOutputMatches":"x"},"foreach":["x"]})), "invalid repeat"),
            (with(json!({"input":"{{missing}}"})), "invalid template reference: missing"),
            (with(json!({"input":"{{z}}"})), "invalid template reference: z"),
            (with(json!({"input":"{{item}}"})), "invalid template reference: item"),
            (with(json!({"input":"{{z"})), "malformed placeholder"),
            (
                json!({"steps":[
                    {"id":"a","agentId":"x","input":"x","needs":["b"]},
                    {"id":"b","agentId":"x","input":"x","needs":["a"]}]}),
                "dependency cycle",
            ),
        ];
        for (spec, reason) in cases {
            let refusal = validate(&spec).unwrap_err();
            assert!(refusal.contains(reason), "{reason}: {refusal}");
        }
    }
}
