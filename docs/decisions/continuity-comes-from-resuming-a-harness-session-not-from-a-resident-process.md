# Continuity comes from resuming a harness session, not from a resident process

- Status: accepted
- Number until January 2027: D062

A cloud agent gets no memory for free, because every submission starts a process and that
process exits. The relay already injects `A2A_SESSION_ID` into each task, and both Codex and
Claude resume a session by id, so the registry gains an optional `resume` field whose args
carry `{sessionId}` and the follow-up runs `codex exec resume <id>` or its equivalent. A
`replyTo` submission inherits the parent's `sessionId` and `agentId` and continues the same
harness session. This supersedes the native-continuity clause of "Session replacement is
explicit and editing workers have separate worktrees" for agents that declare `resume`. #446
records a resident adapter as a non-goal because task-as-process is
load-bearing for cancellation, timeout, the pressure guard and the concurrency cap; resume
keeps all four. Consequence: continuity is the harness's, not the relay's, so an agent with no
`resume` behaves exactly as it does today and a session the harness cannot resume is lost
rather than reconstructed.
