# Workspace reads stay on demand and fall back to the durable inbox

- Status: accepted
- Number until January 2027: D115

A returning owner needs connected devices, pending counts, and stale remote work without a background model turn. `GET /v1/workspace` reports those counts on demand. Missed updates are grouped by task or stream, each item keeps its event ID, and notification preferences can hide a group without deleting the record. If the harness has no push support, the durable inbox is the delivery path and the harness decides resumption.
