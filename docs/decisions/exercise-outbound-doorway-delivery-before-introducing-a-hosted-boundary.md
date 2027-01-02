# Exercise outbound doorway delivery before introducing a hosted boundary

- Status: accepted
- Number until January 2027: D069

Use two private loopback state directories to test the role split: the
inbox only knows scoped profile aliases and opaque jobs, while an outbound
runner imports pending work. Only the local operator's exact approval can
dispatch Relay. Delivery and status retries do not retry dispatch. The
simulated inbox accepts only fixed status codes, not local task data.
This pilot deliberately omits public transport and vendor integration;
hosted identity, pairing, revocation reconciliation and isolation remain
separate release requirements.
