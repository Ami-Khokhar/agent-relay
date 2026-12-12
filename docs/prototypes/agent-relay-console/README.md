# Agent Relay console: offline design prototype

Open [index.html](index.html) from your local checkout in a browser. On GitHub,
download the HTML first; GitHub's file viewer shows source, not the running
prototype. There is no build, installation, service, or sign-in required.

![Team Board prototype showing fixture tasks, a recent activity column, and the wave at the bottom](preview.png)

This is the approved design prototype, not a shipped console or an extension of
Relay's current read-only `/board/`. All tasks, actors, keys and approvals are
fixtures. State lives in memory and reload resets it. Nothing calls Relay or a
cloud endpoint, uses a credential, launches a process, or stores an approval.
Do not enter real keys or other secrets.

## Try it

- **Team Board:** expand the task that needs approval, open its conversation,
  and use the activity list or thread selector to switch context.
- **API Keys:** create a demo key, then replace or revoke it. The displayed
  string is a non-credential fixture.
- **Cloud Doorway:** switch the simulated Mac offline, request a check, and
  verify it stays queued. Bring the Mac online, approve the fixture, then
  simulate a lost reply. An uncertain outcome holds the claim without automatic
  replay. Approval, denial and pass buttons only affect demo state.
- **Motion and mobile:** use the pause/resume control in the Team Board wave.
  Enable reduced motion in your OS or browser to see the static version.
  At a narrow viewport, the activity column stacks beneath the tasks.
