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

from native_release import ORIGIN, PLATFORMS, archives, inspect_archive, profiles


def prepare(source, version, revision, ranked=False):
    manifest = dict(origin=ORIGIN, version=version, engineRevision=revision,
                    rust="1.97.1", zig="0.17.1")
    for key, directory in [("platforms", source), ("ranked", source / "ranked")]:
        if key == "ranked" and not ranked:
            continue
        manifest[key] = {}
        for platform in PLATFORMS:
            data = (directory / f"{platform}.gz").read_bytes()
            inspect_archive(platform, data)
            manifest[key][platform] = hashlib.sha256(data).hexdigest()
    profiles(manifest)
    (source / "native-release.json").write_text(json.dumps(manifest, indent=2) + "\n")


def modules(source, version, revision):
    manifest = json.loads((source / "native-release.json").read_bytes())
    if not re.fullmatch(r"v(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}(?:-rc\.[1-9][0-9]*)?", version):
        raise SystemExit("invalid module version")
    if manifest["version"] != version or manifest["engineRevision"] != revision:
        raise SystemExit("artifact does not match the selected version or commit")
    for platform, name, path, digest in archives(source, manifest):
        data = path.read_bytes()
        if hashlib.sha256(data).hexdigest() != digest:
            raise SystemExit(f"archive mismatch for {name}")
        inspect_archive(platform, data, exports=False)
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
    for _, name, files in modules(source, version, revision):
        dest = repo / name.removeprefix(ORIGIN + "/")
        dest.mkdir(parents=True, exist_ok=True)
        if set(p.name for p in dest.iterdir()) - files.keys():
            raise SystemExit(f"unexpected files in {dest}")
        for filename, contents in files.items():
            (dest / filename).write_bytes(contents)


def stage_module(proxy, name, version, files):
    base = proxy / name / "@v"
    base.mkdir(parents=True)
    (base / f"{version}.mod").write_bytes(files["go.mod"])
    info = {"Version": version, "Time": "2000-01-01T00:00:00Z"}
    (base / f"{version}.info").write_text(json.dumps(info))
    with zipfile.ZipFile(base / f"{version}.zip", "w") as archive:
        for filename, contents in files.items():
            archive.writestr(f"{name}@{version}/{filename}", contents)


def consumer(work, env, version):
    # Load the SDK through the proxy too, so a checkout cannot hide a
    # missing file or dependency in a consumer build.
    sdk = work / "go"
    wrapper = "github.com/jmylchreest/indicis/go"
    files = {p.relative_to(sdk).as_posix(): p.read_bytes() for p in sdk.rglob("*")
             if p.is_file() and (p.name in ("go.mod", "go.sum") or p.suffix == ".go")}
    stage_module(work / "proxy", wrapper, version, files)
    app = work / "consumer"
    app.mkdir()
    shutil.copyfile("scripts/qualification/codec/main.go", app / "main.go")
    shutil.copyfile(sdk / "go.sum", app / "go.sum")
    (app / "go.mod").write_text(f"module example.org/consumer\n\ngo 1.22\n\nrequire {wrapper} {version}\n")
    stores = app / "stores"
    stores.mkdir()
    for profile in ("lib", "ranked"):
        if profile == "ranked":
            args = [f"-replace={ORIGIN}/lib/{p}@{version}={ORIGIN}/ranked/{p}@{version}"
                    for p in PLATFORMS]
            subprocess.run(["go", "mod", "edit", *args], cwd=app, env=env, check=True)
        binary = app / f"{profile}.exe"
        for args in [["mod", "tidy"], ["mod", "verify"], ["build", "-mod=readonly", "-o", str(binary), "."]]:
            subprocess.run(["go", *args], cwd=app, env=env, check=True)
        print(profile, "consumer bytes", binary.stat().st_size)
    before = None
    for profile in ("ranked", "lib"):
        subprocess.run([str(app / f"{profile}.exe"), profile, version, str(stores)],
                       cwd=app, env=env, check=True)
        after = {p: hashlib.sha256(p.read_bytes()).digest() for p in stores.rglob("*") if p.is_file()}
        if before is not None and before != after:
            raise SystemExit("opening a store with the minimal reader changed its contents")
        before = after


def check(source, version, revision, work):
    # Isolate the SDK, module cache and sums. Never resolve a staged version
    # through the public proxy or persist its checksums in the source tree.
    sdk = work / "go"
    shutil.copytree("go", sdk)
    shutil.copytree("crates/indicis/tests", work / "crates/indicis/tests")
    # The static Go parity test runs the standalone asset shipped by embed/go.
    (work / "embed/go").mkdir(parents=True)
    shutil.copyfile("embed/go/search.js", work / "embed/go/search.js")
    shutil.copyfile(source / "native-release.json", work / "native-release.json")
    proxy = work / "proxy"
    env = dict(os.environ, GOWORK="off", CGO_ENABLED="0", GOFLAGS="-modcacherw",
               GOMODCACHE=str(work / "cache"))
    subprocess.run(["go", "mod", "download", "github.com/ebitengine/purego"], cwd=sdk, env=env, check=True)
    env.update(GOPROXY=proxy.as_uri(), GONOPROXY="none", GONOSUMDB=f"{ORIGIN},github.com/jmylchreest/indicis/go")
    requires = []
    for _, name, files in modules(source, version, revision):
        stage_module(proxy, name, version, files)
        if name.startswith(f"{ORIGIN}/lib/"):
            requires.append(f"-require={name}@{version}")
    for args in [["mod", "edit", *requires], ["mod", "download"], ["mod", "verify"]]:
        subprocess.run(["go", *args], cwd=sdk, env=env, check=True)
    subprocess.run([sys.executable, str(Path("scripts/verify-native.py").resolve()), str(source)],
                   cwd=work, env=env, check=True)
    if "ranked" in json.loads((source / "native-release.json").read_bytes()):
        consumer(work, env, version)
    subprocess.run(["go", "test", "-mod=readonly", "-tags", "indicis_local", "-count=1", "./..."],
                   cwd=sdk, env=env, check=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("version")
    parser.add_argument("revision")
    parser.add_argument("--ranked", action="store_true", help="include ranked codecs when preparing")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--prepare", action="store_true", help="record fresh build hashes")
    mode.add_argument("--install", type=Path, help="populate a native repository checkout")
    args = parser.parse_args()
    if args.prepare:
        prepare(args.source, args.version, args.revision, args.ranked)
    elif args.install:
        install(args.source, args.version, args.revision, args.install)
    else:
        with tempfile.TemporaryDirectory() as temp:
            check(args.source.resolve(), args.version, args.revision, Path(temp).resolve())
