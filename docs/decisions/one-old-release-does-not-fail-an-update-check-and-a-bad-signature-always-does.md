# One old release does not fail an update check, and a bad signature always does

- Status: accepted
- Number until January 2027: D107

**Context:** The checker verified every signed release in the feed and stopped at the first rejection. A feed keeps its old releases, so one expired or already installed release hid a newer one, and an up-to-date install reported a failed check.

**Decision:** Rejections made after the signature check that only mean "no longer on offer" skip that release and report the reason. A signed, unexpired release that is not newer means the install is up to date. A bad signature, an unknown key, malformed metadata or a reused sequence still fails the whole check, and so does a feed with nothing but skipped releases.

**Consequence:** Tampering and a frozen feed stay visible. A retired signing key must stay trusted until its releases leave the feed.
