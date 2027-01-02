# Peer delivery stores outbound rows with local events and deduplicates before ack

- Status: accepted
- Number until January 2027: D113

A paired peer can disappear after accepting a record, so each origin keeps an outbound row with a stable origin and event ID, a per-stream sequence, and bounded backoff up to 30 seconds. The receiver stores the event first, then inserts a receipt and acknowledges; a failed store returns an error so the sender retries, and a replay is a duplicate only after that receipt exists. The event `origin` must equal the authenticated peer, and the stored row keeps that origin. Permissions are rechecked before send and receive, a hop list stops forwarding loops, acked outbound rows expire after 7 days, handled receipts after 30 days, and a full outbound queue returns `storage_full` rather than dropping silently. Direct peers must overlap online; there is no third-device forwarder in this milestone.
