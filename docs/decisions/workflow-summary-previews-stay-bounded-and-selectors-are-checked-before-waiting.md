# Workflow summary previews stay bounded and selectors are checked before waiting

- Status: accepted
- Number until January 2027: D038

A single-line output could fill a summary with the entire transcript, and an absent step selector could wait for the whole run before returning its existing error. Summary `firstLine` is now bounded to 200 characters including a trailing ellipsis on truncation, while `outputChars` retains the full size and the detail view retains the full text. A valid-shaped but absent step is rejected before a long poll. When both selectors are present, the step selector chooses the step and the summary selector chooses its shape; clamped MCP retries preserve both selectors.
