# Systemd environment inspection preserves logical directives

- Status: superseded
- Number until January 2027: D043

The repeated-Environment scan previously discarded values accepted by configparser through DEFAULT inheritance or a colon delimiter, and treated continued directives as unrelated physical lines. Inspection now refuses those unsupported environment forms explicitly and folds backslash continuations (skipping comment lines) before classification. Canonical `[Service]` `Environment=` assignments retain order, reset behavior and the internal-checkout check; service definition bytes are never rewritten. An unfinished continuation or an empty physical line while a continuation is pending refuses with a diagnostic naming the cause, so text cannot be folded across an empty physical line. Comment-only lines instead remain ignored within a pending continuation: following text, even one starting with `ExecStartPre=`, belongs to the same environment value rather than a separate service directive. Forbidden directives outside a continuation are still refused.
