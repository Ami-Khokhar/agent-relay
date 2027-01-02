# Device trust uses owner-confirmed pairing and peer HMAC, not network location

- Status: accepted
- Number until January 2027: D112

Two Relays that the owner controls need to recognize each other without treating reachability as identity. Each daemon keeps its existing stable `device-id`, offers a short-lived single-use nonce, and stores a shared secret derived from that nonce. A confirmed device ID cannot be overwritten by a later pair. Each owner confirm marks only the local side; `remote_confirmed` is set only when the other device presents a valid peer MAC to `/v1/peer/confirm`. Later peer calls authenticate with `Authorization: Peer device:unixTime:hmac` over method, path, body and a timestamp within 60 seconds. Permissions and project scopes are stored per peer, and revocation fails closed. Pairing accepts loopback and private addresses, including Tailscale CGNAT, and refuses public hosts. Consequence: a single machine still needs no setup, this path has no public entrance, a reachable stranger cannot speak as a paired device, and pairing still assumes the private path does not expose the nonce.
