# The installer writes one command into the per-user bin directory

- Status: superseded
- Number until January 2027: D047

Every doc command was written as an absolute path into the checkout because the install left no command on `PATH`. The installer writes one wrapper into the per-user bin directory that execs the checkout's `src/cli.py` with the validated interpreter, so `agent-relay` follows the checkout that runs the service rather than a second installed copy of the code. The CLI keeps only person-facing answers (`info`: relay URL, artifact release page, token path, checkout) and imports `server` for the token path, host and port. Because `~/.local/bin` is not on the default macOS login PATH, the installer prints the line to add instead of claiming the command is already resolvable, and `AGENT_RELAY_URL`/`A2A_RELAY_URL` remain the explicit override. Consequence: docs can name `agent-relay` for install and status once that directory is on PATH, and any new person-facing fact belongs in `info`, not in a new wrapper.
