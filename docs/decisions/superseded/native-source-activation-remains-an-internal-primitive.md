# Native source activation remains an internal primitive

- Status: superseded
- Number until January 2027: D100

Native source activation and rollback operate only on an exact journaled commit
in a clean canonical checkout, using an isolated local Git fetch from the
verified stage. The caller must hold the transaction lock and verify the stage
receipt, manifest and inventory before the source swap; the primitives do not
advance the journal or restart a service. The revision and owned admission
barrier must be proven after a restart before activation can be finalized. No
native activation command is exposed until that orchestration is implemented.
