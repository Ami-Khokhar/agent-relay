# A timed-out task's error carries both captured streams

- Status: accepted
- Number until January 2027: D053

This supersedes the "Quota labels require task-error diagnostics and contextual HTTP status
codes" decision above, for timed-out tasks only. A timeout reports `Agent exceeded <n> ms`
followed by the bounded tail of what the agent last printed on stdout and stderr, and the
step cause is classified on that merged error. The cause itself shows only the time limit,
and `errorDetail` keeps the last words. Limit text printed only on stdout therefore
does set `agent_quota: ` on a timed-out step, while a task that exits non-zero keeps the
earlier rule and reports the label only from its own stderr.
