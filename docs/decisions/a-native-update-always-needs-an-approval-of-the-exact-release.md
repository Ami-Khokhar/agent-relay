# A native update always needs an approval of the exact release

- Status: accepted
- Code: `rust/relay/src/releases/activation.rs`
- Number until January 2027: D116

**Context:** "Update seams join by manifest digest, unsigned offers store nothing" kept a fallback: without a notice store, `prepare-native` and `apply-native` went ahead. Nothing on that path asked the owner anything, so a package could be installed with no consent at all. #721 requires that with no approval nothing is downloaded, paused, installed or restarted, and #722 that only direct local owner approval authorizes download and staging.

**Decision:** `prepare-native` and `apply-native` refuse with `not_approved` unless the notice store holds an approval of this exact release for this installation. This supersedes the sentence "With no notice store present the legacy #697 consent path stays authoritative". No option skips the approval. `status-native` and `recover-native` need none, so a transaction prepared by an older version can be cancelled but not activated, and an interrupted update can always be finished.

**Consequence:** A native update needs signed release metadata, a hand-installed package included. While the compiled trust store has no key, no release can be approved and so none can be installed with these commands.
