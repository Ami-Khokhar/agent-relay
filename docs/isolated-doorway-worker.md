# Isolated doorway worker

An isolated Relay profile pins `doorwayImage` to a Docker image ID written as
`sha256:` followed by 64 lowercase hexadecimal characters. Build the workspace
and worker into that image. Its working directory is `/`.

Relay launches only that image's configured entrypoint. The request input goes
to stdin; Relay credentials and environment variables are not passed to the
container. The container has no host mounts or network, a read-only root
filesystem, dropped Linux capabilities, no-new-privileges, and fixed CPU,
memory, and process limits. Docker output is discarded, and Relay reports
task status and exit code only.

The admission request must repeat the exact registered image ID. Relay checks
the registry image again after queueing and immediately before launch, so a
profile reload that changes or removes the image refuses the queued task.
Use a dedicated Relay instance with a Docker daemon configured for the
intended trust boundary; Docker policy cannot make a compromised host or
daemon trustworthy.

The registry entry contains exactly `id` and `doorwayImage`. The owner client
uses POST /v1/doorway-tasks so an older Relay cannot silently ignore the pin.
Install a trusted Docker CLI in /usr/local/bin, /opt/homebrew/bin or /usr/bin
with local default daemon access under the dedicated worker account. The
CLI gets an empty environment. Verify the image declares no volumes or secrets.
Use disposable synthetic data to verify blocked host file access, blocked
egress, resource limits and cancellation on the target Mac. Inspect stopped
and running containers after daemon failures or abrupt Relay termination.
Cleanup on client failure is best effort. Keep public use disabled until the
target checks and vendor handshake pass.
