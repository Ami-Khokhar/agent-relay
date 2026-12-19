---
name: verify-work
description: Verify a coding change and assess its product quality before delivery. Use when checking your own work or reviewing whether a change meets its intended outcome.
---

# Verify work

Use this workflow for your own changes as well as reviews. Scale the effort to
what could go wrong and the evidence already available. A small copy edit needs
less evidence than a migration or a change that can lose user data.

1. Derive observable acceptance criteria from the request, existing contracts
   and affected users. Include important behavior that must stay unchanged.
   Resolve material ambiguity when possible and state assumptions that remain.
2. Choose evidence for each claim based on its risk. Exercise the real user
   workflow through the public interface when practical, including relevant
   boundaries and failure paths. Use existing checks where they fit. Inspect
   the actual output and side effects instead of relying only on an exit code.
3. Decide expected results independently from the implementation, using the
   request, a documented contract, a known example or a trusted reference.
   Avoid treating the code under test as its own oracle. Where useful, use a
   negative control that deliberately breaks or omits the behavior and confirm
   the check fails for the intended reason. Restore the change and rerun it.
4. Confirm the evidence applies to the intended build, revision, configuration
   and state. Watch for stale processes, caches, fixtures and skipped checks.
   Use disposable data and safe boundaries. Do not trigger irreversible or
   external side effects without authorization.
5. Critique the result as a user would. Consider whether it solves the problem,
   whether the flow is understandable and consistent, and whether errors and
   edge cases leave the user able to proceed. Inspect a rendered interface when
   visual quality matters. Fix material problems within scope and repeat the
   relevant checks after each fix.
6. Report each material claim as verified, failed or unverified with concise
   evidence and its limits. State actual failures, skips, assumptions and
   unavailable environments. Do not turn a partial check into a broader claim.
   Stop when the evidence is sufficient for the risk and avoid redundant work.

For example, a form change can be checked by submitting valid and invalid data,
inspecting the displayed result and stored record, and confirming a broken
validation rule makes the relevant check fail. A documentation change can be
checked against the current interface and by following its instructions in a
safe environment. If a production-only integration cannot be exercised, report
that claim as unverified and describe the substitute evidence.

For Relay changes to manual Doorway approval or claims, also consult
[verify-doorway-claims](../verify-doorway-claims/SKILL.md). For Relay addressed
message delivery, claims or acknowledgments, consult
[verify-message-delivery](../verify-message-delivery/SKILL.md).
