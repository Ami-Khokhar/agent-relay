# Team messages and artifact reviews keep two stores behind one inbox

- Status: accepted
- Number until January 2027: D108

**Context:** #531 proposed moving artifact comments into the relay's message table and turning the artifact page into a proxy. The parts readers needed have landed since: `/v1/inbox/*` and the `get_inbox`, `claim_inbox`, `ack_delivery` and `release_delivery` tools return deliveries from both surfaces, each naming its surface and source, and a reply in an artifact thread reaches the addressed agent once.

**Decision:** Keep the team database and the artifact files as separate stores, and merge them only in the inbox. The proxy, the dual write and the store cut-over are dropped.

**Consequence:** An artifact can be reviewed while the relay is down, and the artifact page never needs relay access. The Python and Rust artifact stores both stay, so a change to delivery rules must be made in both and in the team store.
