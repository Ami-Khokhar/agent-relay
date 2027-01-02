# Owner history federates read views without replaying work

- Status: accepted
- Number until January 2027: D001

Owners need one read-only view across Relay executions and native team/artifact
conversation delivery. Expose paginated task and conversation history plus an
aggregated usage view through owner HTTP, MCP, and CLI interfaces. Task history
contains execution metadata only, without prompts, outputs, or errors;
conversation delivery reports the backing team's acknowledgement or artifact
claim/resolution state. These views never rerun tasks or mutate delivery.
Usage includes task counts, runtime, and input/output character totals; token
totals and missing-report counts depend on adapters reporting structured token
counts and therefore may be incomplete. Consequence: operators can inspect
retained work and delivery state in one place while the source services remain
authoritative and replay requires an explicit new action.
