# Native release discovery uses a fixed metadata endpoint

- Status: accepted
- Number until January 2027: D082

The native CLI previously selected releases only from metadata provided on standard input. `release check` now fetches the same canonical GitHub release list over TLS without credentials, refuses redirects, and bounds time and response size before passing it to the existing selection logic. Other relay transports remain available; the check does not install releases or replace the scheduled Python checker.
