# Python workflow history in the native relay

- Status: accepted
- Code: `rust/relay/`
- Number until January 2027: D081

Python workflow journals preserve completed steps but omit request IDs and some execution state. The native relay exposes them as read-only history, without rewriting the source or starting work. Incomplete runs are marked failed and native resume is refused; resuming remains the Python relay’s responsibility. This avoids guessing whether previously submitted work ran.
