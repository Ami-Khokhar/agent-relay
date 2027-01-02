# Team delivery is a watcher and a non-blocking read, not a resident adapter

- Status: accepted
- Number until January 2027: D007

A resident adapter — one process per participant that stays alive across tasks and holds a native harness session — would make real group chat possible, but task-as-process is load-bearing for cancellation, timeout, the pressure guard, and the concurrency cap. Removing it would make a stuck or oversized agent unkillable without a separate supervisor and would let an idle participant hold a slot that the concurrency bound says is free. The relay therefore keeps task-as-process and delivers team communication through a relay-side watcher plus a non-blocking inbox read; an idle wake starts a replacement with clipped history and unread items, and never claims native session resumption. No MCP tool blocks waiting for a message. Consequence: group chat that interrupts a running model, and a participant that stays resident without a task, are explicit non-goals; adding either requires a decision that replaces the task process model, not a hidden hook in delivery.
