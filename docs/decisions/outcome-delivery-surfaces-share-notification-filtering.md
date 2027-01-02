# Outcome delivery surfaces share notification filtering

- Status: accepted
- Number until January 2027: D093

Pending replay (#627), batch alerts (#630) and HTTP outcome streaming (#631) were built on outcome rows at different times. In the combined relay every delivery surface — `GET /v1/outcomes`, `GET /v1/outcomes/pending`, `GET /v1/outcomes/stream` and `GET /v1/alerts` — returns only rows the task's effective `notify` mode selects for its terminal status, so a `silent` or owner-policy-narrowed task never alerts on any surface while its outcome row remains persisted and the task stays readable. Stale rows remain visible with `stale: true` on the pull surfaces that carry the flag; MCP subscription updates still suppress stale tasks. Urgency only affects batching on `/v1/alerts` and never widens the notify filter.
