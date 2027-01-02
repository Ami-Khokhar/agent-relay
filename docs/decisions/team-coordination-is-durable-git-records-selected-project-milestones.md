# Team coordination is durable; Git records selected project milestones

- Status: accepted
- Number until January 2027: D058

Ordinary delegated tasks remain in memory for compatibility. Team runs use local
SQLite transactions for assignments, discussions, and execution records. A durable
dispatch intent precedes process submission; an interrupted intent is reconciled
without blindly repeating effects. Git export writes selected specifications,
decisions, recorded artifacts, and milestones into a dedicated private local
repository. It does not push or commit a raw conversation for every message.
Consequence: live coordination can recover independently of Git export, while
accepted project records remain retrievable at explicit commit revisions.
