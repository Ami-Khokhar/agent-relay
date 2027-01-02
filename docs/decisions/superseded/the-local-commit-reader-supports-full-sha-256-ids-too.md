# The local commit reader supports full SHA-256 IDs too

- Status: superseded
- Number until January 2027: D045

This supersedes the 40-character ceiling in "Fresh instructions keep their original bound and invalid commit metadata stays unknown". The reader accepts the existing 7–40 lowercase-hex form or a full 64-character lowercase-hex SHA-256 ID, displaying the first seven characters in either case. Lengths 41–63 remain refused deliberately: they are neither the existing short/SHA-1 form nor a full SHA-256 ID. Consequence: real SHA-256 loose, packed and detached checkouts retain their notices without widening acceptance to malformed intermediate-length metadata; git is still never executed by the MCP reader.
