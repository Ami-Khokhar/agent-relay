#!/usr/bin/env python3
"""Prepare a locally verified release in an independently protected signing job."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile

ROOT = Path(__file__).resolve().parent.parent
FILES = {"agent-relay": "100755", "artifactd": "100755", "LICENSE": "100644",
         "README.txt": "100644", "install-native-service.sh": "100755", "SHA256SUMS": "100644"}
LIMIT = 512 * 1024 * 1024


def unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("duplicate JSON key")
        result[key] = value
    return result


def check_package(archive, manifest, platform, version, commit):
    system, arch = platform.split("-", 1)
    package_arch = "arm64" if arch == "aarch64" else arch
    name = f"agent-relay-native-{system}-{package_arch}"
    if archive.name != name + ".tar.gz":
        raise ValueError("archive name does not match platform")
    data = json.loads(manifest.read_text(), object_pairs_hook=unique_object)
    if any(data.get(k) != v for k, v in {"schema": "agent-relay.update/v1",
           "repository": "Ami-Khokhar/agent-relay", "version": "v" + version,
           "tag": "v" + version, "commit": commit}.items()):
        raise ValueError("manifest release identity does not match")
    prefix = f"native/{system}-{package_arch}/"
    entries = {}
    for item in data["files"]:
        path = item["path"]
        if path.startswith(prefix):
            file = path[len(prefix):]
            if file in entries or file not in FILES:
                raise ValueError("invalid native manifest inventory")
            entries[file] = item
    if set(entries) != set(FILES):
        raise ValueError("native manifest inventory is incomplete")
    hashes = {}
    contents = {}
    with tarfile.open(archive, "r:gz") as tar:
        for member in tar:
            if member.name.rstrip("/") == name and member.isdir():
                continue
            expected_prefix = name + "/"
            if not member.name.startswith(expected_prefix):
                raise ValueError("unexpected archive path")
            file = member.name[len(expected_prefix):]
            if (file not in FILES or file in hashes or not member.isfile()
                    or member.size < 1 or member.size > LIMIT or member.mode & 0o7022):
                raise ValueError("invalid archive entry")
            if not member.mode & 0o400 or (FILES[file] == "100755" and not member.mode & 0o100):
                raise ValueError("package file lacks owner access")
            mode = "100755" if member.mode & 0o111 else "100644"
            if mode != FILES[file] or entries[file].get("mode") != mode:
                raise ValueError("package mode mismatch")
            handle = tar.extractfile(member)
            digest = hashlib.sha256()
            chunks = []
            while True:
                chunk = handle.read(65536)
                if not chunk:
                    break
                digest.update(chunk)
                if file == "SHA256SUMS":
                    chunks.append(chunk)
                    if sum(map(len, chunks)) > 65536:
                        raise ValueError("checksum file too large")
            hashes[file] = digest.hexdigest()
            if entries[file].get("sha256") != hashes[file]:
                raise ValueError("package content does not match manifest")
            if chunks:
                contents[file] = b"".join(chunks).decode("ascii")
    if set(hashes) != set(FILES):
        raise ValueError("archive inventory is incomplete")
    sums = {}
    for line in contents["SHA256SUMS"].splitlines():
        digest, filename = line.split("  ", 1)
        if filename in sums:
            raise ValueError("duplicate checksum entry")
        sums[filename] = digest
    if sums != {k: v for k, v in hashes.items() if k != "SHA256SUMS"}:
        raise ValueError("package checksums do not match")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for option in ("archive", "manifest", "version", "commit", "sequence", "key-file", "key-id", "output-dir", "trust-file"):
        parser.add_argument("--" + option, required=True)
    parser.add_argument("--platform", required=True, choices=("linux-x86_64", "linux-aarch64", "macos-x86_64", "macos-aarch64"))
    parser.add_argument("--data-schema", default="1")
    parser.add_argument("--reads", default="1")
    parser.add_argument("--severity", default="routine")
    parser.add_argument("--category", default="maintenance")
    parser.add_argument("--affected-versions", default="")
    args = parser.parse_args()
    output = Path(args.output_dir).resolve(strict=True)
    if not output.is_dir() or any(output.iterdir()):
        raise ValueError("output directory must be empty")
    trust = Path(args.trust_file)
    if trust.is_symlink() or not trust.is_file():
        raise ValueError("independently approved trust file is required")
    with tempfile.TemporaryDirectory(prefix=".protected-release-", dir=output.parent) as temp:
        stage = Path(temp)
        archive, manifest = stage / Path(args.archive).name, stage / Path(args.manifest).name
        if archive.name == manifest.name:
            raise ValueError("archive and manifest names collide")
        shutil.copyfile(args.archive, archive)
        shutil.copyfile(args.manifest, manifest)
        check_package(archive, manifest, args.platform, args.version, args.commit)
        metadata = stage / "metadata"
        metadata.mkdir()
        cmd = [str(ROOT / "scripts/publish-signed-release.sh")]
        values = vars(args).copy()
        values.update(archive=str(archive), manifest=str(manifest), output_dir=str(metadata), trust_file=str(trust.resolve()))
        for key, value in values.items():
            cmd.extend(["--" + key.replace("_", "-"), value])
        result = subprocess.run(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        if result.returncode:
            raise ValueError("signing or independent verification failed; inspect inputs and approved trust")
        exposed = []
        try:
            for source in (archive, manifest, metadata / "agent-relay-release-metadata.json"):
                destination = output / source.name
                os.link(source, destination)
                exposed.append(destination)
        except OSError:
            for path in exposed:
                path.unlink()
            raise
    print("Verified release files prepared in", output)


if __name__ == "__main__":
    try:
        main()
    except (ValueError, KeyError, TypeError, OSError, tarfile.TarError) as exc:
        print("release preparation refused:", exc, file=sys.stderr)
        sys.exit(1)
