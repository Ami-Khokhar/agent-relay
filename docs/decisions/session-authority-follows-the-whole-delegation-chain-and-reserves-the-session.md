# Session authority follows the whole delegation chain and reserves the session

- Status: accepted
- Number until January 2027: D106

**Context:** A review of "Session dispatch is delegator-bound, ledger-fail-closed and gated against races" (#655) found that checking only the parent's session let a worker plant a child in another session and have that child delegate a trusted grandchild there; that task admission and queue drain do not take the dispatch gate, so a task could start between the idle check and the resume; and that an unreadable `harness_sessions.json` loaded as empty, restarting revisions and dropping other bindings on the next save.

**Decision:** A worker-delegated outcome is trusted only when every ancestor up to the root, read from the journal, is in the target session; this supersedes the parent-only rule above. The final idle check reserves the session in engine state until the adapter answers: tasks are still admitted, but that session's stay `queued`. A global lock was rejected because it would stall all admissions behind one adapter call. The binding store follows the ledger's rule: only a missing file is empty, anything else returns `500` and is left untouched.

**Consequence:** A missing or cross-session ancestor keeps the outcome in the inbox. A same-session task can wait up to the adapter timeout. A damaged binding store needs manual repair or removal before any binding call works again.
