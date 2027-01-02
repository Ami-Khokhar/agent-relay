# One function changes the state of a task

- Status: accepted
- Code: `rust/relay/src/tasks/engine/task_state.rs`
- Number until January 2027: D154

**Context:** When a task changes its state, five things follow: the history, the team, the stored queue, the access to results and everybody who waits. `rust/relay/src/tasks/engine.rs` did this by hand in seven places, and one of them forgot three (#1074). Cancelling a task also forgot the children that an update held in the stored queue.

**Decision:** `Engine::admit` takes a task in and `Engine::change_state` is the only way to change its state. It knows which states can follow each other, writes the state and does all that follows. A task that ended cannot change again. `TaskData` can be read everywhere, but only `rust/relay/src/tasks/engine/task_state.rs` can write it, so a second place does not compile.

**Consequence:** Whatever must follow a change of state belongs in `change_state`. Only an end wakes the callers that wait, because they wait for the end. This also holds for a task that an update holds back: `wait_for_end` treats it as open until it is cancelled, refused or ended (#1076). Relay makes room by dropping the results that ended first, so a reader still finds a long task that has just ended. An entry in the stored queue is not a task yet: it keeps its own states in `rust/relay/src/tasks/intake_queue.rs`, and `Engine::cancel_stored` cancels it. Nothing waits across a restart, so `Journal::open` still records unfinished work as `interrupted` by itself.
