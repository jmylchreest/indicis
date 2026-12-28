"""Exercise publication rejection paths without network or deploy credentials."""
from pathlib import Path
import runpy
import subprocess
import tempfile
import unittest
from unittest.mock import patch

stage = runpy.run_path("scripts/stage-native.py")
verify = runpy.run_path("scripts/verify-native.py")["verify"]


class ReleaseChecks(unittest.TestCase):
    def test_release_version(self):
        import textwrap
        workflow = Path(".github/workflows/publish-native-libs.yml").read_text()
        guard = textwrap.dedent(workflow.split("run: |\n", 1)[1].split("\n      - ", 1)[0])
        for version in ["v0.3.0", "v0.3.0-rc.2", "v12.15.20-rc.12", "v0.3.0-rc.0", "v01.2.3",
                        "v0.3.0-rc.01", "v0.3.0-rc", "v0.3.0\nother", "v0.3.0+build"]:
            result = subprocess.run(["bash", "-c", guard], env={"VERSION": version}, capture_output=True)
            self.assertEqual(result.returncode == 0, version in {"v0.3.0", "v0.3.0-rc.2", "v12.15.20-rc.12"}, version)

    def test_dry_run_manifest(self):
        import hashlib
        import textwrap
        workflow = Path(".github/workflows/publish-native-libs.yml").read_text()
        check = workflow.split("name: Require the dry run manifest", 1)[1].split("run: |", 1)[1]
        guard = textwrap.dedent(check.split("\n      - ", 1)[0])
        with tempfile.TemporaryDirectory() as directory:
            manifest = Path(directory, "out/native-release.json")
            manifest.parent.mkdir()
            manifest.write_bytes(b"candidate")
            digest = hashlib.sha256(manifest.read_bytes()).hexdigest()
            for expected in [digest, "", "*", "f" * 64]:
                result = subprocess.run(["bash", "-c", guard], capture_output=True,
                                        env={"EXPECTED": expected, "RUNNER_TEMP": directory})
                self.assertEqual(result.returncode == 0, expected == digest)

    def test_archive_mismatch(self):
        import json
        version = "v0.3.0-rc.3"
        revision = "a" * 40
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for platform in stage["PLATFORMS"]:
                (root / (platform + ".gz")).write_bytes(platform.encode())
            stage["prepare"](root, version, revision)
            dest = root / "checkout"
            with self.assertRaisesRegex(SystemExit, "does not match"):
                stage["install"](root, version, "b" * 40, dest)
            stage["install"](root, version, revision, dest)
            manifest = (root / "native-release.json").read_text()

            def module(*args):
                name = args[-1]
                target = dest / "lib" / name.split("/")[-1]
                return {"Path": name, "Version": version, "Dir": str(target)}

            with patch.dict(verify.__globals__, go=module), patch.object(Path, "read_text", return_value=manifest):
                verify(root)
                archive = dest / "lib/linux_amd64/lib.gz"
                original = archive.read_bytes()
                archive.write_bytes(b"stale")
                with self.assertRaisesRegex(SystemExit, "lib.gz"):
                    verify(root)
                archive.write_bytes(original)
                info = archive.with_name("manifest.json")
                metadata = info.read_bytes()
                info.write_bytes(json.dumps(dict(json.loads(metadata), engineRevision="b" * 40)).encode())
                with self.assertRaisesRegex(SystemExit, "metadata mismatch"):
                    verify(root)
                info.write_bytes(metadata)
                (root / "windows_amd64.gz").write_bytes(b"stale")
                with self.assertRaisesRegex(SystemExit, "windows_amd64"):
                    verify(root)
                with self.assertRaisesRegex(SystemExit, "windows_amd64"):
                    stage["install"](root, version, revision, dest)

    def test_unknown_host(self):
        script = Path("scripts/github-known-hosts").read_text()
        self.assertTrue(subprocess.check_output(["sh", "-c", script]).startswith(b"github.com ssh-ed25519 "))
        result = subprocess.run(["sh", "-c", script.replace("GKJl", "GKJm")], capture_output=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(result.stdout)


if __name__ == "__main__":
    unittest.main()
