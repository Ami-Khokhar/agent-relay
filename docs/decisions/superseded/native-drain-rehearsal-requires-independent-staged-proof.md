# Native drain rehearsal requires independent staged proof

- Status: superseded
- Number until January 2027: D099

The native owner CLI can rehearse against a Python relay without installing an
update. It requires an independently supplied identity, a verified stage under
local state, consumed consent and the same source checkout and running revision.
This keeps admission changes bound to the release the owner staged and limits
release to a hold acquired or recovered by that invocation.
