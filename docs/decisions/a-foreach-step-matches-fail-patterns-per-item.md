# A foreach step matches fail patterns per item

- Status: accepted
- Number until January 2027: D027

`failIfOutputMatches` used to be tested against the step's aggregated output, which for a `foreach` step is a JSON array of the item outputs. An anchored pattern then either could not see what an agent reported (`^BLOCKED` never matches a report quoted inside the array) or fired on the serialization itself (`^\[` failed every healthy fan-out). The pattern is now tested against each completed task's own raw output, before the step may complete: one matching item fails the whole step with `output_matched_fail_pattern` and its dependents are skipped, and the step still keeps the JSON array as its output for a caller to inspect. Consequence: matching is per item, so an aggregate-shaped pattern (`^\[`) no longer has a meaning on a `foreach` step, while the other terminal causes keep their precedence — a task that failed, timed out or was cancelled still decides the step before the pattern is read, and `retries`, `repeat` and journals written before the field existed behave exactly as before.
