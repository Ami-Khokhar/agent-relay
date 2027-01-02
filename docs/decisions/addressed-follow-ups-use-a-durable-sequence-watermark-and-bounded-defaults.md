# Addressed follow-ups use a durable sequence watermark and bounded defaults

- Status: accepted
- Number until January 2027: D060

A worker can finish before a later peer question arrives. Relay records the
assignment's verified dispatch provenance and the event sequence observed before
initial submission. Later addressed discussion events can start one replacement
per event using a stable request ID. The watermark precedes submission so a
message arriving during submission is not lost; acknowledgments never start work.
Preparation serializes active attempts for an assignment across revisions because
those revisions reuse the same worker worktree. Default limits are 100 discussion
messages, four active attempts, and 3600 elapsed seconds, with positive explicit
overrides; migration fills missing defaults in old runs. Consequence: autonomous
peer exchanges are bounded even when a caller supplies no limits, and restart or
concurrent delivery cannot silently start duplicate editors. Conclusions marked
as needing the lead enter the lead inbox without autonomously waking its harness.
