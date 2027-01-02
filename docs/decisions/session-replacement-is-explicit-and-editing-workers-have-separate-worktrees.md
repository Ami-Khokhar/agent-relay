# Session replacement is explicit and editing workers have separate worktrees

- Status: accepted
- Number until January 2027: D059

The existing adapter protocol does not establish native harness session continuity.
A subsequent execution receives relevant recorded context and is represented as a
replacement, never as proof of native memory. Editing workers use verified linked
Git worktrees derived from an allowed source repository and explicit base commit;
the branch, worktree path, source repository, and base revision are recorded with
the dispatch, while resulting commits and review evidence stay lead-authored
artifacts. The lead coordinates integration. Existing worktrees are verified and
preserved, not reset. Consequence: harness differences remain visible and
concurrent edits stay attributable without moving the user's source checkout.
