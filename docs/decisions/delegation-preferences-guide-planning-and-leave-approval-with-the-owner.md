# Delegation preferences guide planning and leave approval with the owner

- Status: accepted
- Number until January 2027: D008

Multi-agent work needs a way to express an owner's desired delegation posture and resource
limits without turning every request into fan-out or giving workers policy authority. Store
preferences locally with global, workspace, session and task scopes, medium defaults, and
explicit conservative and aggressive profiles; expose reads and usage to MCP and HTTP callers.
Workers may submit proposals, but only the owner-facing interactive CLI can approve them.
Preferences have no billing data or dollar limits, and parent lineage remains cooperative, so
these settings are planning controls and resource caps rather than a security boundary.
