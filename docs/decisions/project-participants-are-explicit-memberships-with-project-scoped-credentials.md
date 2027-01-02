# Project participants are explicit memberships with project-scoped credentials and references

- Status: accepted

**Context:** #1009 needed projects to move between empty, solo, peer and team use without a lead or team role, and without rewriting history or inheriting team access. Removing a member has to stop later reads and deliveries.

**Decision:** Membership lives in `project_participants`; adding a member mints a hashed project-scoped credential in `project_credentials`, and removing deletes both rows without touching decisions, threads, authors, links or deliveries. A credential reaches only its own project: its read and inbox routes, and its [questions to the owner](an-agent-of-the-project-passes-the-owners-words-on-with-or-without-a-lead.md). The owner sends explicit project deliveries to one or all current participants. Team runs and sessions are attached as `project_links` references only: linking validates the referenced ID, grants no access to it, and does not alter team execution, dispatch, messages or permissions.

**Consequence:** Membership changes preserve existing record IDs and wording. A removed member's old credential is refused on project and inbox reads, broadcast deliveries exclude removed members, and separately authorized team access still works when project membership is removed. No sibling, parent or linked resource becomes implicitly visible.
