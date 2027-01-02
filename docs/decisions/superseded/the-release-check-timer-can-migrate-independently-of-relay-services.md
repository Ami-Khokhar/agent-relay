# The release-check timer can migrate independently of Relay services

- Status: superseded
- Number until January 2027: D013

Owners must be able to replace a legacy automatic update job without rerunning
the full service installer or interrupting in-memory work. The explicit
`install-service.sh --update-timer-only` path validates the checker and timer
settings, touches only the existing update label or units, and reuses the
normal installer's metadata-only command and cadence. It never invokes the
updater or modifies the checkout, wrapper, or Relay and artifact service units.
Linux stops the legacy timer before checking whether its triggered service is
still active; an active service is not stopped and the timer stays paused until
the operator retries (or the user manager starts afresh). On macOS a visibly
active job is refused before detach; the two manager operations are not atomic.
A service-manager error after detachment does not report success and may leave
the timer inactive. Unit files are replaced atomically; Linux verifies canonical
fragments and no drop-ins before it stops or arms the timer. This extends,
rather than changes, the decision that the
checker does not manage the Relay service or apply an update.
