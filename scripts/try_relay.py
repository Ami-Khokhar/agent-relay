import argparse
import os
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "rust/relay/tests"))


def main():
    parser = argparse.ArgumentParser(
        description="Build this checkout, start its relay with an echo agent in a throwaway home, and run a command "
                    "against it. Without a command you get a shell. Everything is gone when it ends.")
    parser.add_argument("command", nargs=argparse.REMAINDER, help="for example: agent-relay status")
    command = parser.parse_args().command or [os.environ.get("SHELL", "/bin/sh")]
    subprocess.run(["cargo", "build", "--quiet", "--locked", "--manifest-path", str(ROOT / "rust/relay/Cargo.toml")],
                   check=True)
    from helper import BINARY, Relay
    relay = Relay({"id": "echo", "command": "/bin/echo", "allowedRoots": ["/"]}, binary=BINARY)
    path = f"{BINARY.parent}{os.pathsep}{relay.env['PATH']}"
    print(f"relay {BINARY} on port {relay.port}, files in {relay.folder}", file=sys.stderr)
    try:
        return subprocess.run(command, env={**relay.env, "PATH": path}).returncode
    finally:
        relay.close()


if __name__ == "__main__":
    sys.exit(main())
