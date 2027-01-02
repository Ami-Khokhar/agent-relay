# Keep cloud job requests on a separate scoped MCP listener

- Status: accepted
- Number until January 2027: D070

The doorway needs to accept requests without extending the local owner
API to the cloud. Use a separate connector key store and fixed-profile tools
(`list_profiles`, `submit_job`, `job_status`). Record a single-use local claim
before Relay dispatch; never replay an ambiguous send. Consequence: the
connector can see approved aliases and its own job ID/status, but never the
Relay task ID, prompt, paths, output, or any owner endpoint.
