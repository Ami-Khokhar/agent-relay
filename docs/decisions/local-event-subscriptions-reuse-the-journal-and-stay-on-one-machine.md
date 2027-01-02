# Local event subscriptions reuse the journal and stay on one machine

- Status: accepted
- Number until January 2027: D111

Delegators already receive durable task outcomes, but observers had no scoped way to watch a task, workflow, team or project without polling. Native Relay now records runtime `task.*` events from journal transitions, auto-subscribes the submitting conversation for the task lifetime through final delivery, and accepts explicit owner subscriptions with session leases or opt-in persistence. Callers may publish only bounded `custom.*` events; payloads are stored as data and never executed, and no model is called. Runtime event IDs stay reserved, a reused custom event ID stays with its publisher, a worker can publish only into its own task scope, and a restart emits `task.interrupted` for tasks the journal recovers. Project subscriptions match events that carry `projectId`; task events carry the project of their task (D150). Consequence: a single machine needs no extra setup, existing outcome reads stay unchanged, and federation can later forward these same authorized event records.
