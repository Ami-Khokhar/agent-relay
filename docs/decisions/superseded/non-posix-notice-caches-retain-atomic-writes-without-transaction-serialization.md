# Non-POSIX notice caches retain atomic writes without transaction serialization

- Status: superseded
- Number until January 2027: D025

This supersedes the POSIX-only support claim in the sibling-lock decision above. The cache
continues to work on non-POSIX systems using user-cache defaults and atomic replacement,
but only POSIX transactions use the cross-process lock, so concurrent non-POSIX clients
can deliver duplicate notices. README and DESIGN describe that limitation rather than
promising cross-process deduplication everywhere. The 256-character version bound applies
to discovered tags, cached offers and the stable tags resolved by release_identity before
any HTTP request. For cached offers, the version bound together with bounded notes keeps
legitimate offers within the 32 KiB read cap.
