# Jev task screening

`src/doorway_jev.py` exposes `screen(task, policy, key)`. The trusted caller supplies the task and a local, public policy rubric. Jev receives both in one HTTPS POST to TypeSafe SystemOne, with six independent Noul questions: insufficient context, policy scope, sensitive access, instruction override, irreversible harm, and external effects. The key is sent only in the Authorization header; the client does not log request data, keys, response bodies, or provider errors.

The request uses the documented Noul form (`{"type":"noul","instructions":"..."}`) for each question. Answers must use `{"type":"noul","noul": number}` with a score in the inclusive range 0 to 1. Duplicate JSON keys, missing or extra answers, and malformed scores are rejected. The client uses `jev-latest`, a five-second timeout, a 32 KB request and response limit, disables redirects, and makes no retries. Any transport or validation error returns `hold`.

## Illustrative thresholds

These are conservative starting thresholds, not a safety guarantee or substitute for a domain-specific review:

- `allow`: every score is at most `0.05`.
- `review`: any score is above `0.05` and below `0.75`.
- `deny`: any substantive risk score (excluding context uncertainty) is at least `0.95`.
- `escalate`: insufficient-context score above `0.05`, or any score at least `0.75` and below `0.95`.
- `hold`: insufficient evidence to validate the response.

Jev makes the judgments; local code applies the outcome thresholds. The response is not authority to execute a task. Treat `review` and `escalate` as stops pending the relevant human decision, and do not proceed on `hold`.

Tests use a fake HTTP opener. They do not contact TypeSafe or require credentials.
