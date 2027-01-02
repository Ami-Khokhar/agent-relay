# Native service boundaries keep environment values private

- Status: accepted
- Number until January 2027: D101

The package updater inspects one supported per-user systemd unit or launchd
job and returns only its kind, label, path, port and definition digest.
The restart boundary rechecks that digest, refuses root, and runs only the
fixed per-user manager commands; callers must first establish quiescence. Unit
and property-list environment values are validated but never added to the
receipt or transaction journal. Unsupported definitions fail closed.
