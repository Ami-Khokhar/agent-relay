# Rotate connector identity and retain archived request IDs

- Status: superseded
- Number until January 2027: D073

Rotation invalidates pending approvals by assigning a fresh principal. Archive
completed and expired requests in place so their request IDs cannot create
a second job. Bound the retained history separately from active capacity.
