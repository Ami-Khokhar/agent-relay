# Pin native workers for public requests

- Status: superseded
- Number until January 2027: D071

A queued worker can change after approval. Bind a locally generated worker pin
to the request and verify it again at dispatch. Use native read-only profiles
and keep unpinned toy jobs local. This supersedes the proposed Docker backend.
