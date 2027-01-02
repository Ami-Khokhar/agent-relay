# A known doorway admission refusal is not an unknown dispatch

- Status: accepted
- Number until January 2027: D068

A Relay owner API response is evidence of non-dispatch only when it is a
complete bounded JSON document matching an explicit pre-enqueue status/error
pair. Those claims finish as `refused`; only the operator gets the diagnostic
code. Transport failures, redirects, 5xx, and other responses remain ambiguous,
preserve their single-use claim and require local reconciliation. Neither
outcome retries a prior request automatically.
