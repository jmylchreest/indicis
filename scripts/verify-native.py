"""Verify the selected Go modules and their release build archives."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys

from native_release import ORIGIN, archives


def go(*args):
    return json.loads(subprocess.check_output(
        ["go", *args], cwd="go", env={**os.environ, "GOWORK": "off", "GOFLAGS": "-mod=readonly"}
    ))


def compare(path, expected):
    if hashlib.sha256(path.read_bytes()).hexdigest() != expected:
        raise SystemExit(f"archive mismatch for {path}")


def verify(rebuilt):
    manifest = json.loads(Path("native-release.json").read_text())
    for platform, name, path, want in archives(rebuilt, manifest):
        if name.startswith(f"{ORIGIN}/lib/"):
            mod = go("list", "-m", "-json", name)
            if mod.get("Replace") or mod["Path"] != name or mod["Version"] != manifest["version"]:
                raise SystemExit(f"unexpected selected module for {name}")
            archive = go("mod", "download", "-json", name)
        else:
            # Optional modules must never enter the SDK's default dependency graph.
            archive = go("mod", "download", "-json", f"{name}@{manifest['version']}")
            if archive.get("Replace") or archive["Path"] != name or archive["Version"] != manifest["version"]:
                raise SystemExit(f"unexpected selected module for {name}")
        directory = Path(archive["Dir"])
        compare(directory / "lib.gz", want)
        metadata = json.loads((directory / "manifest.json").read_bytes())
        expected = {key: manifest[key] for key in ("version", "engineRevision", "rust", "zig")}
        expected.update(platform=platform, sha256=want)
        if metadata != expected:
            raise SystemExit(f"module metadata mismatch for {platform}")
        compare(path, want)


if __name__ == "__main__":
    verify(Path(sys.argv[1]))
