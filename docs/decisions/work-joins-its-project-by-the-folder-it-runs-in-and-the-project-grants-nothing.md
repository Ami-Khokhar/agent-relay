# Work joins its project by the folder it runs in, and the project grants nothing

- Status: accepted
- Code: `rust/relay/src/projects/folders.rs`
- Number until January 2027: D150

**Context:** #1064 needed work to belong to a project without anyone linking it. Relay knows the folder of each task before it starts.

**Decision:** A child task that names no folder takes the project of its parent, and a team task takes that of its run. Otherwise the longest known project folder that covers the task's folder wins, then the main repository of the folder, which becomes a new project when it has none. A known folder that is a repository covers only that repository, so a repository, worktree or submodule inside it has the same project whichever ran first. Any other known folder covers everything in it. A folder outside git has no project. `project_folders` maps folders to projects and `run_projects` maps runs to projects, both in `teams.sqlite3`. A run has its own table because an older Relay inserts into `runs` by position. History stores the project ID and never the folder (D001). The lookup runs before the engine lock with a limit of one second. A refused submission creates no project: Relay creates one only after every check has passed, outside the lock, and then checks again. A team dispatch is authorized before its lookup. When the lookup fails, the task starts without a project and the log names the task and the reason, without the folder. The owner can name a project for a task and can move a folder. Work that already joined keeps its project.

**Consequence:** A project sorts work and changes no permission, limit or policy. A paired device gets the same task events as before, and an event names its project only to a device that lists it.
