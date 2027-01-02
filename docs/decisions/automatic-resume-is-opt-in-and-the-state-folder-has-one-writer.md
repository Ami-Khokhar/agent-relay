# Automatic resume is opt-in and the state folder has one writer

- Status: accepted
- Number until January 2027: D002

A run limit `auto_resume` (default false) lets the reconciler resume an interrupted editing attempt when its latest attempt is at the current revision and a checkpoint exists. A blocked resume is recorded once as `resume_blocked` with the code, so the loop does not retry every two seconds. The relay holds an exclusive `teams.lock` in its state folder and refuses a second relay with `state_dir_locked`; the OS releases the lock when the process exits. Consequence: automatic recovery is a visible run choice, a bad checkpoint leaves a visible reason instead of a retry loop, and two relays can no longer recover the same state.
