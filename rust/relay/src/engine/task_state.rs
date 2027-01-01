use super::{now, revoke_consumer_references, terminal, Engine, State, Task};
use crate::intake_queue::Entry;
use serde_json::{json, Value};
use std::{
    ops::Deref,
    sync::{atomic::Ordering, MutexGuard},
    time::Duration,
};

pub(super) struct TaskData(Value);

impl Deref for TaskData {
    type Target = Value;
    fn deref(&self) -> &Value {
        &self.0
    }
}

impl TaskData {
    pub(super) fn queued(data: Value) -> Self {
        let mut task = Self(data);
        task.set("queued", Value::Null);
        task
    }
    #[cfg(test)]
    pub(super) fn fixture(data: Value) -> Self {
        Self(data)
    }
    pub(super) fn supersede(&mut self, by: &str) {
        self.0["stale"] = json!(true);
        self.0["supersededBy"] = json!(by);
    }
    pub(super) fn run_returned_after_cancel(&mut self, stop_confirmed: bool, late_result: bool) {
        if stop_confirmed {
            self.0["cancellationConfirmed"] = json!(true);
        }
        if late_result {
            self.0["lateResultSuppressed"] = json!(true);
        }
    }
    fn set(&mut self, status: &str, details: Value) {
        match status {
            "queued" => {}
            "running" => self.0["startedAt"] = json!(now()),
            _ => self.0["finishedAt"] = json!(now()),
        }
        if let Value::Object(details) = details {
            for (field, value) in details {
                self.0[field] = value;
            }
        }
        self.0["status"] = json!(status);
    }
}

fn may_follow(status: &str, next: &str) -> bool {
    match status {
        "queued" => matches!(next, "running" | "failed" | "cancelled"),
        "running" => !matches!(next, "queued" | "running"),
        _ => false,
    }
}

impl Engine {
    pub(super) fn admit(&self, s: &mut State, task: Task) -> Result<(), String> {
        self.journal.record(&task.data, &task.delegator)?;
        self.record_team(&task.data);
        let id = task.data["id"].as_str().unwrap_or_default().to_owned();
        s.queue.push_back(id.clone());
        s.tasks.insert(id, task);
        Ok(())
    }

    pub(super) fn change_state(&self, task: &mut Task, next: &str, details: Value) {
        let id = task.data["id"].as_str().unwrap_or_default().to_owned();
        let status = task.data["status"].as_str().unwrap_or_default();
        if !may_follow(status, next) {
            eprintln!("relay: task {id} is {status} and cannot become {next}");
            return;
        }
        task.data.set(next, details);
        if next == "cancelled" {
            task.cancel.store(true, Ordering::SeqCst);
            task.team_revoked |= task.data.get("teamId").is_some();
        }
        self.record_team(&task.data);
        if self.journal.record(&task.data, &task.delegator).is_err() {
            eprintln!("relay: failed to record task transition");
        }
        if terminal(&task.data) {
            task.token = None;
            if let Err(e) = self.intake.update_task_status(&id, next) {
                eprintln!("relay: failed to record the end of task {id} in the intake queue: {e}");
            }
            revoke_consumer_references(self, &id);
            self.changed.notify_all();
        }
    }

    pub(super) fn cancel_task(&self, task: &mut Task, cancelled_by: &str) {
        let running = task.data["status"] == "running";
        let mut details = json!({"cancelledBy": cancelled_by, "cancellationConfirmed": !running});
        if running {
            details["cancellation"] =
                json!(if task.http { "request_only" } else { "process_signal" });
        }
        if running && task.http {
            details["remoteRequestMayStillRun"] = json!(true);
        }
        self.change_state(task, "cancelled", details);
    }

    pub(super) fn cancel_stored(&self, id: &str) -> Result<Option<Entry>, String> {
        let entry = self.intake.cancel_entry(id, &now())?;
        if entry.as_ref().is_some_and(|e| e.status == "cancelled") {
            revoke_consumer_references(self, id);
            self.changed.notify_all();
        }
        Ok(entry)
    }

    pub(super) fn refuse_stored(&self, id: &str, reason: &str) {
        eprintln!("relay: stored task {id} refused: {reason}");
        let _waiters = self.state.lock().unwrap();
        revoke_consumer_references(self, id);
        let _ = self.intake.refuse(id, reason);
        self.changed.notify_all();
    }

    pub(super) fn stored_task(&self, id: &str) -> Result<Option<Value>, String> {
        Ok(self.intake.current_entry(id)?.map(|entry| entry.visible()))
    }

    pub(super) fn cancel_stored_children(&self, parent: &mut Task) {
        for child in std::mem::take(&mut parent.stored_children) {
            if let Err(e) = self.cancel_stored(&child) {
                eprintln!("relay: failed to cancel stored task {child} with its parent: {e}");
            }
        }
    }

    pub(super) fn wait_for_end<'a>(
        &self,
        s: MutexGuard<'a, State>,
        id: &str,
        wait_ms: u64,
    ) -> MutexGuard<'a, State> {
        let open = |s: &mut State| match s.tasks.get(id) {
            Some(task) => !terminal(&task.data),
            None => match self.stored_task(id) {
                Ok(stored) => stored.is_some_and(|task| !terminal(&task)),
                Err(_) => true,
            },
        };
        let limit = Duration::from_millis(wait_ms);
        self.changed.wait_timeout_while(s, limit, open).unwrap().0
    }
}
