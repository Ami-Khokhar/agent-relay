pub(crate) mod feedback;
pub(crate) mod owner_tools;
pub(crate) mod skills;
pub(crate) mod task_resources;

use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{self, BufRead};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

const TASK: &[&str] = &[
    "taskId",
    "rootTaskId",
    "sessionId",
    "agentId",
    "workflowId",
    "teamId",
    "status",
];
const CONV: &[&str] = &[
    "teamId",
    "slug",
    "threadId",
    "surface",
    "recipient",
    "unreadOnly",
];
fn spec(name: &str) -> Option<(&'static str, Vec<&'static str>, Vec<&'static str>)> {
    Some(match name {
        "run_workflow" => ("workflows_run", vec!["spec", "waitMs"], vec!["spec"]),
        "get_workflow" => (
            "workflows_get",
            vec!["workflowId", "view", "step", "maxWaitMs"],
            vec!["workflowId"],
        ),
        "list_workflows" => (
            "workflows_list",
            vec!["sessionId", "status", "limit"],
            vec![],
        ),
        "cancel_workflow" => ("workflows_cancel", vec!["workflowId"], vec!["workflowId"]),
        "resume_workflow" => (
            "workflows_resume",
            vec!["workflowId", "waitMs"],
            vec!["workflowId"],
        ),
        "get_relay_status" => ("status", vec!["project", "since", "agentId", "require", "check"], vec![]),
        "propose_policy_change" => (
            "proposals",
            vec!["workspace", "sessionId", "taskId", "changes", "reason"],
            vec!["changes", "reason"],
        ),
        "list_policy_changes" => ("policy_history", vec![], vec![]),
        "get_task_history" => ("tasks", [TASK, &["limit", "cursor"]].concat(), vec![]),
        "get_conversation_history" => (
            "conversations",
            [CONV, &["limit", "cursor"]].concat(),
            vec![],
        ),
        "get_usage_summary" => ("usage", TASK.to_vec(), vec![]),
        "get_inbox" => ("peek", vec!["recipient", "limit"], vec!["recipient"]),
        "claim_inbox" => (
            "claim",
            vec!["recipient", "limit", "lease"],
            vec!["recipient"],
        ),
        "ack_delivery" => (
            "ack",
            vec!["recipient", "surface", "sourceId", "id", "receipt"],
            vec!["recipient", "surface", "sourceId", "id", "receipt"],
        ),
        "release_delivery" => (
            "release",
            vec!["recipient", "surface", "sourceId", "id", "receipt"],
            vec!["recipient", "surface", "sourceId", "id", "receipt"],
        ),
        _ => return None,
    })
}
fn tool(name: &str) -> Value {
    let (_, keys, required) = spec(name).unwrap();
    let mut props = serde_json::Map::new();
    for key in keys {
        props.insert(
            key.into(),
            match key {
                "changes" => json!({"type":"object","minProperties":1,"additionalProperties":false,"properties":{"profile":{"enum":["conservative","medium","aggressive"]},"mode":{"enum":["explicit","balanced","proactive"]},"notificationMode":{"enum":["automatic","silent","completion","failure","attention","all"]},"concurrency":{"type":"integer","minimum":1,"maximum":100},"maxTasks":{"type":"integer","minimum":1,"maximum":1000},"maxDepth":{"type":"integer","minimum":0,"maximum":20},"timeoutMs":{"type":"integer","minimum":1,"maximum":86400000},"retries":{"type":"integer","minimum":0,"maximum":100},"reviewers":{"type":"integer","minimum":0,"maximum":100},"routing":{"type":"object","additionalProperties":false,"properties":{"light":{"type":["string","null"],"minLength":1,"maxLength":256},"scoped":{"type":["string","null"],"minLength":1,"maxLength":256},"review":{"type":["string","null"],"minLength":1,"maxLength":256}}},"guidance":{"type":"string","maxLength":10000}}}),
                "spec" => json!({"type":"object","additionalProperties":false,"required":["steps"],"properties":{"name":{"type":"string","minLength":1,"maxLength":128},"sessionId":{"type":"string","minLength":1,"maxLength":128},"requestId":{"type":"string","minLength":1,"maxLength":128},"steps":{"type":"array","minItems":1,"maxItems":64,"items":{"type":"object","additionalProperties":false,"required":["id","agentId","input"],"properties":{"id":{"type":"string","minLength":1,"maxLength":128,"pattern":"^[A-Za-z0-9_.~-]+$"},"agentId":{"type":"string","minLength":1,"maxLength":128},"input":{"type":"string","minLength":1},"needs":{"type":"array","items":{"type":"string","minLength":1,"maxLength":128,"pattern":"^[A-Za-z0-9_.~-]+$"}},"needsPolicy":{"enum":["any","all"]},"foreach":{"type":"array","minItems":1,"maxItems":32,"items":{"type":"string","minLength":1,"maxLength":1024}},"retries":{"type":"integer","minimum":0,"maximum":5},"failIfOutputMatches":{"type":"string","minLength":1},"repeat":{"type":"object","additionalProperties":false,"required":["max","untilOutputMatches"],"properties":{"max":{"type":"integer","minimum":1,"maximum":10},"untilOutputMatches":{"type":"string","minLength":1}}},"timeoutMs":{"type":"integer","minimum":1},"cwd":{"type":"string","minLength":1},"options":{"type":"object","additionalProperties":{"type":"string"}},"readOnly":{"type":"boolean"}}}}}}),
                "waitMs" | "maxWaitMs" => json!({"type":"integer","minimum":1}),
                "view" => json!({"type":"string","enum":["summary"]}),
                "status" if name == "list_workflows" => json!({"type":"string","enum":["queued","running","completed","failed","cancelled"]}),
                "workflowId" => json!({"type":"string","minLength":1,"maxLength":128}),
                "step" => json!({"type":"string","minLength":1,"maxLength":128,"pattern":"^[A-Za-z0-9_.~-]+$"}),
                "limit" => json!({"type":"integer","minimum":1}),
                "lease" => json!({"type":"integer","minimum":2,"maximum":300,"description":"Claim lease in seconds (default 30). Unacknowledged deliveries can be redelivered after it expires."}),
                "recipient" => json!({"type":"string","minLength":1,"description":"Recipient identity, for example codex."}),
                "receipt" => json!({"type":"string","minLength":1,"description":"Receipt from the current claim; use the new receipt after redelivery."}),
                "unreadOnly" => json!({"type":"boolean"}),
                "project" => json!({"type":"string","minLength":1,"description":"Project ID or exact name"}),
                "since" => json!({"type":"string","pattern":"^[0-9]+[mhd]$","description":"How far back stuck, done and decided reach, such as 12h; default 72h"}),
                "agentId" if name == "get_relay_status" => json!({"type":"string","minLength":1,"maxLength":128}),
                "require" if name == "get_relay_status" => json!({"type":"string","enum":["readOnly","resume","steer","teamMessaging"]}),
                "check" if name == "get_relay_status" => json!({"type":"boolean"}),
                _ => json!({"type":"string","minLength":1}),
            },
        );
    }
    let description = match name {
        "run_workflow" => "Submit a workflow spec and optionally wait for completion.",
        "get_workflow" => "Read a workflow, optionally selecting a step or summary and waiting for completion.",
        "list_workflows" => "List workflow runs, optionally filtered by session and status.",
        "cancel_workflow" => "Cancel a workflow and its tasks.",
        "resume_workflow" => "Resume a workflow from its journal, optionally waiting for completion.",
        "propose_policy_change" => "Propose a delegation policy change for owner review.",
        "list_policy_changes" => "List global delegation policy change history.",
        "get_relay_status" => "Show what needs the owner, what is stuck, what runs, what is done and what the owner decided, with its project. agentId, require and check diagnose a worker instead.",
        "get_task_history" => "Read owner task history, optionally filtered and paginated.",
        "get_conversation_history" => "Read owner conversation history, optionally filtered and paginated.",
        "get_usage_summary" => "Read an owner usage summary for matching tasks.",
        "get_inbox" => "Inspect the merged inbox, including claimed deliveries.",
        "claim_inbox" => "Claim pending deliveries and retain each receipt. Unacknowledged deliveries can be redelivered after the lease expires.",
        "ack_delivery" => "Acknowledge a claimed delivery using its current receipt. Acknowledgment records delivery; it does not resolve the underlying item.",
        "release_delivery" => "Release a claimed delivery using its current receipt so it can be claimed again.",
        _ => unreachable!(),
    };
    json!({"name":name,"description":description,"inputSchema":{"type":"object","additionalProperties":false,"properties":props,"required":required}})
}
fn instructions(owner: bool, participant: bool) -> &'static str {
    if participant {
        "You work in a team that Agent Relay runs. Read your assignment with get_team, and look in get_team_inbox between steps. Acknowledge each message with ack_team_delivery, and answer with post_team_message. When only the owner can decide something, ask your lead with post_team_message, recipientId lead, requestKind question and your assignmentId."
    } else if owner {
        "Agent Relay is a shared environment where people and agents work together on projects. Call get_relay_status first: it shows what needs the owner, what is stuck, what runs, what is done and what the owner decided. To hand over work, call list_agents and then delegate, and read the result with get_task; do not start agent CLIs in a shell. When only the owner can decide something, ask with request_decision, with teamId when you lead a team, and when the owner answers a question in your chat, pass its id from get_relay_status and the exact words to settle_decision."
    } else {
        "Agent Relay started you to do one task. Hand over a part of it with list_agents and delegate, and read the result with get_task; your limits are in get_delegation_policy. When only the owner can decide something, ask with request_decision; run agent-relay status in a shell to see what was decided before."
    }
}
#[cfg(test)]
fn handle(r: &Value, owner: bool) -> Result<Value, (i32, String)> {
    handle_context(r, owner, false)
}
fn handle_context(r: &Value, owner: bool, participant: bool) -> Result<Value, (i32, String)> {
    let invalid = |s: &str| (-32602, s.to_string());
    match r["method"].as_str().unwrap_or("") {
        "initialize" => {
            crate::decisions::tools::remember_client(&r["params"]);
            Ok(
                json!({"protocolVersion":"2025-06-18","capabilities":{"tools":{"listChanged":false},"resources":{"subscribe":true,"listChanged":false}},"serverInfo":crate::mcp::skills::server_info(),"instructions":instructions(owner, participant)}),
            )
        }
        "ping" => Ok(json!({})),
        "tools/list" => {
            let mut tools: Vec<_> = if owner {
                [
                    "run_workflow",
                    "get_workflow",
                    "list_workflows",
                    "cancel_workflow",
                    "resume_workflow",
                    "get_relay_status",
                    "propose_policy_change",
                    "list_policy_changes",
                    "get_task_history",
                    "get_conversation_history",
                    "get_usage_summary",
                    "get_inbox",
                    "claim_inbox",
                    "ack_delivery",
                    "release_delivery",
                ]
                .iter()
                .map(|n| tool(n))
                .collect()
            } else {
                Vec::new()
            };
            if owner {
                tools.extend(crate::teams::tools::tools());
                tools.extend(crate::mcp::owner_tools::tools());
                tools.extend(crate::artifacts::tools::tools());
            }
            if participant {
                tools.extend(
                    crate::teams::tools::tools()
                        .into_iter()
                        .filter(|t| participant_tool(t["name"].as_str().unwrap_or(""))),
                );
            } else {
                tools.extend(crate::tasks::cli::tools());
                tools.extend(crate::decisions::tools::tools(owner));
            }
            Ok(json!({"tools": tools}))
        }
        "tools/call" => {
            let name = r["params"]["name"]
                .as_str()
                .ok_or_else(|| invalid("Tool name must be a string"))?;
            if participant {
                if !participant_tool(name) {
                    return Err(invalid("Unknown tool"));
                }
                let schema = crate::teams::tools::tools()
                    .into_iter()
                    .find(|t| t["name"] == name)
                    .unwrap();
                let empty = json!({});
                let args = r["params"]
                    .get("arguments")
                    .unwrap_or(&empty)
                    .as_object()
                    .ok_or_else(|| invalid("arguments must be an object"))?;
                return crate::teams::tools::call(name, args, &schema, true);
            }
            let task_tools = crate::tasks::cli::tools();
            if let Some(schema) = task_tools.iter().find(|t| t["name"] == name) {
                let empty = json!({});
                let args = r["params"]
                    .get("arguments")
                    .unwrap_or(&empty)
                    .as_object()
                    .ok_or_else(|| invalid("arguments must be an object"))?;
                return crate::tasks::cli::call(name, args, schema);
            }
            let decision_tools = crate::decisions::tools::tools(owner);
            if let Some(schema) = decision_tools.iter().find(|t| t["name"] == name) {
                let empty = json!({});
                let args = r["params"]
                    .get("arguments")
                    .unwrap_or(&empty)
                    .as_object()
                    .ok_or_else(|| invalid("arguments must be an object"))?;
                return crate::decisions::tools::call(name, &r["params"], args, schema, owner);
            }
            if !owner {
                return Err(invalid("Unknown tool"));
            }
            if let Some(advice) = crate::decisions::tools::successor(name) {
                return Err(invalid(&advice));
            }
            if let Some(schema) = crate::teams::tools::tools()
                .iter()
                .find(|t| t["name"] == name)
            {
                let empty = json!({});
                let args = r["params"]
                    .get("arguments")
                    .unwrap_or(&empty)
                    .as_object()
                    .ok_or_else(|| invalid("arguments must be an object"))?;
                return crate::teams::tools::call(name, args, schema, false);
            }
            if crate::mcp::owner_tools::tools().iter().any(|t| t["name"] == name) {
                let empty = json!({});
                let args = r["params"]
                    .get("arguments")
                    .filter(|args| !args.is_null())
                    .unwrap_or(&empty)
                    .as_object()
                    .ok_or_else(|| invalid("arguments must be an object"))?;
                return crate::mcp::owner_tools::call(name, args);
            }
            if crate::artifacts::tools::tools()
                .iter()
                .any(|t| t["name"] == name)
            {
                let empty = json!({});
                let args = r["params"]
                    .get("arguments")
                    .filter(|args| !args.is_null())
                    .unwrap_or(&empty)
                    .as_object()
                    .ok_or_else(|| invalid("arguments must be an object"))?;
                return crate::artifacts::tools::call(name, args);
            }
            let (endpoint, keys, required) = spec(name).ok_or_else(|| invalid("Unknown tool"))?;
            let empty = json!({});
            let args = r["params"]
                .get("arguments")
                .unwrap_or(&empty)
                .as_object()
                .ok_or_else(|| invalid("arguments must be an object"))?;
            for k in required {
                if !args.contains_key(k) {
                    return Err(invalid(&format!("{k} is required")));
                }
            }
            for (k, v) in args {
                if !keys.contains(&k.as_str()) {
                    return Err(invalid("Unknown argument"));
                }
                let valid = match k.as_str() {
                    "spec" => v.is_object(),
                    "waitMs" | "maxWaitMs" => v.as_u64().is_some_and(|n| n > 0),
                    "view" => v == "summary",
                    "status" if endpoint == "workflows_list" => v.as_str().is_some_and(|s| {
                        ["queued", "running", "completed", "failed", "cancelled"].contains(&s)
                    }),
                    "workflowId" if endpoint.starts_with("workflows_") => v
                        .as_str()
                        .is_some_and(|s| !s.is_empty() && s.len() <= 128 && s != "." && s != ".."),
                    "sessionId" if endpoint.starts_with("workflows_") => {
                        v.as_str().is_some_and(|s| !s.is_empty() && s.len() <= 128)
                    }
                    "step" => v.as_str().is_some_and(|s| {
                        !s.is_empty()
                            && s.len() <= 128
                            && s.bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b"_.~-".contains(&b))
                    }),
                    "changes" => v.as_object().is_some_and(|o| !o.is_empty()),
                    "limit" => v.as_u64().is_some_and(|n| n > 0),
                    "lease" => v.as_u64().is_some_and(|n| (2..=300).contains(&n)),
                    "unreadOnly" => v.is_boolean(),
                    "agentId" if endpoint == "status" => v
                        .as_str()
                        .is_some_and(|s| !s.is_empty() && s.chars().count() <= 128),
                    "require" if endpoint == "status" => v
                        .as_str()
                        .is_some_and(|s| crate::diagnostics::REQUIREMENTS.contains(&s)),
                    "check" if endpoint == "status" => v.is_boolean(),
                    _ => v.as_str().is_some_and(|s| !s.trim().is_empty()),
                };
                if !valid {
                    return Err(invalid(&format!("Invalid {k}")));
                }
            }
            let diagnoses = args.keys().any(|k| ["agentId", "require", "check"].contains(&k.as_str()));
            if endpoint == "status" && diagnoses {
                if args.contains_key("project") || args.contains_key("since") {
                    return Err(invalid("project and since do not combine with agentId, require or check"));
                }
                let value = crate::diagnostics::diagnose(
                    args.get("agentId").and_then(Value::as_str),
                    args.get("require").and_then(Value::as_str),
                    args.get("check").and_then(Value::as_bool).unwrap_or(false),
                );
                return Ok(json!({"content":[{"type":"text","text":value.to_string()}],"structuredContent":value}));
            }
            if endpoint.starts_with("workflows_") {
                return workflow_call(endpoint, args);
            }
            let inbox = ["peek", "claim", "ack", "release"].contains(&endpoint);
            let proposal = endpoint == "proposals";
            let mut path = if proposal {
                "/v1/delegation/proposals".into()
            } else if endpoint == "policy_history" {
                "/v1/delegation/history".into()
            } else if inbox {
                format!("/v1/inbox/{endpoint}")
            } else if endpoint == "status" {
                "/v1/status".into()
            } else {
                format!("/v1/history/{endpoint}")
            };
            if !inbox && !proposal && !args.is_empty() {
                let mut q = url::form_urlencoded::Serializer::new(String::new());
                for (k, v) in args {
                    q.append_pair(
                        k,
                        &v.as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| v.to_string()),
                    );
                }
                path.push('?');
                path.push_str(&q.finish());
            }
            let body = Value::Object(args.clone());
            let value = match crate::client::request(
                if inbox || proposal { "POST" } else { "GET" },
                &path,
                if inbox || proposal { Some(&body) } else { None },
            ) {
                Ok(v) => v,
                Err(e) => return Ok(e.tool_result()),
            };
            Ok(
                json!({"content":[{"type":"text","text":value.to_string()}],"structuredContent":value}),
            )
        }
        "resources/list" => {
            if r["params"].get("cursor").is_some() {
                return Err(invalid("No further page"));
            }
            Ok(json!({"resources":[]}))
        }
        "resources/templates/list" => crate::mcp::task_resources::templates(r),
        "resources/read" => crate::mcp::task_resources::read(r),
        _ => Err((-32601, "Method not found".into())),
    }
}
fn workflow_call(
    endpoint: &str,
    args: &serde_json::Map<String, Value>,
) -> Result<Value, (i32, String)> {
    let encode = |s: &str| url::form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>();
    let mut selectors = url::form_urlencoded::Serializer::new(String::new());
    if endpoint == "workflows_list" {
        for (k, v) in args {
            selectors.append_pair(
                k,
                &v.as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| v.to_string()),
            );
        }
    } else {
        for k in ["view", "step"] {
            if let Some(v) = args.get(k).and_then(Value::as_str) {
                selectors.append_pair(k, v);
            }
        }
    }
    let query = selectors.finish();
    let path = if endpoint == "workflows_run" || endpoint == "workflows_list" {
        "/v1/workflows".to_owned()
    } else {
        format!(
            "/v1/workflows/{}",
            encode(args["workflowId"].as_str().unwrap())
        )
    };
    let path = if endpoint == "workflows_resume" {
        format!("{path}/resume")
    } else {
        path
    };
    let path = if query.is_empty() {
        path
    } else {
        format!("{path}?{query}")
    };
    let method = match endpoint {
        "workflows_run" | "workflows_resume" => "POST",
        "workflows_cancel" => "DELETE",
        _ => "GET",
    };
    let result = crate::client::request(
        method,
        &path,
        if method == "POST" {
            args.get("spec")
        } else {
            None
        },
    );
    let mut value = match result {
        Ok(v) => v,
        Err(e) => return Ok(e.tool_result()),
    };
    let wait = args
        .get(
            if endpoint == "workflows_run" || endpoint == "workflows_resume" {
                "waitMs"
            } else {
                "maxWaitMs"
            },
        )
        .and_then(Value::as_u64);
    if let Some(ms) = wait {
        let id = if endpoint == "workflows_run" {
            value["id"].as_str().unwrap_or("").to_owned()
        } else {
            args["workflowId"].as_str().unwrap().to_owned()
        };
        let start = std::time::Instant::now();
        // The relay's limit, not this process's: a wait above it is clamped, never raised.
        let max_wait = crate::client::request("GET", "/healthz", None)
            .ok()
            .and_then(|health| health["limits"]["maxWaitMs"].as_u64())
            .unwrap_or(600_000);
        let limit = ms.min(max_wait);
        while !id.is_empty()
            && matches!(value["status"].as_str(), Some("queued" | "running"))
            && start.elapsed().as_millis() < limit as u128
        {
            let remaining = limit
                .saturating_sub(start.elapsed().as_millis() as u64)
                .clamp(1, max_wait.clamp(1, 5000));
            let mut p = format!("/v1/workflows/{}?waitMs={remaining}", encode(&id));
            if !query.is_empty() {
                p.push('&');
                p.push_str(&query);
            }
            match crate::client::request("GET", &p, None) {
                Ok(v) => value = v,
                Err(e) => {
                    if endpoint == "workflows_run" || endpoint == "workflows_resume" {
                        if let Some(o) = value.as_object_mut() {
                            o.insert("waitFailed".into(), json!(true));
                            o.insert(
                                "waitError".into(),
                                json!(format!("{e}; call get_workflow with workflowId {id}")),
                            );
                        }
                        break;
                    }
                    return Ok(e.tool_result());
                }
            }
        }
        if matches!(value["status"].as_str(), Some("queued" | "running")) {
            crate::workflows::expire(&mut value, limit.min(start.elapsed().as_millis() as u64));
        }
        if let Some(o) = value.as_object_mut().filter(|_| ms > limit) {
            o.insert("waitMs".into(), json!(limit));
            o.insert("waitClamped".into(), json!(true));
        }
    }
    Ok(json!({"content":[{"type":"text","text":value.to_string()}],"structuredContent":value}))
}
fn valid_id(id: &Value) -> bool {
    id.is_null() || id.is_string() || id.is_number()
}
fn participant_tool(name: &str) -> bool {
    matches!(
        name,
        "get_team"
            | "get_team_inbox"
            | "get_team_requests"
            | "post_team_message"
            | "ack_team_delivery"
    )
}
/// The reply to one request, and what has to follow it on stdout.
fn respond(
    conn: &Arc<crate::mcp::task_resources::Connection>,
    r: &Value,
    owner: bool,
    participant: bool,
) -> (Value, crate::mcp::task_resources::Action) {
    let mut action = crate::mcp::task_resources::Action::None;
    let id = &r["id"];
    let method = r["method"].as_str().unwrap_or("");
    let modern_enabled = modern_enabled();
    let result = if method == "resources/subscribe" {
        match crate::mcp::task_resources::subscribe(conn, r) {
            Ok((value, next)) => {
                action = next;
                Ok(value)
            }
            Err(e) => Err(e),
        }
    } else if method == "resources/unsubscribe" {
        crate::mcp::task_resources::unsubscribe(conn, r)
    } else if method == "resources/templates/list" {
        crate::mcp::task_resources::templates(r)
    } else if method == "resources/read"
        && r["params"]["uri"]
            .as_str()
            .is_none_or(|uri| uri.starts_with("relay://tasks"))
    {
        crate::mcp::task_resources::read(r)
    } else {
        let listed = handle_context(&json!({"method":"tools/list"}), owner, participant).unwrap();
        let tools = listed["tools"].as_array().unwrap();
        match crate::mcp::skills::handle(r, tools, instructions(owner, participant)) {
            Some(result) => result,
            None => handle_context(r, owner, participant).map(|mut value| {
                if modern_enabled && crate::mcp::skills::modern(r) {
                    value["resultType"] = json!("complete");
                    value["_meta"] =
                        json!({"io.modelcontextprotocol/serverInfo":crate::mcp::skills::server_info()});
                }
                value
            }),
        }
    };
    let result = result.map(|mut value| {
        if modern_enabled
            && crate::mcp::skills::modern(r)
            && matches!(method, "resources/templates/list" | "resources/read")
        {
            value["ttlMs"] = json!(0);
            value["cacheScope"] = json!("private");
            value["resultType"] = json!("complete");
            value["_meta"] =
                json!({"io.modelcontextprotocol/serverInfo":crate::mcp::skills::server_info()});
        }
        value
    });
    let response = match result {
        Ok(v) => json!({"jsonrpc":"2.0","id":id,"result":v}),
        Err((code, message)) => {
            let mut error = json!({"code":code,"message":message});
            if code == -32022 {
                error["data"] = json!({"requested":r["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"],"supported":["2026-07-28"]});
            }
            json!({"jsonrpc":"2.0","id":id,"error":error})
        }
    };
    (response, action)
}
fn modern_enabled() -> bool {
    std::env::var("AGENT_RELAY_MCP_SKILLS").unwrap_or_else(|_| "1".into()) == "1"
}
/// Further calls wait their turn.
const WORKERS: usize = 32;
/// How long calls may still take to answer once stdin has ended.
const EOF_GRACE: Duration = Duration::from_secs(10);
const MAX_LINE: usize = 1024 * 1024;
/// The calls a client may still cancel, by request id, and whether it has. Only modern requests
/// are listed: a cancelled legacy call is still answered.
type Cancellable = Arc<Mutex<HashMap<String, bool>>>;

pub fn run(owner: bool, participant: bool) -> Result<(), String> {
    let conn = Arc::new(crate::mcp::task_resources::Connection::new());
    let cancellable = Cancellable::default();
    let (calls, queue) = mpsc::channel::<(Value, Option<String>)>();
    let queue = Arc::new(Mutex::new(queue));
    // Nothing is sent on this channel: it closes when the last worker is gone.
    let (working, finished) = mpsc::channel::<()>();
    for _ in 0..WORKERS {
        let (conn, cancellable) = (conn.clone(), cancellable.clone());
        let (queue, working) = (queue.clone(), working.clone());
        std::thread::spawn(move || {
            let _working = working;
            loop {
                let next = queue.lock().unwrap_or_else(|e| e.into_inner()).recv();
                let Ok((r, key)) = next else { break };
                let listed = || cancellable.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(key) = &key {
                    let mut listed = listed();
                    if listed.get(key) == Some(&true) {
                        listed.remove(key);
                        continue;
                    }
                }
                let (reply, _) = respond(&conn, &r, owner, participant);
                // Held over the write, so a cancellation is either seen here or came too late.
                let mut listed = key.as_ref().map(|_| listed());
                let cancelled = match (&mut listed, &key) {
                    (Some(listed), Some(key)) => listed.remove(key) == Some(true),
                    _ => false,
                };
                if !cancelled {
                    // A client that stopped reading gets no reply; end of stdin ends the session.
                    let _ = conn.write(&reply);
                }
            }
        });
    }
    drop(working);
    let stdin = io::stdin();
    let mut input = stdin.lock();
    loop {
        let mut buf = Vec::new();
        let n = (&mut input)
            .take(MAX_LINE as u64 + 1)
            .read_until(b'\n', &mut buf)
            .map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        if n > MAX_LINE {
            if !buf.ends_with(b"\n") {
                input.skip_until(b'\n').map_err(|e| e.to_string())?;
            }
            conn.write(&json!({"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"MCP input line too large"}}))?;
            continue;
        }
        if buf.iter().all(|b| b.is_ascii_whitespace()) {
            continue;
        }
        let r = match serde_json::from_slice::<Value>(&buf) {
            Ok(r) => r,
            Err(_) => {
                conn.write(&json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}))?;
                continue;
            }
        };
        if !r.is_object()
            || r["jsonrpc"] != "2.0"
            || !r["method"].is_string()
            || r.get("id").is_some_and(|id| !valid_id(id))
        {
            conn.write(&json!({"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"Invalid Request"}}))?;
            continue;
        }
        let Some(id) = r.get("id") else {
            if r["method"] == "notifications/cancelled" {
                let mut listed = cancellable.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(cancelled) = listed.get_mut(&r["params"]["requestId"].to_string()) {
                    *cancelled = true;
                }
            }
            continue;
        };
        let key = (modern_enabled()
            && crate::mcp::skills::modern(&r)
            && (id.is_string() || id.is_i64() || id.is_u64()))
        .then(|| id.to_string());
        if let Some(key) = &key {
            let mut listed = cancellable.lock().unwrap_or_else(|e| e.into_inner());
            if listed.contains_key(key) {
                drop(listed);
                conn.write(&json!({"jsonrpc":"2.0","id":id,"error":{"code":-32600,"message":"Duplicate in-flight request ID"}}))?;
                continue;
            }
            if r["method"] == "tools/call" {
                listed.insert(key.clone(), false);
            }
        }
        // Only tool calls can wait for long. Everything else is answered before the next line is
        // read, so `initialize` is done before anything that follows it.
        if r["method"] == "tools/call" {
            calls.send((r, key)).map_err(|e| e.to_string())?;
        } else {
            let (reply, action) = respond(&conn, &r, owner, participant);
            conn.write(&reply)?;
            crate::mcp::task_resources::emit(&conn, action);
        }
    }
    drop(calls);
    // Calls still running after this are cut off when the process exits.
    let _ = finished.recv_timeout(EOF_GRACE);
    conn.close();
    Ok(())
}
use std::io::Read;
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn workflow_tools_are_owner_only_and_validate_arguments() {
        let owner = handle(&json!({"method":"tools/list"}), true).unwrap();
        let worker = handle(&json!({"method":"tools/list"}), false).unwrap();
        for name in [
            "run_workflow",
            "get_workflow",
            "list_workflows",
            "cancel_workflow",
            "resume_workflow",
        ] {
            assert!(owner["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["name"] == name));
            assert!(!worker["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["name"] == name));
            assert_eq!(
                handle(
                    &json!({"method":"tools/call","params":{"name":name}}),
                    false
                )
                .unwrap_err()
                .0,
                -32602
            );
        }
        for (name, args) in [
            ("get_workflow", json!({"workflowId":"x","view":"bad"})),
            ("get_workflow", json!({"workflowId":"x","step":"bad/step"})),
            ("run_workflow", json!({"spec":{},"waitMs":0})),
            ("list_workflows", json!({"status":"bad"})),
            ("get_workflow", json!({"workflowId":".."})),
            ("resume_workflow", json!({"workflowId":"."})),
        ] {
            assert_eq!(
                handle(
                    &json!({"method":"tools/call","params":{"name":name,"arguments":args}}),
                    true
                )
                .unwrap_err()
                .0,
                -32602
            );
        }
    }
    #[test]
    fn get_relay_status_diagnostic_args_are_validated() {
        let schema = tool("get_relay_status")["inputSchema"]["properties"].clone();
        assert_eq!(schema["agentId"]["maxLength"], 128);
        assert_eq!(schema["require"]["enum"], json!(["readOnly", "resume", "steer", "teamMessaging"]));
        assert_eq!(schema["check"]["type"], "boolean");
        for args in [
            json!({"agentId": 7}),
            json!({"agentId": ""}),
            json!({"agentId": "x".repeat(129)}),
            json!({"require": "bogus"}),
            json!({"require": 3}),
            json!({"check": "yes"}),
            json!({"agentId": "echo", "bogus": 1}),
        ] {
            assert_eq!(
                handle(&json!({"method":"tools/call","params":{"name":"get_relay_status","arguments":args}}), true).unwrap_err().0,
                -32602,
                "{args}"
            );
        }
    }
    #[test]
    fn schemas_are_closed() {
        for n in ["get_inbox", "get_task_history"] {
            assert_eq!(tool(n)["inputSchema"]["additionalProperties"], false)
        }
    }
    #[test]
    fn request_ids_are_scalar() {
        for id in [json!(true), json!([]), json!({})] {
            assert!(!valid_id(&id));
        }
        for id in [json!(null), json!(1), json!("id")] {
            assert!(valid_id(&id));
        }
    }
    #[test]
    fn rejects_unknown_args() {
        assert_eq!(handle(&json!({"method":"tools/call","params":{"name":"get_inbox","arguments":{"recipient":"x","bad":1}}}), true).unwrap_err().0,-32602)
    }
    #[test]
    fn participants_only_see_and_call_five_team_tools() {
        let listed = handle_context(&json!({"method":"tools/list"}), false, true).unwrap();
        let names: Vec<_> = listed["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(names.len(), 5);
        for name in [
            "get_team",
            "get_team_inbox",
            "get_team_requests",
            "post_team_message",
            "ack_team_delivery",
        ] {
            assert!(names.contains(&name));
        }
        for name in ["delegate", "list_agents", "create_team", "get_team_summary"] {
            assert_eq!(
                handle_context(
                    &json!({"method":"tools/call","params":{"name":name}}),
                    false,
                    true
                )
                .unwrap_err()
                .0,
                -32602
            );
        }
    }
    #[test]
    fn workers_only_see_and_call_task_tools() {
        let listed = handle(&json!({"method":"tools/list"}), false).unwrap();
        let tools = listed["tools"].as_array().unwrap();
        assert!(!tools.iter().any(|t| t["name"] == "get_usage_summary"));
        for name in ["get_usage_summary", "get_relay_status"] {
            let result = handle(
                &json!({"method":"tools/call","params":{"name":name,"arguments":{}}}),
                false,
            );
            assert_eq!(result.unwrap_err().0, -32602);
        }
    }

    /// Expected MCP catalog and dispatch access by caller role:
    /// - Owner (owner=true, participant=false): core owner tools, all team tools,
    ///   owner_tools, artifact_tools, task tools and decision tools.
    /// - Participant (owner=false, participant=true): only the 5 participant team tools
    ///   (get_team, get_team_inbox, get_team_requests, post_team_message, ack_team_delivery);
    ///   every other owner tool is hidden from tools/list and rejected on direct tools/call
    ///   with -32602 ("Unknown tool").
    /// - Task-scoped worker (owner=false, participant=false): only crate::tasks::cli::tools()
    ///   and request_decision;
    ///   every other owner tool is hidden from tools/list and rejected on direct tools/call
    ///   with -32602 ("Unknown tool").
    #[test]
    fn role_matrix_catalog_and_dispatch_stay_in_sync() {
        let names_of = |owner: bool, participant: bool| -> std::collections::BTreeSet<String> {
            handle_context(&json!({"method":"tools/list"}), owner, participant)
                .unwrap()["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["name"].as_str().unwrap().to_owned())
                .collect()
        };

        let owner_names = names_of(true, false);
        let participant_names = names_of(false, true);
        let worker_names = names_of(false, false);

        let expected_participant: std::collections::BTreeSet<String> = [
            "get_team",
            "get_team_inbox",
            "get_team_requests",
            "post_team_message",
            "ack_team_delivery",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let expected_worker: std::collections::BTreeSet<String> = crate::tasks::cli::tools()
            .into_iter()
            .map(|t| t["name"].as_str().unwrap().to_owned())
            .chain(["request_decision".to_owned()])
            .collect();

        assert_eq!(participant_names, expected_participant);
        assert_eq!(worker_names, expected_worker);
        assert!(expected_participant.is_subset(&owner_names));
        assert!(expected_worker.is_subset(&owner_names));
        assert!(participant_names.is_disjoint(&worker_names));

        // Representative owner-only tools across every category must be present for owner.
        for name in [
            "get_relay_status",
            "run_workflow",
            "get_usage_summary",
            "get_inbox",
            "create_team",
            "close_team",
            "list_sessions",
            "create_session",
            "publish_artifact",
            "settle_decision",
        ] {
            assert!(owner_names.contains(name), "owner missing {name}");
        }

        // Every tool hidden from a participant or task-scoped worker must fail direct dispatch
        // with -32602 ("Unknown tool").
        for name in owner_names.difference(&participant_names) {
            let err = handle_context(
                &json!({"method":"tools/call","params":{"name":name,"arguments":{}}}),
                false,
                true,
            )
            .unwrap_err();
            assert_eq!(err, (-32602, "Unknown tool".into()), "participant direct call {name}");
        }
        for name in owner_names.difference(&worker_names) {
            let err = handle_context(
                &json!({"method":"tools/call","params":{"name":name,"arguments":{}}}),
                false,
                false,
            )
            .unwrap_err();
            assert_eq!(err, (-32602, "Unknown tool".into()), "worker direct call {name}");
        }
    }
}
