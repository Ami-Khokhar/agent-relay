# Relay has no public entrance yet

- Status: accepted
- Number until January 2027: D148

**Context:** The Funnel doorway was the public entrance for cloud clients. It never worked with the client it was meant for, because ChatGPT accepts only OAuth or no sign-in and the doorway needs a fixed key (#548). Its filter sent the text of a task to an outside model with an API key, and [STANDARD.md](../../STANDARD.md) says that Relay needs no model key and no model calls.

**Decision:** That a cloud client can work with Relay stays a goal (#544). Only this way to it ends. The Funnel doorway is gone, with its probe, its filter, `POST /v1/doorway-tasks`, `agent-relay doorway-pin` and the setting for its state folder (#1067). This supersedes "Validate the Tailscale Funnel route without publishing Relay", "Pin native workers for public requests", "Run public ingress without the state owner's identity", "Rotate connector identity and retain archived request IDs", "Screen properties of open-ended tasks with TypeSafe Jev" and "Explicitly grant screened task text separately from fixed jobs". The doorway lab on loopback and the owner console stay. The code is in the history at `3947264c`.

**Consequence:** No cloud client can reach Relay today. An entrance comes back when a named client can sign in to it in a real test, no task text goes to a model for a check, and a remote job cannot read or change more than the owner approved. A task that the doorway had queued during an update ends as `failed` with `doorway_removed`, because a normal run would have neither its pin nor its extra read limits. Relay does not read or delete the files in `~/.agent-relay/funnel-doorway`. They can hold task text, so the owner can delete them.
