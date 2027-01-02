# prepare-activation proves the checkout against the stage receipt's source commit

- Status: superseded
- Number until January 2027: D016

`prepare-activation` compared the active checkout's HEAD with the approved
release's target commit and refused otherwise, so the real public flow could
never pass its own activation: `activate` requires the checkout at the
transaction's starting revision — the running relay's commit, which equals the
checkout the relay was started from — while the target commit exists only in
the private stage until the swap. The checkout proof now compares against the
stage receipt's bound `sourceCommit` (and its `sourceRoot`), which is exactly
what "changed since staging" means, while release drift stays covered by the
identity-digest comparison. Consequence: an update flows approve → stage →
prepare → activate with the checkout at the old revision throughout, and a
checkout mutated between staging and preparation is still refused before any
drain effect. The acquired drain's revision is then compared with that same
`sourceCommit`, so the claim above is enforced rather than assumed: when
`scripts/update.sh` has fast-forwarded the checkout while its restart is
deferred, the running relay is still at the old commit, and preparation now
refuses by name — releasing the hold it just acquired and journaling nothing —
instead of closing admission for a transaction `activate` can only refuse. The
integrated acceptance suite
(`test/test_safe_update_acceptance.py`) fails without this fix.
