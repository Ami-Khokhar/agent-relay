# A resume continues the change feed instead of replaying it

- Status: accepted
- Number until January 2027: D015

`_record_events` compares every step against the last status it published, defaulting to
`pending`, but `resume` rebuilt the run from the journal without that memory: each
journaled completion was published again as `pending → completed`, so a consumer following
`GET /v1/workflows/events` with a cursor reacted twice to the same step and the feed
claimed work that resume deliberately skipped. A resume now stamps a step restored from the
journal with its completion and leaves a step it will run at the `pending` baseline, so a
retried attempt always publishes its outcome — including failing before it ever reaches
`running`, when the registry no longer offers its agent. The run-level status is stamped
only when every step was restored, because then the resume has nothing to run and finishes
at the status its feed already reported; a run with work left must publish that work's
transitions. After a restart the feed is empty, so the journal's completion is the baseline.
Consequence: `after=<seq>` taken before a resume never replays a completion, and the seeding
covers only work the resume will not repeat, so it cannot suppress a real post-resume
transition. A terminal run evicted by the workflow store bound keeps its events but has no
run object to continue from, so its run-level restart publishes normally.
