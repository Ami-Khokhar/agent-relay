pub(crate) mod cli;
pub(crate) mod tools;

use crate::{tasks::engine::Engine, projects::folders as project_folders, projects, teams::db as team_db};
use rusqlite::{params, Connection, OptionalExtension, Params, TransactionBehavior};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::Path,
    sync::{Condvar, Mutex},
    time::Duration,
};

pub(crate) const TEXT_LIMIT: usize = 2000;
const CHOICE_LIMIT: usize = 200;
const CHOICES: usize = 10;
const OPEN_LIMIT: usize = 5;
pub(crate) const SETTLED_LISTED: usize = 100;
const OWNER: &str = "owner";
const LEAD: &str = "lead";
const UNNAMED: &str = "an agent";
const SAME_ASKER: &str = "e.run_id=?1 AND q.task_id IS ?2 AND q.project_id IS ?3 AND e.actor=?4";
static ANSWERED: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());

type Refusal = (u16, Value);
type Who<'a> = &'a dyn Fn() -> Result<Caller, Refusal>;

pub(crate) enum Caller {
    Owner,
    Worker { task: String, agent: String, project: Option<String> },
    TeamMember { run: String, participant: String },
    ProjectMember { project: String, participant: String, token: String },
}

pub(crate) struct Decision {
    pub(crate) id: String,
    pub(crate) run: Option<String>,
    task: Option<String>,
    pub(crate) project: Option<String>,
    asked_by: String,
    pub(crate) question: String,
    choices: Value,
    asked: f64,
    answer: Option<Answer>,
}

struct Answer {
    words: String,
    recorded_by: String,
    at: f64,
}

struct Ask {
    question: String,
    choices: Value,
    request: Option<String>,
}

struct Asker {
    run: String,
    task: Option<String>,
    project: Option<String>,
    name: String,
    open_limit: usize,
}

struct Reach {
    asker: Option<String>,
    project: Option<String>,
}

fn refuse(status: u16, code: &str, message: impl Into<String>) -> Refusal {
    (status, json!({"error": code, "message": message.into()}))
}

fn unavailable(_: rusqlite::Error) -> Refusal {
    refuse(500, "project_store_unavailable", "The store of Relay is busy or unreadable. Try again.")
}

fn not_found() -> Refusal {
    refuse(404, "question_not_found", "There is no question to the owner with this ID. agent-relay status shows the open ones.")
}

pub(crate) fn read(db: &Connection, filter: &str, params: impl Params) -> rusqlite::Result<Vec<Decision>> {
    let scope = if team_db::has_column(db, "user_questions", "task_id")? { "q.task_id,q.project_id,q.choices" } else { "NULL,NULL,NULL" };
    let runs = project_folders::run_projects(db)?;
    let mut stmt = db.prepare(&format!(
        "SELECT q.event_id,NULLIF(e.run_id,''),{scope},e.actor,e.body,e.created,a.body,a.actor,a.created
         FROM user_questions q JOIN events e ON e.id=q.event_id LEFT JOIN events a ON a.id=q.answer_event_id
         WHERE {filter} ORDER BY COALESCE(a.created,e.created) DESC"
    ))?;
    let rows = stmt.query_map(params, |r| {
        let run: Option<String> = r.get(1)?;
        let choices: Option<String> = r.get(4)?;
        let answer = match r.get(8)? {
            Some(words) => Some(Answer { words, recorded_by: r.get(9)?, at: r.get(10)? }),
            None => None,
        };
        Ok(Decision {
            id: r.get(0)?,
            task: r.get(2)?,
            project: r.get::<_, Option<String>>(3)?.or_else(|| runs.get(run.as_ref()?).cloned()),
            run,
            choices: choices.and_then(|text| serde_json::from_str(&text).ok()).unwrap_or(json!([])),
            asked_by: r.get(5)?,
            question: r.get(6)?,
            asked: r.get(7)?,
            answer,
        })
    })?;
    rows.collect()
}

fn find(db: &Connection, id: &str) -> Result<Decision, Refusal> {
    read(db, "q.event_id=?1", [id]).map_err(unavailable)?.pop().ok_or_else(not_found)
}

impl Decision {
    pub(crate) fn view(&self, names: &HashMap<String, String>) -> Value {
        let answer = self.answer.as_ref();
        json!({
            "id": self.id,
            "project": self.project.as_ref().map(|id| json!({"id": id, "name": names.get(id).unwrap_or(id)})),
            "teamId": self.run,
            "taskId": self.task,
            "askedBy": self.asked_by,
            "askedAt": crate::status::epoch(self.asked),
            "question": self.question,
            "choices": self.choices,
            "answer": answer.map(|answer| &answer.words),
            "recordedBy": answer.map(|answer| &answer.recorded_by),
            "answeredAt": answer.map(|answer| crate::status::epoch(answer.at)),
        })
    }

    fn within(&self, reach: &Option<Reach>) -> bool {
        let Some(Reach { asker, project }) = reach else {
            return true;
        };
        (asker.is_some() && [&self.task, &self.run].contains(&asker)) || (project.is_some() && self.project == *project)
    }

    fn named(&self, db: &Connection) -> Result<Value, Refusal> {
        Ok(self.view(&projects::names(db).map_err(unavailable)?))
    }
}

pub(crate) fn moved_to(tool: &str) -> Refusal {
    refuse(410, &format!("reconnect_mcp_to_use_{tool}"), format!("Questions to the owner moved to /v1/decisions. Register agent-relay mcp, or reconnect it, and use its tool {tool}."))
}

fn known_fields(body: &Value, known: &[&str]) -> Result<(), Refusal> {
    let Some(fields) = body.as_object() else {
        return Err(refuse(400, "invalid_request", "The request must be a JSON object"));
    };
    match fields.keys().find(|field| !known.contains(&field.as_str())) {
        Some(field) => Err(refuse(400, "unknown_field", format!("Unknown request field: {field}"))),
        None => Ok(()),
    }
}

fn exact_words<'a>(body: &'a Value, field: &str) -> Result<&'a str, Refusal> {
    body[field]
        .as_str()
        .filter(|text| !text.trim().is_empty() && text.chars().count() <= TEXT_LIMIT)
        .ok_or_else(|| refuse(400, &format!("invalid_{field}"), format!("{field} must be a text of 1 to {TEXT_LIMIT} characters")))
}

fn names_someone(name: &str) -> bool {
    !name.trim().is_empty() && name.len() <= 128 && !name.chars().any(char::is_control)
}

pub(crate) fn names_an_agent(name: &str) -> bool {
    names_someone(name) && name != OWNER
}

fn sender(body: &Value) -> Result<String, Refusal> {
    let Some(by) = body.get("by") else {
        return Ok(UNNAMED.into());
    };
    by.as_str()
        .filter(|name| names_someone(name))
        .map(str::to_owned)
        .ok_or_else(|| refuse(400, "invalid_by", "by must be the name of the agent that sends this, also when the owner typed the words in a chat"))
}

fn request_id(body: &Value) -> Result<Option<String>, Refusal> {
    let Some(id) = body.get("requestId") else {
        return Ok(None);
    };
    id.as_str()
        .filter(|id| id.len() <= 128 && crate::service::valid_id(id))
        .map(|id| Some(id.to_owned()))
        .ok_or_else(|| refuse(400, "invalid_request_id", "requestId must be 1 to 128 letters, digits or any of _.~-"))
}

fn open_to_new_work(db: &Connection, run: &str) -> Result<(), Refusal> {
    let closed = db.query_row("SELECT closed FROM runs WHERE id=?1", [run], |r| r.get(0)).optional().map_err(unavailable)?;
    if closed.ok_or_else(|| refuse(404, "run_not_found", "Team run was not found"))? {
        return Err(refuse(409, "run_closed", "Closed team runs cannot be changed"));
    }
    if crate::teams::lead_loss::parent_expired(db, run, projects::now()?).unwrap_or(true) {
        return Err(refuse(409, "time_limit", "Team run elapsed-time limit has been reached"));
    }
    Ok(())
}

impl Ask {
    fn parse(body: &Value) -> Result<Self, Refusal> {
        let choices = body.get("choices").cloned().unwrap_or(json!([]));
        let fits = |choice: &Value| choice.as_str().is_some_and(|text| !text.trim().is_empty() && text.chars().count() <= CHOICE_LIMIT);
        if !choices.as_array().is_some_and(|all| all.len() <= CHOICES && all.iter().all(fits)) {
            return Err(refuse(400, "invalid_choices", format!("choices must be at most {CHOICES} texts of 1 to {CHOICE_LIMIT} characters")));
        }
        Ok(Self { question: exact_words(body, "question")?.to_owned(), choices, request: request_id(body)? })
    }

    fn record(&self, state: &Path, asker: &Asker) -> Result<(u16, Value), Refusal> {
        let mut db = projects::open_for_write(state, Duration::from_secs(10))?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(unavailable)?;
        if !asker.run.is_empty() {
            open_to_new_work(&tx, &asker.run)?;
        }
        let Asker { run, task, project, name, open_limit } = asker;
        let repeated = match &self.request {
            Some(id) => read(&tx, &format!("{SAME_ASKER} AND q.request_id=?5"), params![run, task, project, name, id]).map_err(unavailable)?.pop(),
            None => None,
        };
        let same = |found: &Decision| found.question == self.question && found.choices == self.choices;
        if repeated.as_ref().is_some_and(|found| !same(found)) {
            return Err(refuse(409, "request_id_conflict", "This requestId belongs to another question"));
        }
        let mine = read(&tx, &format!("{SAME_ASKER} AND (q.answer_event_id IS NULL OR q.task_id IS NOT NULL)"), params![run, task, project, name])
            .map_err(unavailable)?;
        let count = mine.iter().filter(|found| found.answer.is_none()).count();
        if let Some(found) = repeated.or_else(|| mine.into_iter().find(|found| self.request.is_none() && same(found))) {
            return Ok((200, found.named(&tx)?));
        }
        if count >= *open_limit {
            return Err(refuse(
                429,
                "too_many_open_questions",
                format!("{count} of your questions already wait for the owner. Go on with work that does not depend on them."),
            ));
        }
        let (id, at) = (projects::new_id(), projects::now()?);
        let choices = self.choices.as_array().filter(|all| !all.is_empty()).map(|_| self.choices.to_string());
        tx.execute(
            "INSERT INTO events(id,run_id,kind,actor,body,created) VALUES(?1,?2,'user_question',?3,?4,?5)",
            params![id, run, name, self.question, at],
        )
        .map_err(unavailable)?;
        tx.execute(
            "INSERT INTO user_questions(event_id,project_id,task_id,choices,request_id) VALUES(?1,?2,?3,?4,?5)",
            params![id, project, task, choices, self.request],
        )
        .map_err(unavailable)?;
        tx.execute("UPDATE runs SET updated=?1 WHERE id=?2", params![at, run]).map_err(unavailable)?;
        let asked = find(&tx, &id)?.named(&tx)?;
        tx.commit().map_err(unavailable)?;
        Ok((201, asked))
    }
}

fn ask(engine: &Engine, caller: &Caller, body: &Value) -> Result<(u16, Value), Refusal> {
    let asker = match caller {
        Caller::Owner if body.get("teamId").is_some() => {
            known_fields(body, &["question", "choices", "requestId", "teamId"])?;
            let run = body["teamId"].as_str().filter(|run| !run.is_empty());
            let run = run.ok_or_else(|| refuse(400, "invalid_team_id", "teamId must be the ID of a team"))?;
            Asker { run: run.to_owned(), task: None, project: None, name: LEAD.into(), open_limit: usize::MAX }
        }
        Caller::Owner => {
            known_fields(body, &["question", "choices", "requestId", "cwd", "by"])?;
            Asker { run: String::new(), task: None, project: project_of(engine, body)?, name: sender(body)?, open_limit: usize::MAX }
        }
        Caller::Worker { task, agent, project } => {
            known_fields(body, &["question", "choices", "requestId"])?;
            Asker { run: String::new(), task: Some(task.clone()), project: project.clone(), name: agent.clone(), open_limit: OPEN_LIMIT }
        }
        Caller::TeamMember { run, participant } => {
            known_fields(body, &["question", "choices", "requestId"])?;
            Asker { run: run.clone(), task: None, project: None, name: participant.clone(), open_limit: OPEN_LIMIT }
        }
        Caller::ProjectMember { project, participant, .. } => {
            known_fields(body, &["question", "choices", "requestId"])?;
            Asker { run: String::new(), task: None, project: Some(project.clone()), name: participant.clone(), open_limit: OPEN_LIMIT }
        }
    };
    let (status, asked) = Ask::parse(body)?.record(&engine.state_dir, &asker)?;
    Ok((status, json!({"decision": asked})))
}

fn project_of(engine: &Engine, body: &Value) -> Result<Option<String>, Refusal> {
    let Some(folder) = body.get("cwd") else {
        return Ok(None);
    };
    let Some(folder) = folder.as_str().map(Path::new).filter(|folder| folder.is_absolute()) else {
        return Err(refuse(400, "invalid_cwd", "cwd must be the absolute path of a folder"));
    };
    Ok(engine.projects.of_folder(folder).unwrap_or_else(|reason| {
        log!("a question to the owner has no project: {reason}");
        None
    }))
}

fn settle(state: &Path, id: &str, caller: &Caller, by: &str, within: &Option<Reach>, body: &Value) -> Result<Value, Refusal> {
    let words = exact_words(body, "answer")?;
    if words.trim() == "..." {
        return Err(refuse(400, "invalid_answer", "Put your answer in place of the dots: agent-relay answer ID \"your answer\""));
    }
    let store = state.join(crate::stores::TEAMS);
    if !store.exists() {
        return Err(not_found());
    }
    let mut db = team_db::open_write(store).map_err(unavailable)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(unavailable)?;
    if let Caller::ProjectMember { token, .. } = caller {
        projects::participants::member_in(&tx, token)?.ok_or_else(|| (401, json!({"error": "unauthorized"})))?;
    }
    let asked = find(&tx, id)?;
    if !asked.within(within) {
        return Err(not_found());
    }
    if let Some(first) = &asked.answer {
        if first.recorded_by == by && first.words == words {
            return asked.named(&tx);
        }
        let recorded = if first.recorded_by == OWNER { String::new() } else { format!(", as reported by {}", first.recorded_by) };
        let (status, mut refusal) = refuse(
            409,
            "question_resolved",
            format!("This question has an answer{recorded}: \"{}\". The first answer counts. To decide again, ask a new question.", first.words),
        );
        refusal["decision"] = asked.named(&tx)?;
        return Err((status, refusal));
    }
    let (answer, at) = (projects::new_id(), projects::now()?);
    let lead: Option<String> = match &asked.run {
        Some(run) => tx.query_row("SELECT lead FROM runs WHERE id=?1", [run], |r| r.get(0)).optional().map_err(unavailable)?,
        None => None,
    };
    let record = || -> rusqlite::Result<()> {
        tx.execute(
            "INSERT INTO events(id,run_id,kind,actor,recipient,thread_id,body,created) VALUES(?1,?2,'user_answer',?3,?4,?5,?6,?7)",
            params![answer, asked.run.as_deref().unwrap_or(""), by, asked.run.as_ref().map(|_| &asked.asked_by), id, words, at],
        )?;
        if let Some(lead) = &lead {
            for reader in BTreeSet::from([lead, &asked.asked_by]) {
                tx.execute("INSERT INTO deliveries(event_id,recipient) VALUES(?1,?2)", params![answer, reader])?;
            }
            tx.execute("UPDATE runs SET updated=?1 WHERE id=?2", params![at, asked.run])?;
        }
        tx.execute("UPDATE user_questions SET answer_event_id=?1 WHERE event_id=?2", params![answer, id])?;
        Ok(())
    };
    record().map_err(unavailable)?;
    let settled = find(&tx, id)?.named(&tx)?;
    tx.commit().map_err(unavailable)?;
    drop(ANSWERED.0.lock());
    ANSWERED.1.notify_all();
    Ok(settled)
}

fn who_hears(engine: &Engine, settled: &Value) -> String {
    let later = match settled["project"]["name"].as_str() {
        Some(_) => "Each worker in this project sees the answer with agent-relay status.",
        None => "The question belongs to no project, so later workers do not see the answer.",
    };
    match (settled["teamId"].is_string(), settled["taskId"].as_str()) {
        (true, _) if settled["askedBy"] == LEAD => "The answer is in the inbox of the lead that asked.".into(),
        (true, _) => format!("The answer is in the inbox of {} and of its lead.", settled["askedBy"].as_str().unwrap_or("")),
        (_, Some(task)) if engine.runs(task) => "The worker that asked still runs. It hears the answer now if it waits for it, or sees it with agent-relay status.".into(),
        (_, Some(_)) => format!("The worker that asked has ended, and Relay does not start it again. {later}"),
        _ => later.into(),
    }
}

fn answer(engine: &Engine, caller: &Caller, id: &str, body: &Value) -> Result<(u16, Value), Refusal> {
    let (by, within) = match caller {
        Caller::Owner => {
            known_fields(body, &["answer", "by"])?;
            (sender(body)?, None)
        }
        Caller::ProjectMember { project, participant, .. } => {
            known_fields(body, &["answer"])?;
            (participant.clone(), Some(Reach { asker: None, project: Some(project.clone()) }))
        }
        Caller::Worker { .. } | Caller::TeamMember { .. } => {
            return Err(refuse(403, "owner_required", "Only the owner answers a question, or an agent that the owner added to the project passes the owner's words on. Go on with work that does not depend on the answer."));
        }
    };
    let settled = settle(&engine.state_dir, id, caller, &by, &within, body)?;
    let heard = who_hears(engine, &settled);
    Ok((200, json!({"decision": settled, "message": heard})))
}

fn reach(db: &Connection, caller: &Caller) -> Result<Option<Reach>, Refusal> {
    Ok(match caller {
        Caller::Owner => None,
        Caller::Worker { task, project, .. } => Some(Reach { asker: Some(task.clone()), project: project.clone() }),
        Caller::TeamMember { run, .. } => {
            let project = project_folders::run_project(db, run).map_err(unavailable)?;
            Some(Reach { asker: Some(run.clone()), project: project.map(|(project, _)| project) })
        }
        Caller::ProjectMember { project, .. } => Some(Reach { asker: None, project: Some(project.clone()) }),
    })
}

fn list(engine: &Engine, caller: &Caller, query: &BTreeMap<String, String>) -> Result<(u16, Value), Refusal> {
    let takes_project = matches!(caller, Caller::Owner);
    if query.keys().any(|key| key != "state" && !(takes_project && key == "project")) {
        return Err(refuse(400, "invalid_request", "decisions takes state, and project from the owner"));
    }
    let filter = match query.get("state").map(String::as_str) {
        None => "1",
        Some("open") => "q.answer_event_id IS NULL",
        Some("settled") => "q.answer_event_id IS NOT NULL",
        Some(_) => return Err(refuse(400, "invalid_state", "state must be open or settled")),
    };
    let wanted = query.get("project");
    if let Some(project) = wanted {
        let (status, refusal) = projects::read(project, &engine.state_dir);
        if status != 200 {
            return Err((status, refusal));
        }
    }
    let Some(db) = projects::open_database(&engine.state_dir, false)? else {
        return Ok((200, json!({"count": 0, "decisions": []})));
    };
    let reach = reach(&db, caller)?;
    let names = projects::names(&db).map_err(unavailable)?;
    let mut found = read(&db, filter, []).map_err(unavailable)?;
    found.retain(|found| found.within(&reach) && (wanted.is_none() || found.project.as_ref() == wanted));
    let count = found.len();
    let (mut listed, mut settled): (Vec<_>, Vec<_>) = found.into_iter().partition(|found| found.answer.is_none());
    settled.truncate(SETTLED_LISTED);
    listed.append(&mut settled);
    Ok((200, json!({"count": count, "decisions": listed.iter().map(|found| found.view(&names)).collect::<Vec<_>>()})))
}

fn one(engine: &Engine, who: Who, id: &str, query: &BTreeMap<String, String>) -> Result<(u16, Value), Refusal> {
    let wait = match query.get("waitMs").map(|wait| wait.parse()) {
        _ if query.keys().any(|key| key != "waitMs") => return Err(refuse(400, "invalid_request", "a question takes waitMs")),
        None => 0,
        Some(Ok(wait)) if (1..=crate::tasks::engine::max_wait_ms()).contains(&wait) => wait,
        Some(_) => return Err((400, json!({"error": "invalid_wait"}))),
    };
    let look = || -> Result<(bool, Value), Refusal> {
        let caller = who()?;
        let db = projects::open_database(&engine.state_dir, false)?.ok_or_else(not_found)?;
        let reach = reach(&db, &caller)?;
        let found = find(&db, id)?;
        if !found.within(&reach) {
            return Err(not_found());
        }
        Ok((found.answer.is_some(), found.named(&db)?))
    };
    let mut seen = look();
    if wait > 0 && matches!(seen, Ok((false, _))) {
        let between_answers = ANSWERED.0.lock().unwrap_or_else(|e| e.into_inner());
        let still_open = |_: &mut ()| {
            match look() {
                Err((500, _)) => {}
                now => seen = now,
            }
            matches!(seen, Ok((false, _)))
        };
        drop(ANSWERED.1.wait_timeout_while(between_answers, Duration::from_millis(wait), still_open));
    }
    Ok((200, json!({"decision": seen?.1})))
}

pub(crate) fn route(engine: &Engine, method: &str, path: &str, query: &BTreeMap<String, String>, body: &Value, who: Who) -> (u16, Value) {
    let caller = &match who() {
        Ok(caller) => caller,
        Err(refusal) => return refusal,
    };
    let parts: Vec<&str> = path.strip_prefix("/v1/decisions").unwrap_or("").split('/').skip(1).collect();
    let answered = match (method, parts.as_slice()) {
        ("GET", []) => list(engine, caller, query),
        ("POST", []) => ask(engine, caller, body),
        ("GET", [id]) => one(engine, who, id, query),
        ("POST", [id, "answer"]) => answer(engine, caller, id, body),
        (_, [] | [_] | [_, "answer"]) => Err((405, json!({"error": "method_not_allowed"}))),
        _ => Err((404, json!({"error": "not_found"}))),
    };
    answered.unwrap_or_else(|refusal| refusal)
}
