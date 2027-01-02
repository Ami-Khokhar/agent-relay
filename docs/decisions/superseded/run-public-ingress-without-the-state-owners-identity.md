# Run public ingress without the state owner's identity

- Status: superseded
- Number until January 2027: D072

The loopback toy server needs local state. Public HTTP parsing now runs under
a separate account with only a protected Unix socket to a scoped broker.
A bearer credential is rechecked at the broker for each exchange. Bounded
concurrency limits resource use and permits independent ingress shutdown.
