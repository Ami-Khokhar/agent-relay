# Controlled release feed/clock are test-only (E2)

- Status: accepted
- Number until January 2027: D104

The controlled feed (`AGENT_RELAY_RELEASE_FEED_DIR`), clock
(`AGENT_RELAY_RELEASE_NOW`) and delay hooks exist so real CLI/console
processes can be acceptance-tested. They are honored only with an
explicit fixture trust file and no worker/team/task environment;
otherwise the feed refuses and production defaults (GitHub HTTPS,
compiled trust, system clock) apply. Consequence: acceptance gains
real-process evidence without weakening production verification, and a
misconfigured environment fails closed instead of silently fetching.
