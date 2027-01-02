# Projects are owner-scoped identities in the existing workspace store with an optional parent link

- Status: accepted

**Context:** #1005 needed nested projects without adding a second workspace database, role presets or implicit sharing. Existing team data lives in `teams.sqlite3`, and projects must outlive restarts while keeping older flat rows readable.

**Decision:** Projects are rows in `teams.sqlite3` keyed by a stable ID (caller-supplied or generated), scoped to the local `owner`, with `name`, optional `parent_id`, and timestamps. Owner-only routes create, list, read, rename and move them. Reads compute a display path from the parent chain and return the IDs along it. Moves reject self-parenting, descendant cycles and parents owned by another scope. Flat `projectId` values already present in `events.sqlite3` or `peers.sqlite3` stay readable as legacy root projects and usable as parents without rewriting those stores. Nesting is a display placement and grants no permission.

**Consequence:** Later project participants, decisions and composer views reuse these stable IDs and parent paths. A project cannot grant a participant access to a parent or sibling, and no new agent tools are introduced by placement.
