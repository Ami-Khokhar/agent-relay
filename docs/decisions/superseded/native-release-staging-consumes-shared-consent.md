# Native release staging consumes shared consent

- Status: superseded
- Number until January 2027: D098

The owner-only native staging command consumes the Python-compatible consent under the same lock, then creates and verifies a private detached clone and receipt. Consent remains spent after a failure, so a retry requires a new interactive approval. Staging never activates the release or restarts a service.
