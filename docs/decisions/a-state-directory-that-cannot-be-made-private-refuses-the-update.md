# A state directory that cannot be made private refuses the update

- Status: accepted
- Number until January 2027: D030

`private_state_dir` created the directory with `mkdir(mode=0o700)`, but that mode does not tighten a directory that already exists: an `XDG_STATE_HOME` or state directory prepared 0755/0777 stayed shared, and the consent record, stage receipts and transaction journal would be written into it. On POSIX the directory is now `chmod 0700` and re-checked, and any group/other bit that remains refuses with a named error; a symlinked, non-directory, unowned or non-canonical directory is refused as before. Non-POSIX hosts cannot express these modes, so they skip the chmod and the group/other check; the canonical-path refusal still applies, and ownership is checked wherever the host exposes a POSIX owner id. Consequence: a shared state directory is either tightened or refused before any consent, stage, prepare or drain, and the relay's startup barrier turns the refusal into `503 update_barrier_active` for every new admission rather than serving next to a world-readable update state.
