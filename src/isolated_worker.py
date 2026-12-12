"""Fixed Docker boundary for isolated doorway profiles."""
from __future__ import annotations

import re

IMAGE_ID = re.compile(r"sha256:[0-9a-f]{64}\Z")


def valid_image_id(value):
    return isinstance(value, str) and IMAGE_ID.fullmatch(value) is not None


def docker_argv(image_id):
    """Return the enforced, non-configurable runtime policy and image entrypoint args."""
    if not valid_image_id(image_id):
        raise ValueError("doorwayImage must be a sha256 image ID")
    return ["docker", "run", "--rm", "--interactive", "--network=none",
            "--read-only", "--cap-drop=ALL", "--security-opt=no-new-privileges",
            "--pids-limit=128", "--memory=2g", "--cpus=2", "--user=65534:65534",
            "--workdir=/", "--pull=never", image_id]
