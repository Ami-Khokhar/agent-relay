use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const PREFIX: &str = "io.modelcontextprotocol/";
const VERSION: &str = "2026-07-28";
const ROOT: &str = "skill://agent-relay/";
pub(crate) const FILES: [(&str, &str); 4] = [
    (
        "SKILL.md",
        include_str!("../../../skills/agent-relay/SKILL.md"),
    ),
    (
        "references/adapters.md",
        include_str!("../../../skills/agent-relay/references/adapters.md"),
    ),
    (
        "references/api.md",
        include_str!("../../../skills/agent-relay/references/api.md"),
    ),
    (
        "references/use-cases.md",
        include_str!("../../../skills/agent-relay/references/use-cases.md"),
    ),
];

pub fn modern(request: &Value) -> bool {
    request["method"] == "server/discover"
        || request["params"]["_meta"]
            .get(format!("{PREFIX}protocolVersion"))
            .is_some()
}

fn catalog() -> Option<(Value, Value)> {
    let normalized = FILES[0].1.replace("\r\n", "\n");
    let re =
        regex::Regex::new(r"\A---\nname: (agent-relay)\ndescription: >-\n((?:  [^\s].*\n)+)---\n")
            .ok()?;
    let captures = re.captures(&normalized)?;
    let name = captures.get(1)?.as_str();
    let description = captures
        .get(2)?
        .as_str()
        .lines()
        .map(|s| &s[2..])
        .collect::<Vec<_>>()
        .join(" ");
    if FILES.iter().any(|(_, text)| text.len() > 100_000) {
        return None;
    }
    let manifest: Vec<Value> = FILES.iter().map(|(path, text)| json!({"uri": format!("{ROOT}{path}"), "digest": format!("sha256:{:x}", Sha256::digest(text.as_bytes())), "size": text.len()})).collect();
    let resources: Vec<Value> = FILES.iter().map(|(path, text)| {
        let mut resource = json!({"uri": format!("{ROOT}{path}"), "size":text.len(), "mimeType":"text/markdown", "name": if *path == "SKILL.md" {name} else {path}});
        if *path == "SKILL.md" { resource["description"] = json!(description); }
        resource
    }).collect();
    Some((
        json!({"uri":format!("{ROOT}SKILL.md"), "frontmatter":{"name":name,"description":description},"resources":manifest}),
        json!(resources),
    ))
}

/// The `serverInfo` of every MCP reply, as `_installed_server_info` in src/mcp_server.py.
pub(crate) fn server_info() -> Value {
    let version = crate::owner_tools::installed_version().unwrap_or("unknown");
    json!({"name":"agent-relay","version":version})
}

pub fn handle(request: &Value, tools: &[Value]) -> Option<Result<Value, (i32, String)>> {
    let method = request["method"].as_str().unwrap_or("");
    let enabled = std::env::var("AGENT_RELAY_MCP_SKILLS").unwrap_or_else(|_| "1".into()) == "1";
    if !enabled {
        return None;
    }
    if !modern(request) {
        return if matches!(method, "skills/list" | "skills/get") {
            Some(Err((
                -32601,
                "Modern discovery is required for skill resources".into(),
            )))
        } else {
            None
        };
    }
    let err = |code, message: &str| Some(Err((code, message.to_owned())));
    let id = &request["id"];
    if !(id.is_string() || id.as_i64().is_some() || id.as_u64().is_some()) {
        return err(-32600, "Invalid request ID");
    }
    let meta = &request["params"]["_meta"];
    let version = match meta
        .get(format!("{PREFIX}protocolVersion"))
        .and_then(Value::as_str)
    {
        Some(v) => v,
        None => return err(-32602, "A protocol version is required"),
    };
    if version != VERSION {
        return err(-32022, "Unsupported protocol version");
    }
    if !meta
        .get(format!("{PREFIX}clientCapabilities"))
        .is_some_and(Value::is_object)
    {
        return err(-32602, "Client capabilities must be an object");
    }
    let catalog = catalog();
    let mut value = match method {
        "server/discover" => {
            let mut capabilities = json!({"tools":{"listChanged":false}});
            if catalog.is_some() {
                capabilities["resources"] = json!({"subscribe": true});
                capabilities["extensions"] = json!({"io.modelcontextprotocol/skills":{}});
            }
            json!({"supportedVersions":[VERSION],"capabilities":capabilities,"instructions":"Use the available tools to work with Agent Relay."})
        }
        "tools/list" => json!({"tools":tools}),
        "tools/call" => return None,
        "ping" => json!({}),
        "skills/list" | "resources/list" | "resources/templates/list" => {
            let Some((entry, resources)) = catalog else {
                return err(-32601, "Method not found");
            };
            if request["params"].get("cursor").is_some() {
                return err(-32602, "No further page");
            }
            match method {
                "skills/list" => json!({"skills":[entry]}),
                "resources/list" => json!({"resources":resources}),
                _ => json!({"resourceTemplates":[]}),
            }
        }
        "skills/get" | "resources/read" => {
            let Some((entry, _)) = catalog else {
                return err(-32601, "Method not found");
            };
            let uri = request["params"]["uri"].as_str().unwrap_or("");
            let Some((path, text)) = FILES
                .iter()
                .find(|(path, _)| uri == format!("{ROOT}{path}"))
            else {
                return err(-32602, "Unknown skill resource");
            };
            if method == "skills/get" {
                if *path != "SKILL.md" {
                    return err(-32602, "Unknown skill");
                }
                json!({"skill":entry})
            } else {
                json!({"contents":[{"uri":uri,"mimeType":"text/markdown","text":text}]})
            }
        }
        _ => return err(-32601, "Method not found"),
    };
    if method != "ping" {
        value["ttlMs"] = json!(0);
        value["cacheScope"] = json!("private");
    }
    value["resultType"] = json!("complete");
    value["_meta"] = json!({"io.modelcontextprotocol/serverInfo":server_info()});
    Some(Ok(value))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn catalog_has_snapshot() {
        let (entry, resources) = catalog().unwrap();
        assert_eq!(entry["resources"].as_array().unwrap().len(), 4);
        assert!(entry["resources"][0]["digest"]
            .as_str()
            .unwrap()
            .starts_with("sha256:"));
        assert_eq!(resources.as_array().unwrap().len(), 4);
    }
    #[test]
    fn modern_validation() {
        let request = json!({"id":1,"method":"server/discover","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":VERSION,"io.modelcontextprotocol/clientCapabilities":{}}}});
        assert!(modern(&request));
        assert_eq!(
            handle(&request, &[]).unwrap().unwrap()["cacheScope"],
            "private"
        );
    }
}
