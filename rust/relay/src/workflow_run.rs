use crate::engine::Engine;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

fn parse_rfc3339_ms(s: Option<&str>) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(s?).ok().map(|dt| dt.timestamp_millis())
}

fn summarize_step_timings(tasks: &[(u16, Value)]) -> Value {
    let mut queue_ms: u64 = 0;
    let mut runtime_ms: u64 = 0;
    let mut has_queue = false;
    let mut has_runtime = false;
    let now_ms = chrono::Utc::now().timestamp_millis();
    for (_, t) in tasks {
        let created = parse_rfc3339_ms(t["createdAt"].as_str());
        let started = parse_rfc3339_ms(t["startedAt"].as_str());
        let finished = parse_rfc3339_ms(t["finishedAt"].as_str());
        if let (Some(c), Some(s)) = (created, started) {
            queue_ms = queue_ms.saturating_add(s.saturating_sub(c).max(0) as u64);
            has_queue = true;
        }
        if let Some(s) = started {
            let end = finished.unwrap_or(now_ms);
            runtime_ms = runtime_ms.saturating_add(end.saturating_sub(s).max(0) as u64);
            has_runtime = true;
        }
    }
    json!({
        "queueMs": if has_queue { json!(queue_ms) } else { Value::Null },
        "runtimeMs": if has_runtime { json!(runtime_ms) } else { Value::Null },
    })
}

fn summarize_step_usage(tasks: &[(u16, Value)]) -> Value {
    let mut input_tokens: u64 = 0;
    let mut output_tokens: u64 = 0;
    let mut total_tokens: u64 = 0;
    let mut has_total = false;
    let mut cost_usd: f64 = 0.0;
    let mut has_cost = false;
    let mut reported: usize = 0;
    for (_, t) in tasks {
        let Some(u) = t.get("usage").and_then(Value::as_object) else {
            continue;
        };
        if u.is_empty() {
            continue;
        }
        reported += 1;
        let inp = u.get("inputTokens").and_then(Value::as_u64).unwrap_or(0);
        let out = u.get("outputTokens").and_then(Value::as_u64).unwrap_or(0);
        input_tokens = input_tokens.saturating_add(inp);
        output_tokens = output_tokens.saturating_add(out);
        if let Some(tot) = u.get("totalTokens").and_then(Value::as_u64) {
            total_tokens = total_tokens.saturating_add(tot);
            has_total = true;
        } else {
            total_tokens = total_tokens.saturating_add(inp.saturating_add(out));
            if u.contains_key("inputTokens") || u.contains_key("outputTokens") {
                has_total = true;
            }
        }
        if let Some(c) = u.get("costUsd").and_then(Value::as_f64) {
            cost_usd += c;
            has_cost = true;
        }
    }
    if reported == 0 {
        return json!({
            "available": false,
            "reason": "provider_usage_unavailable",
        });
    }
    let mut out = json!({
        "available": true,
        "inputTokens": input_tokens,
        "outputTokens": output_tokens,
        "totalTokens": if has_total { json!(total_tokens) } else { json!(input_tokens.saturating_add(output_tokens)) },
        "reportedByTasks": reported,
        "totalTasks": tasks.len(),
    });
    if has_cost {
        out["costUsd"] = json!(cost_usd);
    }
    out
}

fn sample_step_resources(engine: &Engine, tasks: &[(u16, Value)], prev: &Value) -> Value {
    let mut total_rss: u64 = 0;
    let mut total_cpu: f64 = 0.0;
    let mut has_cpu = false;
    let mut sampled: usize = 0;
    let mut sampled_at = Value::Null;
    for (_, t) in tasks {
        let Some(tid) = t["id"].as_str() else { continue };
        if let Some(r) = engine.sample_task_resources(tid) {
            sampled += 1;
            total_rss = total_rss.saturating_add(r["rssBytes"].as_u64().unwrap_or(0));
            if let Some(c) = r["cpuSeconds"].as_f64() {
                total_cpu += c;
                has_cpu = true;
            }
            sampled_at = r["sampledAt"].clone();
        }
    }
    let prev_peak = prev["peakRssBytes"].as_u64().unwrap_or(0);
    if sampled > 0 {
        let peak = prev_peak.max(total_rss);
        json!({
            "available": true,
            "rssBytes": total_rss,
            "peakRssBytes": peak,
            "cpuSeconds": if has_cpu { json!(total_cpu) } else { Value::Null },
            "sampledAt": sampled_at,
        })
    } else if prev["available"] == true {
        prev.clone()
    } else {
        json!({
            "available": false,
            "reason": "process_metrics_unavailable",
        })
    }
}

fn stamp() -> String {
    chrono::Utc::now().to_rfc3339()
}
fn terminal(s: &str) -> bool {
    matches!(s, "completed" | "failed" | "skipped" | "cancelled")
}
fn task_terminal(s: &str) -> bool {
    matches!(s, "completed" | "failed" | "timed_out" | "cancelled")
}
fn save(run: &Arc<Mutex<Value>>, f: impl FnOnce(&mut Value)) -> bool {
    let mut v = run.lock().unwrap();
    if v["status"] == "cancelled" || v["_cancel"] == true {
        return false;
    }
    f(&mut v);
    let _ = crate::workflows::persist(&v);
    true
}
/// Acquire independent dependency holds (#872) for a step about to run:
/// for each completed `needs` step, hold every task output object recorded
/// on it (`outputObjectId`, present only when the persistent output store
/// published it). Holds protect the exact immutable object version from
/// cleanup until this step finishes; they grant no read access, and the
/// step's rendered input still comes from the workflow record as before.
/// No-op when the output store is transient/off, so existing behavior is
/// unchanged there. Returns JSON entries to persist as `_outputDeps`.
fn acquire_step_holds(engine: &Arc<Engine>, workflow_id: &str, step: &Value, steps: &[Value]) -> Vec<Value> {
    if !engine.output_store().is_persistent() {
        return Vec::new();
    }
    let step_id = step["id"].as_str().unwrap_or("");
    let mut out: Vec<Value> = Vec::new();
    for dep_id in step["needs"].as_array().into_iter().flatten() {
        let Some(dep) = steps.iter().find(|s| s["id"] == *dep_id) else { continue };
        if dep["status"] != "completed" {
            continue;
        }
        for task_id in dep["taskIds"].as_array().into_iter().flatten() {
            let Some(task_id) = task_id.as_str() else { continue };
            let (_, task) = engine.route("GET", &format!("/v1/tasks/{task_id}"), &BTreeMap::new(), Value::Null, None);
            let Some(object_id) = task["outputObjectId"].as_str() else { continue };
            match engine.output_store().acquire_dependency_hold(workflow_id, step_id, object_id) {
                Ok(h) => {
                    let mut entry = h.to_json();
                    entry["fromStep"] = dep_id.clone();
                    if !out.iter().any(|e| e["objectId"] == object_id && e["fromStep"] == *dep_id) {
                        out.push(entry);
                    }
                }
                Err(e) => eprintln!("relay: dependency hold for workflow {workflow_id} step {step_id} object {object_id} failed: {e}"),
            }
        }
    }
    out
}
/// Re-establish holds persisted in `_outputDeps` (restart recovery). Holds
/// are idempotent per (workflow, step, object); acquiring one never
/// resurrects an expired reference — reads still check expiry at access.
fn reacquire_persisted_holds(engine: &Arc<Engine>, workflow_id: &str, step: &Value) {
    if !engine.output_store().is_persistent() {
        return;
    }
    let step_id = step["id"].as_str().unwrap_or("");
    for entry in step["_outputDeps"].as_array().into_iter().flatten() {
        if let Some(object_id) = entry["objectId"].as_str() {
            if let Err(e) = engine.output_store().acquire_dependency_hold(workflow_id, step_id, object_id) {
                eprintln!("relay: re-acquiring dependency hold for workflow {workflow_id} step {step_id} failed: {e}");
            }
        }
    }
}
fn release_step_holds(engine: &Arc<Engine>, workflow_id: &str, step_id: &str) {
    if engine.output_store().is_persistent() {
        let _ = engine.output_store().release_dependency_holds_for_step(workflow_id, step_id);
    }
}
fn release_workflow_holds(engine: &Arc<Engine>, workflow_id: &str) {
    if engine.output_store().is_persistent() {
        let _ = engine.output_store().release_dependency_holds_for_workflow(workflow_id);
    }
}
fn cancel(engine: &Arc<Engine>, ids: &[Value]) {
    for id in ids {
        if let Some(id) = id.as_str() {
            engine.route(
                "DELETE",
                &format!("/v1/tasks/{id}"),
                &BTreeMap::new(),
                Value::Null,
                None,
            );
        }
    }
}

pub fn run(engine: Arc<Engine>, run: Arc<Mutex<Value>>) {
    save(&run, |v| {
        if v["status"] != "cancelled" {
            v["status"] = json!("running");
            v["startedAt"] = json!(stamp());
        }
    });
    loop {
        let snapshot = run.lock().unwrap().clone();
        let steps = snapshot["steps"].as_array().cloned().unwrap_or_default();
        if snapshot["_persistence_failed"] == true {
            for s in &steps {
                cancel(
                    &engine,
                    s["_current"].as_array().map(Vec::as_slice).unwrap_or(&[]),
                );
            }
            release_workflow_holds(&engine, snapshot["id"].as_str().unwrap_or(""));
            return;
        }
        if snapshot["status"] == "cancelled" || snapshot["_cancel"] == true {
            for s in &steps {
                cancel(
                    &engine,
                    s["_current"].as_array().map(Vec::as_slice).unwrap_or(&[]),
                );
            }
            {
                let mut v = run.lock().unwrap();
                for s in v["steps"].as_array_mut().unwrap() {
                    if !terminal(s["status"].as_str().unwrap_or("")) {
                        s["status"] = json!("cancelled");
                        s["error"] = json!("workflow_cancelled");
                        s["finishedAt"] = json!(stamp());
                    }
                }
                v["finishedAt"] = json!(stamp());
                v["status"] = json!("cancelled");
                let _ = crate::workflows::persist(&v);
            }
            release_workflow_holds(&engine, snapshot["id"].as_str().unwrap_or(""));
            return;
        }
        if steps
            .iter()
            .all(|s| terminal(s["status"].as_str().unwrap_or("")))
        {
            save(&run, |v| {
                let ss = v["steps"].as_array().unwrap();
                let culprit = ss
                    .iter()
                    .find(|s| s["status"] == "failed")
                    .or_else(|| ss.iter().find(|s| s["status"] == "skipped"));
                let status = if ss.iter().any(|s| s["status"] == "cancelled") {
                    "cancelled"
                } else if culprit.is_some() {
                    "failed"
                } else {
                    "completed"
                };
                let error = culprit.map(|s| {
                    format!(
                        "step {} {}{}",
                        s["id"].as_str().unwrap_or(""),
                        s["status"].as_str().unwrap_or(""),
                        s["error"]
                            .as_str()
                            .map(|e| format!(": {e}"))
                            .unwrap_or_default()
                    )
                });
                v["status"] = json!(status);
                if let Some(e) = error {
                    v["error"] = json!(e);
                }
                v["finishedAt"] = json!(stamp());
            });
            release_workflow_holds(&engine, snapshot["id"].as_str().unwrap_or(""));
            return;
        }
        for (i, step) in steps.iter().enumerate() {
            let status = step["status"].as_str().unwrap_or("pending");
            if status == "pending" || status == "ready" || status == "waiting_pressure" {
                let deps: Vec<_> = step["needs"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|d| steps.iter().find(|s| s["id"] == *d))
                    .collect();
                let any = step["needsPolicy"] == "any";
                let ready = if any {
                    deps.iter()
                        .all(|d| terminal(d["status"].as_str().unwrap_or("")))
                        && deps.iter().any(|d| d["status"] == "completed")
                } else {
                    deps.iter().all(|d| d["status"] == "completed")
                };
                let skip = if any {
                    deps.iter()
                        .all(|d| terminal(d["status"].as_str().unwrap_or("")))
                        && !ready
                } else {
                    deps.iter().any(|d| {
                        matches!(
                            d["status"].as_str().unwrap_or(""),
                            "failed" | "skipped" | "cancelled"
                        )
                    })
                };
                if skip {
                    save(&run, |v| {
                        v["steps"][i]["status"] = json!("skipped");
                        v["steps"][i]["error"] = json!("dependency_not_completed");
                        v["steps"][i]["waitReason"] = Value::Null;
                        v["steps"][i]["waitDetail"] = Value::Null;
                    });
                    release_step_holds(&engine, snapshot["id"].as_str().unwrap_or(""), step["id"].as_str().unwrap_or(""));
                    continue;
                }
                if !ready {
                    continue;
                }
                if let Some(max_p) = snapshot["maxPressure"].as_str() {
                    let reading = crate::pressure::snapshot();
                    if crate::pressure::exceeds_threshold(&reading, max_p) {
                        let detail = json!({
                            "maxPressure": max_p,
                            "verdict": reading["verdict"],
                            "reasons": reading["reasons"],
                            "sampledAt": reading["sampledAt"],
                        });
                        let changed = status != "waiting_pressure"
                            || step["waitDetail"]["verdict"] != detail["verdict"]
                            || step["waitDetail"]["reasons"] != detail["reasons"];
                        if changed {
                            save(&run, |v| {
                                v["steps"][i]["status"] = json!("waiting_pressure");
                                v["steps"][i]["waitReason"] = json!("host_pressure");
                                v["steps"][i]["waitDetail"] = detail;
                            });
                        }
                        continue;
                    }
                }
                // Preserve independent holds on completed needs' outputs
                // before this step runs (#872); persisted in _outputDeps.
                let hold_entries = acquire_step_holds(&engine, snapshot["id"].as_str().unwrap_or(""), step, &steps);
                let items = step["foreach"]
                    .as_array()
                    .cloned()
                    .unwrap_or_else(|| vec![Value::Null]);
                let mut ids = Vec::new();
                let mut error = None;
                for (index, item) in items.iter().enumerate() {
                    {
                        let current = run.lock().unwrap();
                        if current["status"] == "cancelled"
                            || current["_cancel"] == true
                            || current["_persistence_failed"] == true
                        {
                            error = Some("workflow_cancelled".to_string());
                            break;
                        }
                    }
                    let input = match crate::workflow_spec::render(
                        step["input"].as_str().unwrap_or(""),
                        &steps,
                        item.as_str(),
                        index,
                        any,
                    ) {
                        Ok(s) => s,
                        Err(e) => {
                            error = Some(format!("unresolved template reference: {e}"));
                            break;
                        }
                    };
                    let mut body = json!({"agentId":step["agentId"],"input":input,"sessionId":snapshot["sessionId"]});
                    for key in ["timeoutMs", "cwd", "options", "readOnly"] {
                        if !step[key].is_null() {
                            body[key] = step[key].clone();
                        }
                    }
                    let (code, result) = engine.submit_step(
                        body,
                        snapshot["id"].as_str().unwrap_or(""),
                        step["id"].as_str().unwrap_or(""),
                    );
                    if code != 200 && code != 202 {
                        // Keeps the refusal's code, so the caller sees which rule refused it.
                        let code = result["error"].as_str().unwrap_or("");
                        let message = result["message"].as_str().unwrap_or(code);
                        error = Some(if message.contains(code) {
                            message.to_string()
                        } else {
                            format!("{code}: {message}")
                        });
                        break;
                    }
                    ids.push(result["id"].clone());
                }
                if error.is_some() {
                    cancel(&engine, &ids);
                }
                let cancel_ids = ids.clone();
                let accepted = save(&run, |v| {
                    let s = &mut v["steps"][i];
                    if s["startedAt"].is_null() {
                        s["startedAt"] = json!(stamp());
                    }
                    if let Some(e) = error {
                        s["status"] = json!("failed");
                        s["error"] = json!(e);
                        s["finishedAt"] = json!(stamp());
                    } else {
                        s["status"] = json!("running");
                        s["waitReason"] = Value::Null;
                        s["waitDetail"] = Value::Null;
                        s["attempts"] = json!(s["attempts"].as_u64().unwrap_or(0) + 1);
                        if !s["taskIds"].is_array() {
                            s["taskIds"] = json!([]);
                        }
                        s["taskIds"].as_array_mut().unwrap().extend(ids.clone());
                        s["_current"] = json!(ids);
                        if !hold_entries.is_empty() {
                            if !s["_outputDeps"].is_array() {
                                s["_outputDeps"] = json!([]);
                            }
                            let arr = s["_outputDeps"].as_array_mut().unwrap();
                            for e in &hold_entries {
                                if !arr.iter().any(|x| x["objectId"] == e["objectId"] && x["fromStep"] == e["fromStep"]) {
                                    arr.push(e.clone());
                                }
                            }
                        }
                        if !s["attemptTimes"].is_array() {
                            s["attemptTimes"] = json!([]);
                        }
                        s["attemptTimes"]
                            .as_array_mut()
                            .unwrap()
                            .push(json!({"startedAt":stamp(),"finishedAt":null}));
                    }
                });
                if !accepted {
                    cancel(&engine, &cancel_ids);
                }
            } else if status == "running" {
                // Recovery: re-establish persisted dependency holds.
                reacquire_persisted_holds(&engine, snapshot["id"].as_str().unwrap_or(""), step);
                let ids = step["_current"].as_array().cloned().unwrap_or_default();
                let tasks: Vec<_> = ids
                    .iter()
                    .map(|id| {
                        engine.route(
                            "GET",
                            &format!("/v1/tasks/{}", id.as_str().unwrap_or("")),
                            &BTreeMap::new(),
                            Value::Null,
                            None,
                        )
                    })
                    .collect();
                if tasks.iter().any(|(code, _)| *code != 200) || tasks.is_empty() {
                    save(&run, |v| {
                        v["steps"][i]["status"] = json!("failed");
                        v["steps"][i]["error"] = json!("task_evicted_from_the_relay_store");
                    });
                    continue;
                }
                let sampled_res = sample_step_resources(&engine, &tasks, &step["resources"]);
                let timings_now = summarize_step_timings(&tasks);
                let completed_tasks = tasks
                    .iter()
                    .filter(|(_, t)| task_terminal(t["status"].as_str().unwrap_or("")))
                    .count();
                let active_tasks = tasks.len().saturating_sub(completed_tasks);
                if active_tasks > 0 {
                    let progress = json!({
                        "phase": "running",
                        "activeTasks": active_tasks,
                        "completedTasks": completed_tasks,
                        "totalTasks": tasks.len(),
                        "updatedAt": stamp(),
                    });
                    save(&run, |v| {
                        let s = &mut v["steps"][i];
                        s["lastProgress"] = progress;
                        s["timings"] = timings_now;
                        if sampled_res["available"] == true {
                            s["resources"] = sampled_res;
                        }
                    });
                    continue;
                }
                let final_usage = summarize_step_usage(&tasks);
                save(&run, |v| {
                    let s = &mut v["steps"][i];
                    let failure = tasks.iter().find(|(_, t)| {
                        matches!(t["status"].as_str().unwrap_or(""), "failed" | "timed_out")
                    });
                    let retries = s["_retries"].as_u64().unwrap_or(0);
                    if let Some((_, t)) = failure {
                        if retries < s["retries"].as_u64().unwrap_or(0).min(5) {
                            s["_retries"] = json!(retries + 1);
                            s["status"] = json!("ready");
                        } else {
                            s["status"] = json!("failed");
                            s["error"] = t["error"].clone();
                            s["errorDetail"] = t["error"].clone();
                        }
                    } else if tasks.iter().any(|(_, t)| t["status"] == "cancelled") {
                        s["status"] = json!("cancelled");
                        s["error"] = json!("task_cancelled");
                    } else {
                        let outputs: Vec<String> = tasks
                            .iter()
                            .map(|(_, t)| t["output"].as_str().unwrap_or("").to_string())
                            .collect();
                        let output = if s["foreach"].is_array() {
                            serde_json::to_string(&outputs).unwrap()
                        } else {
                            outputs[0].clone()
                        };
                        s["output"] = json!(output);
                        let fail = s["failIfOutputMatches"]
                            .as_str()
                            .and_then(|p| regex::Regex::new(p).ok())
                            .map(|r| outputs.iter().any(|o| r.is_match(o)))
                            .unwrap_or(false);
                        if fail {
                            s["status"] = json!("failed");
                            s["error"] = json!("output_matched_fail_pattern");
                        } else if let Some(p) = s["repeat"]["untilOutputMatches"].as_str() {
                            if !regex::Regex::new(p)
                                .map(|r| r.is_match(&output))
                                .unwrap_or(false)
                            {
                                if s["attempts"].as_u64().unwrap_or(0)
                                    < s["repeat"]["max"].as_u64().unwrap_or(0)
                                {
                                    s["status"] = json!("ready");
                                } else {
                                    s["status"] = json!("failed");
                                    s["error"] = json!("repeat_limit_reached");
                                }
                            } else {
                                s["status"] = json!("completed");
                            }
                        } else {
                            s["status"] = json!("completed");
                        }
                    }
                    if let Some(last) = s["attemptTimes"].as_array_mut().and_then(|a| a.last_mut())
                    {
                        last["finishedAt"] = json!(stamp());
                    }
                    s["timings"] = timings_now;
                    s["usage"] = final_usage;
                    s["resources"] = sampled_res;
                    s["lastProgress"] = json!({
                        "phase": s["status"],
                        "activeTasks": 0,
                        "completedTasks": tasks.len(),
                        "totalTasks": tasks.len(),
                        "updatedAt": stamp(),
                    });
                    if terminal(s["status"].as_str().unwrap_or("")) {
                        s["finishedAt"] = json!(stamp());
                    }
                });
                // A finished step releases its incoming dependency holds;
                // downstream steps acquire their own when they start.
                let now_terminal = {
                    let cur = run.lock().unwrap();
                    terminal(cur["steps"][i]["status"].as_str().unwrap_or(""))
                };
                if now_terminal {
                    release_step_holds(&engine, snapshot["id"].as_str().unwrap_or(""), step["id"].as_str().unwrap_or(""));
                }
            }
        }
        thread::sleep(Duration::from_millis(100));
    }
}
