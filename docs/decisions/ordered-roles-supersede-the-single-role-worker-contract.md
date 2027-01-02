# Ordered roles supersede the single-role worker contract

- Status: accepted
- Number until January 2027: D005

This supersedes "A worker carries a role, and the role carries its instructions". An agent now declares `roles`, an ordered list of ids from the top-level registry map; the first is the default for a direct task, and the older `role` string remains a one-role alias (setting both is an error). `GET /v1/agents` reports the full `roles` list plus `role`/`roleDescription` for the first, never the instructions. A team participant's role resolves from the same map: an agent's declared list bounds the roles it may play, otherwise the registry role is the compatibility path, and a stored role the registry no longer defines resolves to no instructions with `roleUnresolved: true` on the attempt and roster. Consequence: the same harness can be registered once and routed across roles without a second instruction source, while an old team row still loads and reports the missing role instead of crashing.
