# Named sessions persist grouping labels, not worker conversations (#468)

- Status: accepted
- Number until January 2027: D009

Callers need stable labels for work they group by `sessionId`, while relay workers still start as fresh invocations. Generate session IDs and persist their names in the relay's local state directory. Expose create/list/rename through the CLI, MCP and HTTP API, and annotate matching task records with their name. Activity times derive from create/rename timestamps and retained task records. Consequence: names survive a relay restart, but the label does not make in-memory task history durable or continue a native worker session. Callers must pass the generated session ID to each submission.
