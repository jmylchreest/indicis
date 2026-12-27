"""Build the same module files for pre-publication tests and the native repository."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import zipfile

ORIGIN = "github.com/jmylchreest/indicis-go"
PLATFORMS = ("darwin_amd64", "darwin_arm64", "linux_amd64", "linux_arm64", "windows_amd64")


def prepare(source, version, revision):
    manifest = dict(origin=ORIGIN, version=version, engineRevision=revision,
                    rust="1.97.1", zig="0.17.1", platforms={})
    for platform in PLATFORMS:
        data = (source / f"{platform}.gz").read_bytes()
        manifest["platforms"][platform] = hashlib.sha256(data).hexdigest()
    (source / "native-release.json").write_text(json.dumps(manifest, indent=2) + "\n")


def modules(source, version, revision):
    manifest = json.loads((source / "native-release.json").read_bytes())
    if not re.fullmatch(r"v(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}(?:-rc\.[1-9][0-9]*)?", version):
        raise SystemExit("invalid module version")
    if (manifest["origin"] != ORIGIN or manifest["version"] != version
            or manifest["engineRevision"] != revision or set(manifest["platforms"]) != set(PLATFORMS)):
        raise SystemExit("artifact does not match the selected version, commit or platforms")
    for platform in PLATFORMS:
        data = (source / f"{platform}.gz").read_bytes()
        digest = hashlib.sha256(data).hexdigest()
        if digest != manifest["platforms"][platform]:
            raise SystemExit(f"archive mismatch for {platform}")
        name = f"{ORIGIN}/lib/{platform}"
        meta = dict(platform=platform, version=version, engineRevision=revision,
                    sha256=digest, rust=manifest["rust"], zig=manifest["zig"])
        yield platform, name, {
            "lib.gz": data,
            "go.mod": f"module {name}\n\ngo 1.21\n".encode(),
            "lib.go": (f'package {platform}\n\nimport _ "embed"\n\n'
                       f'// Library holds the gzip-compressed native library for {platform}.\n'
                       '//\n//go:embed lib.gz\nvar Library []byte\n').encode(),
            "manifest.json": (json.dumps(meta, indent=2) + "\n").encode(),
        }


def install(source, version, revision, repo):
    for platform, _, files in modules(source, version, revision):
        dest = repo / "lib" / platform
        dest.mkdir(parents=True, exist_ok=True)
        if set(p.name for p in dest.iterdir()) - files.keys():
            raise SystemExit(f"unexpected files in {dest}")
        for filename, contents in files.items():
            (dest / filename).write_bytes(contents)


def check(source, version, revision, work):
    # Isolate the SDK, module cache and sums. Never resolve a staged version
    # through the public proxy or persist its checksums in the source tree.
    sdk = work / "go"
    shutil.copytree("go", sdk)
    shutil.copytree("crates/indicis/tests", work / "crates/indicis/tests")
    shutil.copyfile(source / "native-release.json", work / "native-release.json")
    proxy = work / "proxy"
    env = dict(os.environ, GOWORK="off", CGO_ENABLED="0", GOFLAGS="-modcacherw",
               GOMODCACHE=str(work / "cache"))
    subprocess.run(["go", "mod", "download", "github.com/ebitengine/purego"], cwd=sdk, env=env, check=True)
    env.update(GOPROXY=proxy.as_uri(), GONOPROXY="none", GONOSUMDB=f"{ORIGIN}/lib")
    requires = []
    for _, name, files in modules(source, version, revision):
        base = proxy / name / "@v"
        base.mkdir(parents=True)
        (base / f"{version}.mod").write_bytes(files["go.mod"])
        info = {"Version": version, "Time": "2000-01-01T00:00:00Z"}
        (base / f"{version}.info").write_text(json.dumps(info))
        with zipfile.ZipFile(base / f"{version}.zip", "w") as archive:
            for filename, contents in files.items():
                archive.writestr(f"{name}@{version}/{filename}", contents)
        requires.append(f"-require={name}@{version}")
    for args in [["mod", "edit", *requires], ["mod", "download"], ["mod", "verify"]]:
        subprocess.run(["go", *args], cwd=sdk, env=env, check=True)
    subprocess.run([sys.executable, str(Path("scripts/verify-native.py").resolve()), str(source)],
                   cwd=work, env=env, check=True)
    subprocess.run(["go", "test", "-mod=readonly", "-tags", "indicis_local", "-count=1", "./..."],
                   cwd=sdk, env=env, check=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("version")
    parser.add_argument("revision")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--prepare", action="store_true", help="record fresh build hashes")
    mode.add_argument("--install", type=Path, help="populate a native repository checkout")
    args = parser.parse_args()
    if args.prepare:
        prepare(args.source, args.version, args.revision)
    elif args.install:
        install(args.source, args.version, args.revision, args.install)
    else:
        with tempfile.TemporaryDirectory() as temp:
            check(args.source.resolve(), args.version, args.revision, Path(temp).resolve())
