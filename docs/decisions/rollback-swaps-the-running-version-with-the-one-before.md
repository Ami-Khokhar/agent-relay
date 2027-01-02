# Rollback swaps the running version with the one before

- Status: accepted
- Code: `rust/relay/src/install/mod.rs`, `rust/relay/src/releases/previous.rs`
- Number until January 2027: D146

**Context:** An update deleted the old program when the new one answered. A fault that showed up an hour later had no way back (#1066).

**Decision:** Relay keeps exactly one other version: the programs that the last install, update or rollback replaced. `agent-relay rollback` installs it through the same transaction and health proof as an update, and the version that ran becomes the kept one. So two rollbacks in a row end where they began. Data is copied and restored only when the two versions store it in different shapes. Then each side keeps its own data, and the command says before the typed `yes` what is lost and how old the copy is. The copy that a rollback sets aside is the only one of the work in it. `install` names that work before the `yes`, an update that asks nothing refuses, and `uninstall` keeps it. That copy comes back also when both versions have the same shape. A program is known by its digest, so the kept version has the right name when another build ran on the data last. The number of the shape rises only when the last release cannot work with the new tables: a column that an older version ignores keeps the number, because a rollback would otherwise lose work for nothing. A rollback may start without release approval, as the owner already ran that version.

**Consequence:** A second program stays on the disk, and after a change of the data shape a copy of the data too. 0.4.0 has no `rollback` command, so the command prints the full path of the program that can undo it.
