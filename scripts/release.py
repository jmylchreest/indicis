"""Coordinate existing publication workflows from a tested main commit."""
import hashlib
import io
import json
import os
from pathlib import Path
import re
from urllib.error import URLError
import subprocess
import tarfile
import tempfile
import time
import tomllib
from urllib.request import urlopen

from native_release import ORIGIN, PLATFORMS, profiles

REPO = "jmylchreest/indicis"
NATIVE = "https://" + ORIGIN + ".git"
WORKFLOWS = ("ci.yml", "matrix.yml", "benchmarks.yml")
MODULES = ("go", "examples/bolt", "examples/static/go")
MANIFEST = "native-release.json"


def require(ok, message):
    if not ok:
        raise SystemExit(message)


def run(*args, **kwargs):
    return subprocess.check_output(args, text=True, **kwargs).strip()


def retry(operation):
    """Absorb short registry propagation and API outages on read-only calls."""
    for attempt in range(12):
        try:
            return operation()
        except (subprocess.CalledProcessError, URLError):
            if attempt == 11:
                raise
            time.sleep(20)


def api(path, data=None):
    args = ["gh", "api", f"repos/{REPO}/{path}"]
    if data is None:
        return retry(lambda: json.loads(run(*args)))
    return json.loads(run(*args, "--input", "-", input=json.dumps(data)) or "null")


def head(sha):
    require(api("git/ref/heads/main")["object"]["sha"] == sha, "main advanced, stopping")


def release_notes(version, text):
    title = f"## [{version[1:]}] - "
    return next((section.partition("\n")[2].strip() for section in
                 re.split(r"(?m)(?=^## )", text) if section.startswith(title)), "")


def signal(version, notes, previous, requested):
    if requested:
        require(requested == version and notes, "requested version does not match main")
        return True
    return bool(notes and not release_notes(version, previous))


def wait(run_id, sha):
    print("Checking", f"https://github.com/{REPO}/actions/runs/{run_id}")
    retried = set()
    while True:
        info = api(f"actions/runs/{run_id}")
        require(info["head_sha"] == sha, "unexpected workflow revision")
        if info["status"] != "completed":
            time.sleep(30)
            continue
        if info["conclusion"] == "success":
            return
        # Retry only unassigned hosted runners. Never retry a failing test.
        jobs = api(f"actions/runs/{run_id}/jobs?per_page=100")["jobs"]
        bad = [j for j in jobs if j["conclusion"] not in ("success", "skipped")]
        attempt = info["run_attempt"]
        require(bad and attempt < 4 and attempt not in retried, "workflow failed")
        for j in bad:
            require(j["conclusion"] == "cancelled" and any(
                "not acquired by Runner" in a["message"]
                for a in api(f"check-runs/{j['id']}/annotations")), "workflow did not pass")
        retried.add(attempt)
        flags = ["--job", str(bad[0]["id"])] if len(bad) == 1 else ["--failed"]
        run("gh", "run", "rerun", str(run_id), *flags)
        time.sleep(30)


def dispatch(workflow, branch, **inputs):
    return api(f"actions/workflows/{workflow}/dispatches",
               {"ref": branch, "inputs": inputs, "return_run_details": True})["workflow_run_id"]


def qualify(sha, branch, pushed=False):
    if pushed:
        for _ in range(30):
            runs = api(f"actions/runs?head_sha={sha}&event=push&branch=main")["workflow_runs"]
            ids = {r["path"].split("/")[-1]: r["id"] for r in reversed(runs)}
            if all(w in ids for w in WORKFLOWS):
                break
            time.sleep(10)
        else:
            raise SystemExit("missing main checks")
    else:
        ids = {w: dispatch(w, branch) for w in WORKFLOWS}
    for w in WORKFLOWS:
        wait(ids[w], sha)
    return ids["ci.yml"]


def tag_commit(remote, names):
    refs = {}
    for line in run("git", "ls-remote", "--tags", remote).splitlines():
        sha, ref = line.split()
        refs[ref.removeprefix("refs/tags/")] = sha
    if not any(name in refs for name in names):
        return None
    commits = {refs.get(name + "^{}", refs.get(name)) for name in names}
    require(None not in commits and len(commits) == 1, "partial or inconsistent tag set")
    return commits.pop()


def native(version, sha):
    tags = [f"{p}/{arch}/{version}" for p in ("lib", "ranked") for arch in PLATFORMS]
    commit = tag_commit(NATIVE, tags)
    expected = None
    if not commit:
        for dry in (True, False):
            head(sha)
            rid = dispatch("publish-native-libs.yml", "main", version=version,
                           dry_run=dry, manifest_sha256=expected or "")
            wait(rid, sha)
            with tempfile.TemporaryDirectory() as tmp:
                run("gh", "run", "download", str(rid), "-n", f"published-native-libs-{version}",
                    "-D", tmp)
                data = Path(tmp, MANIFEST).read_bytes()
                manifest = json.loads(data)
                require(manifest["engineRevision"] == sha and manifest["version"] == version
                        and "ranked" in profiles(manifest), "wrong native release")
                digest = hashlib.sha256(data).hexdigest()
                require(expected in (None, digest), "native rebuild differs from dry run")
                expected = digest
        commit = tag_commit(NATIVE, tags)
        require(commit, "missing native tags")
    # Reconstruct from immutable published files so a resume needs no old artifacts.
    with tempfile.TemporaryDirectory() as tmp:
        run("git", "clone", "--depth=1", "--branch", tags[0], NATIVE, tmp)
        require(run("git", "rev-parse", "HEAD", cwd=tmp) == commit, "native tags changed")
        result = dict(origin=ORIGIN, version=version, engineRevision=sha)
        for key, folder in (("platforms", "lib"), ("ranked", "ranked")):
            values = {}
            for arch in PLATFORMS:
                path = Path(tmp, folder, arch)
                meta = json.loads((path / "manifest.json").read_bytes())
                for tool in ("rust", "zig"):
                    result.setdefault(tool, meta[tool])
                    require(result[tool] == meta[tool], "mixed toolchains")
                values[arch] = hashlib.sha256((path / "lib.gz").read_bytes()).hexdigest()
                require(meta["engineRevision"] == sha and meta["version"] == version
                        and meta["platform"] == arch and meta["sha256"] == values[arch],
                        "native tag already used for different content")
            result[key] = values
    profiles(result)
    data = (json.dumps(result, indent=2) + "\n").encode()
    require(expected in (None, hashlib.sha256(data).hexdigest()), "published manifest mismatch")
    return data


def edit_pins(data):
    version = json.loads(data)["version"]
    Path(MANIFEST).write_bytes(data)
    # Wait for all public names before editing any module file.
    def download():
        for profile in ("lib", "ranked"):
            for arch in PLATFORMS:
                run("go", "mod", "download", f"{ORIGIN}/{profile}/{arch}@{version}", cwd="go")
    retry(download)
    for folder in MODULES:
        args = [f"-require={ORIGIN}/lib/{arch}@{version}" for arch in PLATFORMS]
        run("go", "mod", "edit", *args, cwd=folder)
        run("go", "mod", "tidy", cwd=folder)
        run("go", "mod", "verify", cwd=folder)
    for name in run("git", "diff", "--name-only").splitlines():
        if name == MANIFEST:
            continue
        require(name in {f"{m}/go.{ext}" for m in MODULES for ext in ("mod", "sum")},
                "unexpected generated file")
        for line in run("git", "diff", "-U0", "--", name).splitlines():
            if line.startswith(("+", "-")) and not line.startswith(("+++", "---")):
                require(line[1:].strip().startswith(ORIGIN + "/lib/"), "unrelated dependency change")
    files = [MANIFEST] + [f"{m}/go.{ext}" for m in MODULES for ext in ("mod", "sum")]
    run("git", "add", "--", *files)
    return run("git", "write-tree")


def merge_pins(version, source, data):
    branch = "release/pins-" + version
    tree = edit_pins(data)
    head(source)
    remote = run("git", "ls-remote", "--heads", "origin", f"refs/heads/{branch}")
    if remote:
        run("git", "fetch", "origin", branch)
        sha = run("git", "rev-parse", "FETCH_HEAD")
        require(run("git", "show", "-s", "--format=%P %T", sha) == f"{source} {tree}",
                "existing pin branch differs from generated change")
    else:
        run("git", "commit", "-m", f"chore: pin native libraries for {version}")
        sha = run("git", "rev-parse", "HEAD")
        require(run("git", "rev-parse", "HEAD^{tree}") == tree, "unexpected staged changes")
        run("git", "push", "origin", f"{sha}:refs/heads/{branch}")
    prs = api(f"pulls?state=open&base=main&head=jmylchreest:{branch}")
    pr = prs[0] if prs else api("pulls", {
        "base": "main", "head": branch, "title": f"chore: pin native libraries for {version}",
        "body": f"Generated from {source}. The release job explicitly dispatches CI and both benchmark workflows on {sha}."})
    require(pr["head"]["sha"] == sha, "pin branch changed")
    print(pr["html_url"])
    qualify(sha, branch)
    head(source)
    merged = json.loads(run("gh", "api", "-X", "PUT", f"repos/{REPO}/pulls/{pr['number']}/merge",
                            "-f", f"sha={sha}", "-f", "merge_method=merge"))
    require(merged["merged"], "pin PR was not merged")
    final = merged["sha"]
    run("git", "fetch", "origin", "main")
    require(run("git", "rev-parse", final + "^{tree}") == tree, "merged tree changed")
    return final


def public_check(version, sha):
    index = urlopen("https://index.crates.io/in/di/indicis", timeout=30).read()
    entry = next((d for d in map(json.loads, index.splitlines()) if d["vers"] == version[1:]), None)
    if entry is None:
        return False
    data = urlopen(f"https://static.crates.io/crates/indicis/indicis-{version[1:]}.crate",
                   timeout=30).read()
    require(not entry["yanked"] and hashlib.sha256(data).hexdigest() == entry["cksum"],
            "unexpected crates.io bytes")
    with tarfile.open(fileobj=io.BytesIO(data)) as archive:
        info = json.load(archive.extractfile(f"indicis-{version[1:]}/.cargo_vcs_info.json"))
        require(info["git"]["sha1"] == sha and not info["git"].get("dirty"), "wrong crate revision")
    return True


def finish(version, sha, notes):
    head(sha)
    run("git", "checkout", "--detach", sha)
    ci = qualify(sha, "main")
    head(sha)
    names = [prefix + version for prefix in ("", "go/", "embed/go/")]
    existing = tag_commit("origin", names)
    require(existing in (None, sha), "release tag conflict")
    if existing is None:
        for name in names:
            run("git", "tag", "-a", name, sha, "-m", f"Release {name}")
        run("git", "push", "--atomic", "origin", *(f"refs/tags/{n}" for n in names))
    require(tag_commit("origin", names) == sha, "release tags diverged")
    # GITHUB_TOKEN tag pushes do not automatically trigger other workflows.
    if not retry(lambda: public_check(version, sha)):
        head(sha)
        wait(dispatch("publish.yml", "main", version=version[1:], ci_run=str(ci)), sha)
    for _ in range(30):
        if retry(lambda: public_check(version, sha)):
            break
        time.sleep(20)
    else:
        raise SystemExit("crate did not propagate")
    with tempfile.TemporaryDirectory() as tmp:
        run("go", "mod", "init", "example.org/verify", cwd=tmp)
        retry(lambda: run("go", "get", *(f"github.com/{REPO}/{m}@{version}" for m in ("go", "embed/go")),
            cwd=tmp, env={**os.environ, "GOPROXY": "https://proxy.golang.org,direct"}))
        run("go", "mod", "verify", cwd=tmp)
        run("go", "build", f"github.com/{REPO}/go", f"github.com/{REPO}/embed/go", cwd=tmp)
    head(sha)
    if not any(r["tag_name"] == version for r in api("releases?per_page=100")):
        run("gh", "release", "create", version, "--verify-tag", "--latest",
            "--title", f"Indicis {version[1:]}", "--notes", notes)
    release = api(f"releases/tags/{version}")
    require(not release["draft"] and not release["prerelease"], "release not public")
    print(release["html_url"])


def main():
    sha = os.environ["GITHUB_SHA"]
    version = "v" + tomllib.loads(Path("Cargo.toml").read_text())["workspace"]["package"]["version"]
    require(re.fullmatch(r"v(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)", version), "not a stable version")
    notes = release_notes(version, Path("CHANGELOG.md").read_text())
    requested = os.environ.get("REQUESTED")
    before = os.environ.get("BEFORE")
    old = run("git", "show", f"{before}:CHANGELOG.md") if before else ""
    if not signal(version, notes, old, requested):
        print("No new matching release entry")
        return
    head(sha)
    pinned = json.loads(Path(MANIFEST).read_text())
    if pinned["version"] == version:
        require(requested, "unexpected existing pins")
        source = pinned["engineRevision"]
        data = native(version, source)
        require(data == Path(MANIFEST).read_bytes(), "unexpected existing pins")
        require(run("git", "rev-parse", "HEAD^1") == source, "resume only from the pin merge")
        run("git", "checkout", "--detach", source)
        require(edit_pins(data) == run("git", "rev-parse", sha + "^{tree}"),
                "unexpected changes in pin merge")
        run("git", "restore", "--source=HEAD", "--staged", "--worktree", "--", MANIFEST, *MODULES)
    else:
        require(tuple(map(int, version[1:].split("."))) >
                tuple(map(int, pinned["version"][1:].split("."))), "version must increase")
        require(not tag_commit("origin", [p + version for p in ("", "go/", "embed/go/")]),
                "release tags already exist")
        qualify(sha, "main", pushed=True)
        sha = merge_pins(version, sha, native(version, sha))
    finish(version, sha, notes)


if __name__ == "__main__":
    main()
