# The installed command reports the port it was installed with, and install never replaces a foreign file

- Status: accepted
- Number until January 2027: D048

This supersedes the port-drift and install-time ownership claims of the decision above. The installer bakes the port it installed with into the wrapper (`AGENT_RELAY_PORT`), so `info` reports the port the service listens on rather than the invoking shell's default. The wrapper carries a marker, and `--uninstall` removes only that wrapper, leaving a foreign file at the same path. Install applies the same ownership rule in the other direction: a symlink or a file it did not write is refused before any write, rather than truncated and reported as installed. Consequence: the installed command names the service's real port without a second copy of the code, and neither install nor uninstall destroys something the installer did not create.
