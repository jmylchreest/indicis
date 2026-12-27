"""Verify the five selected Go modules and their release build archives."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys

PLATFORMS = {"linux_amd64", "linux_arm64", "darwin_amd64", "darwin_arm64", "windows_amd64"}
ORIGIN = "github.com/jmylchreest/indicis-go"


def go(*args):
    return json.loads(subprocess.check_output(
        ["go", *args], cwd="go", env={**os.environ, "GOWORK": "off", "GOFLAGS": "-mod=readonly"}
    ))


def compare(path, expected):
    if hashlib.sha256(path.read_bytes()).hexdigest() != expected:
        raise SystemExit(f"archive mismatch for {path}")


def verify(rebuilt):
    manifest = json.loads(Path("native-release.json").read_text())
    if manifest["origin"] != ORIGIN or set(manifest["platforms"]) != PLATFORMS:
        raise SystemExit("unexpected origin or incomplete native platform set")
    for platform in sorted(PLATFORMS):
        name = f"{ORIGIN}/lib/{platform}"
        mod = go("list", "-m", "-json", name)
        if mod.get("Replace") or mod["Path"] != name or mod["Version"] != manifest["version"]:
            raise SystemExit(f"unexpected selected module for {name}")
        archive = go("mod", "download", "-json", name)
        want = manifest["platforms"][platform]
        directory = Path(archive["Dir"])
        compare(directory / "lib.gz", want)
        metadata = json.loads((directory / "manifest.json").read_bytes())
        expected = {key: manifest[key] for key in ("version", "engineRevision", "rust", "zig")}
        expected.update(platform=platform, sha256=want)
        if metadata != expected:
            raise SystemExit(f"module metadata mismatch for {platform}")
        compare(rebuilt / f"{platform}.gz", want)


if __name__ == "__main__":
    verify(Path(sys.argv[1]))
