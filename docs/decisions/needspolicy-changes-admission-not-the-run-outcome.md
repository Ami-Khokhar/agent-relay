# needsPolicy changes admission, not the run outcome

- Status: accepted
- Number until January 2027: D046

A fan-in may tolerate a failed branch without making the run successful. `any` requires a nonempty `needs` list, waits for all needs to become terminal and at least one to complete, and renders status/error markers for non-completed terminal ancestors. Unfinished ancestors remain empty; `all` keeps non-completed terminal ancestors empty too. Failed or skipped branches still fail the run, while cancellation still cancels it. Step views retain the submitted policy (`null` when omitted), and journals predating `needsPolicy` resume with `all` behavior. Consequence: clients must distinguish the fan-in step's success from the whole run's outcome and must not infer live scheduler state from an unfinished ancestor's template output.
