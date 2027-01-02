use crate::{decisions, tasks::engine::Engine};
use chrono::{DateTime, Duration, Local, SecondsFormat, Utc};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
};

pub(crate) const WINDOW: &str = "72h";
const LISTED: usize = 10;
const TEXT_LIMIT: usize = 200;
const WIDTH: usize = 80;
const LINES_KEPT: usize = 30;
const ANSWERS_SHOWN: usize = 20;
const ENDED_WORK: &str = "narrow with --project or --since, or see agent-relay history tasks";
const HEADINGS: [(&str, &str, &str); 5] = [
    ("needsYou", "Needs you", "narrow with --project, or settle some of these first"),
    ("stuck", "Stuck", ENDED_WORK),
    ("running", "Running", "narrow with --project, or see agent-relay history tasks --status running (or queued)"),
    ("done", "Done", ENDED_WORK),
    ("decided", "Decided", "narrow with --project or --since"),
];
const WITHIN_THE_WINDOW: [&str; 3] = ["stuck", "done", "decided"];
const STEP_CODES: [&str; 5] = [
    "workflow_cancelled",
    "dependency_not_completed",
    "task_evicted_from_the_relay_store",
    "output_matched_fail_pattern",
    "repeat_limit_reached",
];

struct Scope {
    since: DateTime<Utc>,
    projects: Option<Vec<String>>,
}

#[derive(Default)]
struct Group {
    count: usize,
    items: Vec<Value>,
}

impl Group {
    fn add(&mut self, scope: &Scope, item: Value) {
        if scope.projects.as_ref().is_none_or(|projects| projects.iter().any(|id| item["project"] == *id)) {
            self.count += 1;
            self.items.push(item);
        }
    }

    fn listed(mut self, field: &str, names: &HashMap<String, String>) -> Value {
        self.items.sort_by(|a, b| b["at"].as_str().cmp(&a["at"].as_str()));
        if field == "needsYou" {
            self.items.reverse();
        }
        self.items.truncate(LISTED);
        for item in &mut self.items {
            if let Some(id) = item["project"].as_str() {
                item["project"] = json!({"id": id, "name": names.get(id).map_or(id, String::as_str)});
            }
        }
        json!({"count": self.count, "items": self.items})
    }
}

#[derive(Default)]
struct Teams {
    names: HashMap<String, String>,
    waiting: Vec<Value>,
    decided: Vec<Value>,
    blocked: Vec<Value>,
    settled: Vec<String>,
}

fn item(kind: &str, id: &str, project: Value, agent: Value, at: String) -> Value {
    json!({"kind": kind, "id": id, "project": project, "agent": agent, "at": at})
}

fn set(item: &mut Value, field: &str, text: Option<&str>) {
    if let Some(text) = text {
        item[field] = json!(one_line(text, TEXT_LIMIT));
    }
}

fn one_line(text: &str, limit: usize) -> String {
    let words: Vec<&str> = text.split(|c: char| c.is_whitespace() || c.is_control()).filter(|word| !word.is_empty()).collect();
    cut(&words.join(" "), limit)
}

pub(crate) fn cut(text: &str, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        Some(_) => text.chars().take(limit - 1).chain(['…']).collect(),
        None => text.to_owned(),
    }
}

fn utc(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub(crate) fn epoch(seconds: f64) -> String {
    utc(DateTime::from_timestamp_millis((seconds * 1000.0) as i64).unwrap_or_default())
}

fn recorded(at: &str) -> String {
    at.parse().map_or_else(|_| at.to_owned(), utc)
}

fn since(span: &str) -> Option<DateTime<Utc>> {
    let (amount, unit) = span.split_at_checked(span.len().checked_sub(1)?)?;
    let amount = amount.parse().ok().filter(|amount| *amount > 0)?;
    let span = match unit {
        "m" => Duration::try_minutes(amount),
        "h" => Duration::try_hours(amount),
        "d" => Duration::try_days(amount),
        _ => None,
    }?;
    Utc::now().checked_sub_signed(span)
}

fn team_items(db: &Connection, sql: &str, params: impl rusqlite::Params, projects: &HashMap<String, String>) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = db.prepare(sql)?;
    let rows = stmt.query_map(params, |r| {
        let (kind, id, run): (String, String, String) = (r.get(0)?, r.get(1)?, r.get(2)?);
        let mut found = item(&kind, &id, json!(projects.get(&run)), json!(r.get::<_, Option<String>>(3)?), epoch(r.get(4)?));
        found["teamId"] = json!(run);
        if let Some(title) = r.get::<_, Option<String>>(5)? {
            found["title"] = json!(one_line(&title, TEXT_LIMIT));
        }
        for (column, field) in [(6, "why"), (7, "next")] {
            set(&mut found, field, r.get::<_, Option<String>>(column)?.as_deref());
        }
        Ok(found)
    })?;
    rows.collect()
}

pub(crate) fn question(found: &Value) -> Value {
    let text = |field: &str| found[field].as_str();
    let at = text("answeredAt").or(text("askedAt")).unwrap_or("").to_owned();
    let mut item = item("question", text("id").unwrap_or(""), found["project"].clone(), found["askedBy"].clone(), at);
    item["title"] = json!(cut(text("question").unwrap_or(""), decisions::TEXT_LIMIT));
    if found["teamId"].is_string() {
        item["teamId"] = found["teamId"].clone();
    }
    if let Some(answer) = text("answer") {
        item["answer"] = json!(cut(answer, decisions::TEXT_LIMIT));
        if let Some(agent) = text("recordedBy").filter(|by| *by != "owner") {
            item["reportedBy"] = json!(agent);
        }
        for field in ["source", "interpretation"].into_iter().filter(|field| found[field].is_string()) {
            item[field] = found[field].clone();
        }
    } else if found["references"].is_array() {
        item["references"] = found["references"].clone();
    }
    if found["choices"].as_array().is_some_and(|choices| !choices.is_empty()) {
        item["choices"] = found["choices"].clone();
    }
    if found["revision"].is_u64() {
        item["revision"] = found["revision"].clone();
    }
    item
}

fn questions(db: &Connection, filter: &str, params: impl rusqlite::Params) -> rusqlite::Result<Vec<Value>> {
    let found = decisions::read(db, filter, params)?;
    Ok(found
        .iter()
        .map(|found| {
            let mut item = question(&found.view(&HashMap::new()));
            item["project"] = json!(found.project);
            item
        })
        .collect())
}

fn teams(state: &Path, since: DateTime<Utc>) -> rusqlite::Result<Teams> {
    let path = state.join(crate::stores::TEAMS);
    if !path.exists() {
        return Ok(Teams::default());
    }
    let db = crate::teams::db::open_read(path)?;
    db.busy_timeout(std::time::Duration::from_secs(1))?;
    db.execute_batch("BEGIN; SELECT 1 FROM sqlite_master")?;
    let has = |table| crate::projects::table_exists(&db, table);
    let since = since.timestamp() as f64;
    let mut found = Teams::default();
    found.names = crate::projects::names(&db)?;
    let projects = crate::projects::folders::run_projects(&db)?;

    found.waiting = questions(&db, "q.answer_event_id IS NULL", [])?;
    for question in &mut found.waiting {
        question["next"] = json!(format!("agent-relay answer {} \"...\", or tell your agent (settle_decision)", question["id"].as_str().unwrap_or("")));
    }
    found.decided = questions(&db, "a.created>=?1", [since])?;
    let mut waiting = Vec::new();
    let offers = has("team_recovery_offers");
    if offers {
        waiting.push(
            "SELECT 'recovery_offer',o.attempt_id,o.run_id,COALESCE(p.agent_id,a.worker),o.created,NULL,o.failure_reason,
                    'tell your agent to continue it once, pause it or cancel it (POST /v1/teams/'||o.run_id||'/recovery)'
             FROM team_recovery_offers o JOIN runs r ON r.id=o.run_id JOIN attempts a ON a.id=o.attempt_id
             LEFT JOIN participants p ON p.run_id=o.run_id AND p.id=a.worker
             WHERE r.closed=0 AND (o.state='needs_owner' OR (o.state='paused' AND o.pause_reason IS NOT 'owner_paused'))",
        );
    }
    if has("e9_owner_notices") {
        waiting.push(
            "SELECT 'notice',n.id,n.run_id,NULL,n.created,n.kind,NULL,json_extract(n.body,'$.nextAction')
             FROM e9_owner_notices n JOIN deliveries d ON d.event_id=n.id AND d.recipient='owner'
             WHERE n.status='open' AND d.acknowledged IS NULL",
        );
    }
    if !waiting.is_empty() {
        found.waiting.extend(team_items(&db, &waiting.join(" UNION ALL "), [], &projects)?);
    }
    found.blocked = team_items(
        &db,
        "SELECT m.request_kind,m.id,m.run_id,COALESCE(p.agent_id,m.actor),m.created,m.body,'unanswered',
                'tell your agent the answer (get_team_requests, post_team_message, teamId '||m.run_id||')'
         FROM runs r JOIN events m ON m.run_id=r.id LEFT JOIN participants p ON p.run_id=m.run_id AND p.id=m.actor
         WHERE r.closed=0 AND r.updated>=?1 AND m.created>=?1
           AND (m.request_kind='blocker' OR (m.request_kind='question' AND m.recipient=r.lead))
           AND m.id NOT IN (SELECT a.reply_to FROM runs o JOIN events a ON a.run_id=o.id
                            WHERE o.closed=0 AND o.updated>=?1 AND a.reply_to IS NOT NULL)
         UNION ALL
         SELECT 'message',m.id,m.run_id,COALESCE(p.agent_id,d.recipient),w.created,m.body,json_extract(w.body,'$.reason'),NULL
         FROM runs r JOIN events w ON w.run_id=r.id AND w.kind='wake_blocked' CROSS JOIN events m ON m.id=json_extract(w.body,'$.eventId')
         JOIN deliveries d ON d.event_id=m.id AND d.recipient=m.recipient LEFT JOIN participants p ON p.run_id=m.run_id AND p.id=d.recipient
         WHERE r.closed=0 AND r.updated>=?1 AND w.created>=?1 AND d.acknowledged IS NULL",
        [since],
        &projects,
    )?;
    let decided = if offers { "EXISTS(SELECT 1 FROM team_recovery_offers o WHERE o.attempt_id=a.id AND o.state<>'exhausted')" } else { "0" };
    let mut stmt = db.prepare(&format!(
        "SELECT a.task_id FROM runs r JOIN attempts a ON a.run_id=r.id
         WHERE r.updated>=?1 AND a.task_id IS NOT NULL AND (r.closed=1 OR a.superseded_at IS NOT NULL OR {decided})"
    ))?;
    found.settled = stmt.query_map([since], |r| r.get(0))?.collect::<Result<_, _>>()?;
    Ok(found)
}

fn tasks(db: &Connection, filter: &str, scope: &Scope, workflows: &str, settled: &str) -> rusqlite::Result<Group> {
    let mut stmt = db.prepare_cached(&format!(
        "SELECT id,agentId,projectId,teamId,status,COALESCE(finishedAt,startedAt,createdAt) AS at,COUNT(*) OVER()
         FROM tasks WHERE {filter} AND (?2 IS NULL OR projectId IN (SELECT value FROM json_each(?2)))
           AND (workflowId IS NULL OR workflowId NOT IN (SELECT value FROM json_each(?3)))
           AND (status NOT IN ('failed','timed_out','interrupted') OR id NOT IN (SELECT value FROM json_each(?4)))
         ORDER BY at DESC LIMIT {LISTED}"
    ))?;
    let projects = scope.projects.as_ref().map(|ids| json!(ids).to_string());
    let mut group = Group::default();
    let mut rows = stmt.query(params![scope.since.to_rfc3339(), projects, workflows, settled])?;
    while let Some(r) = rows.next()? {
        let text = |column| r.get::<_, Option<String>>(column);
        let mut task = item("task", &r.get::<_, String>(0)?, json!(text(2)?), json!(text(1)?), recorded(&text(5)?.unwrap_or_default()));
        set(&mut task, "teamId", text(3)?.as_deref());
        match text(4)?.as_deref() {
            Some("completed") => {}
            status @ Some("queued" | "running") => set(&mut task, "status", status),
            status => set(&mut task, "why", status),
        }
        group.count = r.get::<_, i64>(6)? as usize;
        group.items.push(task);
    }
    Ok(group)
}

fn without_worker_text(error: &str) -> &str {
    match error.split_once(": ") {
        Some((step, text)) if step.starts_with("step ") && !STEP_CODES.contains(&text) => step,
        _ => error,
    }
}

fn workflow(run: &Value) -> Value {
    let status = run["status"].as_str().unwrap_or("");
    let at = ["finishedAt", "startedAt", "createdAt"].iter().find_map(|field| run[*field].as_str()).unwrap_or("");
    let steps = run["steps"].as_array().map_or(&[][..], Vec::as_slice);
    let agent = |wanted: &str| steps.iter().find(|step| step["status"] == wanted).map(|step| step["agentId"].clone());
    let agent = match status {
        "completed" | "queued" => None,
        "running" => agent("running"),
        _ => agent("failed").or_else(|| agent("running")),
    };
    let mut found = item("workflow", run["id"].as_str().unwrap_or(""), run["projectId"].clone(), json!(agent), recorded(at));
    set(&mut found, "title", run["name"].as_str());
    match status {
        "completed" => {}
        "queued" | "running" => set(&mut found, "status", Some(status)),
        _ => {
            set(&mut found, "why", run["error"].as_str().map(without_worker_text).or(Some(status)));
            set(&mut found, "next", Some("tell your agent to read or continue it (get_workflow, resume_workflow)"));
        }
    }
    found
}

pub(crate) fn answer(engine: &Engine, query: &BTreeMap<String, String>) -> (u16, Value) {
    if query.keys().any(|key| !["project", "since"].contains(&key.as_str())) {
        return (400, json!({"error":"invalid_request","message":"status takes project and since"}));
    }
    let Some(since) = since(query.get("since").map_or(WINDOW, String::as_str)) else {
        return (400, json!({"error":"invalid_since","message":"since must be a time span such as 45m, 12h or 3d"}));
    };
    let mut unreadable = Vec::new();
    let teams = match teams(&engine.state_dir, since) {
        Ok(teams) => teams,
        Err(e) => {
            let store = format!("teams: {}", e.sqlite_error().map_or_else(|| e.to_string(), ToString::to_string));
            if query.contains_key("project") {
                return (503, json!({"error":"project_store_unavailable","message":store}));
            }
            unreadable.push(store);
            Teams::default()
        }
    };
    let projects = match query.get("project") {
        None => None,
        Some(wanted) => {
            let mut known: Vec<String> = teams.names.iter().filter(|(id, name)| [*id, *name].contains(&wanted)).map(|(id, _)| id.clone()).collect();
            if known.is_empty() {
                let (status, refusal) = crate::projects::read(wanted, &engine.state_dir);
                if status != 200 {
                    return (status, refusal);
                }
                known.push(wanted.clone());
            }
            Some(known)
        }
    };
    let scope = Scope { since, projects };
    let workflows = crate::workflows::recent(since, &mut unreadable);
    let covered = json!(workflows.iter().map(|run| &run["id"]).collect::<Vec<_>>()).to_string();
    let settled = json!(teams.settled).to_string();
    let recorded_tasks = engine.journal.read(|db| {
        Ok([
            tasks(db, "status IN ('failed','timed_out','interrupted') AND finishedAt>=?1", &scope, &covered, &settled)?,
            tasks(db, "status IN ('queued','running')", &scope, &covered, &settled)?,
            tasks(db, "status='completed' AND finishedAt>=?1", &scope, &covered, &settled)?,
        ])
    });
    let [mut stuck, mut running, mut done] = recorded_tasks.unwrap_or_else(|e| {
        unreadable.push(format!("tasks: {e}"));
        Default::default()
    });
    let mut needs_you = Group::default();
    teams.waiting.into_iter().for_each(|found| needs_you.add(&scope, found));
    let mut decided = Group::default();
    teams.decided.into_iter().for_each(|found| decided.add(&scope, found));
    teams.blocked.into_iter().for_each(|found| stuck.add(&scope, found));
    match crate::preferences::execute("proposals", &Value::Null) {
        Err(e) => unreadable.push(format!("preferences: {e}")),
        Ok(proposals) => {
            for proposal in proposals.as_array().into_iter().flatten().filter(|proposal| proposal["status"] == "pending") {
                let id = proposal["id"].as_str().unwrap_or("");
                let mut found = item("policy_proposal", id, Value::Null, Value::Null, epoch(proposal["at"].as_f64().unwrap_or(0.0)));
                set(&mut found, "title", proposal["reason"].as_str());
                set(&mut found, "next", Some(&format!("agent-relay preferences approve {id} (or dismiss)")));
                needs_you.add(&scope, found);
            }
        }
    }
    let cutoff = since.to_rfc3339();
    for run in &workflows {
        match run["status"].as_str().unwrap_or("") {
            "queued" | "running" => running.add(&scope, workflow(run)),
            _ if run["finishedAt"].as_str().unwrap_or("") < cutoff.as_str() => {}
            "completed" => done.add(&scope, workflow(run)),
            "cancelled" if run["error"].is_null() => {}
            _ => stuck.add(&scope, workflow(run)),
        }
    }
    let intake = engine.intake.unsettled(&cutoff).unwrap_or_else(|e| {
        unreadable.push(format!("intake: {e}"));
        Vec::new()
    });
    for entry in &intake {
        let request = entry.request();
        let mut found = item("task", &entry.task_id, request["projectId"].clone(), request["agentId"].clone(), recorded(&entry.receipt_at));
        if entry.status == "queued" {
            set(&mut found, "status", Some("queued"));
            running.add(&scope, found);
        } else if entry.receipt_at >= cutoff {
            set(&mut found, "why", Some(entry.failure.as_deref().unwrap_or(&entry.status)));
            stuck.add(&scope, found);
        }
    }
    let (active, queued) = engine.drain_counts();
    let waiting = |status: &str| intake.iter().filter(|entry| entry.status == status).count();
    let mut answer = json!({"active": active, "queued": queued, "durableQueued": waiting("queued"), "intakeAmbiguous": waiting("ambiguous")});
    for ((field, ..), group) in HEADINGS.iter().zip([needs_you, stuck, running, done, decided]) {
        answer[*field] = group.listed(field, &teams.names);
    }
    for task in answer["stuck"]["items"].as_array_mut().into_iter().flatten().filter(|found| found["kind"] == "task") {
        let id = task["id"].as_str().unwrap_or("").to_owned();
        if engine.holds(&id) {
            set(task, "next", Some(&format!("agent-relay tasks status {id}")));
        }
    }
    if !unreadable.is_empty() {
        answer["unreadable"] = json!(unreadable);
    }
    (200, answer)
}

fn wrapped(out: &mut String, indent: usize, text: &str) {
    let mut width = WIDTH;
    for word in text.split_whitespace() {
        let length = word.chars().count();
        if width + 1 + length > WIDTH {
            out.push_str(&format!("\n{:indent$}{word}", ""));
            width = indent + length;
        } else {
            out.push_str(&format!(" {word}"));
            width += 1 + length;
        }
    }
}

pub(crate) fn render(answer: &Value, window: &str) -> String {
    let mut out = String::new();
    for store in answer["unreadable"].as_array().into_iter().flatten() {
        wrapped(&mut out, 0, &format!("Not complete, because Relay cannot read {}", store.as_str().unwrap_or("")));
    }
    let listed = || HEADINGS.iter().filter_map(|(field, ..)| answer[field]["items"].as_array()).flatten();
    let shares_its_name = |project: &Value| {
        listed().any(|other| other["project"]["name"] == project["name"] && other["project"]["id"] != project["id"])
    };
    for (field, heading, rest) in HEADINGS {
        let Some(group) = answer.get(field) else {
            continue;
        };
        let covered = if WITHIN_THE_WINDOW.contains(&field) { format!(" in the last {window}") } else { String::new() };
        section(&mut out, &format!("{heading} ({}){covered}", group["count"]), group, rest, &shares_its_name);
    }
    out.trim_start().to_owned() + "\n"
}

pub(crate) fn render_decisions(answer: &Value) -> String {
    let mut out = String::new();
    let found = answer["decisions"].as_array().map_or(&[][..], Vec::as_slice);
    let (open, mut settled): (Vec<&Value>, Vec<&Value>) = found.iter().partition(|found| found["answer"].is_null());
    let count = answer["count"].as_u64().unwrap_or(0) - open.len() as u64;
    settled.truncate(ANSWERS_SHOWN);
    let rest = format!("older than these; agent-relay status --json lists up to {}", decisions::SETTLED_LISTED);
    for (heading, count, found) in [("Waiting for the owner", open.len() as u64, open), ("Decided", count, settled)] {
        let group = json!({"count": count, "items": found.into_iter().map(question).collect::<Vec<_>>()});
        section(&mut out, &format!("{heading} ({count})"), &group, &rest, &|_| false);
    }
    out.trim_start().to_owned() + "\n"
}

fn section(out: &mut String, heading: &str, group: &Value, rest: &str, shares_its_name: &dyn Fn(&Value) -> bool) {
    wrapped(out, 0, heading);
    let mut projects: Vec<(&Value, Vec<&Value>)> = Vec::new();
    let items = group["items"].as_array().map_or(&[][..], Vec::as_slice);
    for item in items {
        match projects.iter_mut().find(|(project, _)| **project == item["project"]) {
            Some((_, items)) => items.push(item),
            None => projects.push((&item["project"], vec![item])),
        }
    }
    for (project, items) in projects {
        let name = project["name"].as_str().unwrap_or("No project");
        let id = project["id"].as_str().filter(|_| shares_its_name(project)).map(|id| format!(" ({id})"));
        wrapped(out, 2, &format!("{name}{}", id.unwrap_or_default()));
        items.into_iter().for_each(|item| describe(out, item));
    }
    let more = group["count"].as_u64().unwrap_or(0).saturating_sub(items.len() as u64);
    if more > 0 {
        wrapped(out, 2, &format!("{more} more: {rest}"));
    }
}

pub(crate) fn quoted(label: &str, text: &str, indent: usize) -> String {
    let mut out = String::new();
    let mut lines = text.lines().map(|line| one_line(line, usize::MAX)).filter(|line| !line.is_empty());
    wrapped(&mut out, indent, &format!("{label}{}", lines.next().unwrap_or_default()));
    let indent = if label.is_empty() { indent } else { indent + 2 };
    lines.by_ref().take(LINES_KEPT).for_each(|line| wrapped(&mut out, indent, &line));
    wrapped(&mut out, indent, &lines.collect::<Vec<_>>().join(" "));
    out
}

fn describe(out: &mut String, item: &Value) {
    let text = |field: &str| item[field].as_str();
    let (sentence, word) = text("why").map_or((None, None), |why| if why.contains(' ') { (Some(why), None) } else { (None, Some(why)) });
    let at = text("at").and_then(|at| at.parse::<DateTime<Local>>().ok()).map(|at| at.format("%-d %b %H:%M").to_string());
    let name = format!("{} {}", text("kind").unwrap_or("").replace('_', " "), text("id").unwrap_or(""));
    let reported = text("reportedBy").map(|agent| format!("reported by {agent}"));
    let changed = item["revision"].as_u64().map(|_| "changed since it was first asked");
    let facts: Vec<&str> = [text("agent"), text("status"), word, at.as_deref(), Some(&name), reported.as_deref(), changed].into_iter().flatten().collect();
    if let Some(title) = text("title") {
        out.push_str(&quoted("", title, 4));
    }
    if let Some(answer) = text("answer") {
        out.push_str(&quoted("answer: ", answer, 6));
    }
    if let Some(interpretation) = text("interpretation") {
        out.push_str(&quoted(&format!("{} takes this to mean: ", one_line(text("reportedBy").unwrap_or(""), TEXT_LIMIT)), interpretation, 6));
    }
    if let Some(source) = text("source") {
        out.push_str(&quoted("said in: ", source, 6));
    }
    for (label, field) in [("choices", "choices"), ("see", "references")] {
        if let Some(texts) = item[field].as_array() {
            let texts: Vec<String> = texts.iter().filter_map(Value::as_str).map(|text| one_line(text, usize::MAX)).collect();
            wrapped(out, 6, &format!("{label}: {}", texts.join(", ")));
        }
    }
    wrapped(out, if text("title").is_some() { 6 } else { 4 }, &facts.join(", "));
    if let Some(why) = sentence {
        wrapped(out, 6, why);
    }
    if let Some(next) = text("next") {
        wrapped(out, 6, &format!("next: {next}"));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_answer_from_before_decisions_has_no_heading_for_them() {
        let older = serde_json::json!({"needsYou": {"count": 0, "items": []}, "done": {"count": 0, "items": []}});
        assert_eq!(super::render(&older, "72h"), "Needs you (0)\nDone (0) in the last 72h\n");
    }
}
