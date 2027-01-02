# Cancellation and communication limits are stated, not implied

- Status: accepted

**Context:** Cancellation already differed by adapter (process signal for local workers, request-only for HTTP) and team dispatch already degraded for `communication: none`, but neither limit was visible before dispatch, and a cancelled HTTP task gave no sign that the remote request could still be running.

**Decision:** The effective view carries explicit `cancellation` notes and a `communication` object (`mode`, `teamMessaging`, `livePush: "unknown"`, `credentials` as a kind only, never a value). Local cancellation is confirmed only after the process group is reaped; HTTP cancellation is `request_only`, unconfirmed, and marked `remoteRequestMayStillRun` on the task. Cancelling an HTTP caller frees the caller at once, but the adapter holds its capacity slot until the request thread finishes and drops the late reply. HTTP adapters receive no worker or owner credential; local workers get a scoped task credential. Team views surface `communicationCapabilities`, `communicationDegraded`, and warnings before dispatch. There is no remote kill endpoint and `livePush` is never claimed from configuration.

**Consequence:** A reader can tell before dispatch whether editing work will be refused or run degraded, and after a cancel whether termination was actually confirmed. The legacy `/v1/agents` listing is unchanged.
