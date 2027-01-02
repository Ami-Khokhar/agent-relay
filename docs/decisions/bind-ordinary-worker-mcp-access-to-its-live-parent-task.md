# Bind ordinary worker MCP access to its live parent task

- Status: accepted
- Number until January 2027: D078

Ordinary local command and stdio workers need to delegate and inspect their own child work without receiving the owner's all-access bearer token. Inject a separate opaque worker bearer and the local Relay URL into each running worker. Bind that credential to the worker's task, require that parent to remain live, derive the parent for submissions, and revoke the credential when the task finishes or is cancelled. The worker API permits agent discovery, delegation, direct-child task reads and cancellation, and policy and usage reads for the current task scope. It denies unrelated owner APIs and never falls back to the owner credential or autostarts the service when worker authorization is absent. Existing delegate allowlists, cycle checks, depth, concurrency, and descendant-task budgets remain in force.

This protects Relay routes from calls made with the worker credential, but it is not OS isolation. Local workers share the relay owner's OS user and may read the owner token file and other files available to that identity. HTTP adapters receive no local worker credential because the configured endpoint is outside the local process boundary. Consequence: workers must remain trusted or run under separate OS identities or a container when local file access must be isolated.
