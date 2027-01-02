# Resume interrupted native team edits at recorded checkpoints

- Status: accepted
- Code: `rust/relay/`
- Number until January 2027: D083

The native relay resumes an interrupted edit only after checking its recorded branch and
rechecking the prior attempt during admission. It records the revision bump, provenance,
and preparing attempt in one SQLite transaction. An explicit task admission refusal can
undo that preparation only while it remains taskless and unchanged; an uncertain or accepted
submission stays durable for recovery. A leftover worktree is reusable only if it is clean and
still at the checkpoint. This prevents a retry from silently replaying work or reusing edits
whose origin is unknown.
