# Update seams join by manifest digest, unsigned offers store nothing

- Status: accepted
- Number until January 2027: D103

Context: lanes A/B/C/D landed in parallel with three different identity
namespaces (Lane A signed-payload digest, Lane B notice/approval keyed by
that digest, Lane C native binding `identityDigest` from the legacy #697
release identity). Decision (integration E): the signed-metadata check
(CLI and console share `run_signed_check`) downloads only the
`agent-relay-release-metadata.json` asset, verifies it with Lane A, and
stores host-platform candidates; unsigned listings store nothing. Lane C
authorizes activation by joining its binding to the Lane B store on
manifest digest + target commit and requiring
`approval_for_activation`; the binding's legacy digest is never the
approval key, and approved `dataSchema`/`readsDataSchemas` come from the
joined signed candidate. With no notice store present the legacy #697
consent path stays authoritative; once a store exists, approval is
required and fails closed by named error. Consequence: one approval
record governs notice, staging, and activation, and the temporary
unsigned-offer and read-only adapter seams are removed.
