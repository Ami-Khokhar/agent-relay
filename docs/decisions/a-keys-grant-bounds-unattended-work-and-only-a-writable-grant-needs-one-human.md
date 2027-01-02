# A key's grant bounds unattended work, and only a writable grant needs one human yes

- Status: accepted
- Number until January 2027: D063

An approval gate on every submission would make a cloud agent useless, since dots and
scheduled runs work while nobody is looking. Instead the grant on the key decides: a principal
whose agent list holds only agents that declare `readOnly` runs unattended, and a principal
holding a writable agent needs one approval on the first run under that grant, after which it
stands until it is withdrawn. The grant check is what enforces this: because the relay applies
a read-only profile only when the caller asks for it, every submission under a read-only grant
is submitted with `readOnly: true`, and an agent with no usable `readOnly` profile is refused
when the grant is created. The sandbox is a second layer, not the rule: a profile that sets
`sandbox: true` runs under `sandbox-exec` on macOS only, and an args-only profile is weaker.
A key cannot judge what a call contains, and a cloud agent's context can be poisoned by
anything it read, so every submission is written to a log
that records principal, agent, prompt, decision and task id. Consequence: the reviewer the gate
would have provided becomes a record read afterwards, revoking a key takes effect on its next
request, and widening a grant is the only action that needs a person.
