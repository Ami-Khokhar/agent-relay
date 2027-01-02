# Native manifest validation uses caller-supplied expectations

- Status: accepted
- Number until January 2027: D097

The native CLI checks a bounded manifest against the caller’s tag and commit, rejects duplicate JSON keys and duplicate or aliased paths, and hashes the exact input bytes. These expectations and the digest do not authenticate the manifest or its origin; later updater stages must independently establish release identity.
