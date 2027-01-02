# Notify MCP clients through connection-local task resource subscriptions

- Status: accepted
- Number until January 2027: D085

Leads need to learn when delegated work ends without calling `wait_task` repeatedly. The stdio MCP server exposes the templated resource `relay://tasks/{taskId}`, adds a resource link to successful delegation results, and lets clients subscribe and unsubscribe on their connection. A completed, failed, cancelled or timed-out task sends one URI-only update; results stay behind the existing authorized task read path. Empty legacy `resources/list`, skill resources in modern discovery, and all existing tool behavior remain compatible.

Watches are scoped to one stdio connection and bridge to the existing authenticated `GET /v1/tasks/{id}?waitMs=` long wait in chunks on background threads, bounded per connection, with authorization checked again before delivery. This avoids a server-wide event bus, a thread per unbounded subscription and tight polling. Notification state is in memory only: disconnected clients get no replay and can read the task again or resubscribe while it remains available. Durable inbox replay, preferences, questions and HTTP streaming stay separate follow-up work.
