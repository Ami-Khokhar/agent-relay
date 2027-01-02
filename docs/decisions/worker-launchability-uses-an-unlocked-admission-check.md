# Worker launchability uses an unlocked admission check

- Status: accepted
- Number until January 2027: D012

Discovery reports a live local check for the default invocation. A direct task
checks its effective cwd and command outside the shared lock and refuses a known
blocker before creation, after checking for a replay. Admission rechecks replay
and the registry identity under the lock; filesystem state can still change.
The start of the process is the final check, also for queued work: a start that
fails ends the task and names the reason. Internal
workflow attempts also reach dispatch so failed attempts retain configured retries.
HTTP and unsupported-platform workers remain unverified rather than probed.
