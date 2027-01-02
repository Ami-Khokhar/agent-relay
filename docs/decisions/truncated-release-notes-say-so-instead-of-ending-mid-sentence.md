# Truncated release notes say so instead of ending mid-sentence

- Status: accepted
- Number until January 2027: D026

A release body longer than the 2000-character notes bound is stored as an excerpt, but nothing distinguished that excerpt from a complete body: the CLI printed it as "Release notes" and `check_updates` returned it as `releaseNotes`. `discover()` now records `notesTruncated` in the offer (true when the cleaned body exceeded the bound), the private cache validates and keeps that flag (an absent flag reads as false, so offers written before it remain valid), the CLI prints the bound and the canonical release URL when it is set, and `check_updates` returns `releaseNotesTruncated` beside the notes. Consequence: every reader can tell an excerpt from the whole body and send the person to the release URL for the rest; the notes stay bounded untrusted data.
