"""Exercise publication rejection paths without network or deploy credentials."""
from pathlib import Path
import runpy
import subprocess
import tempfile
import unittest
from unittest.mock import patch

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

    def test_archive_mismatch(self):
        import hashlib
        import json
        manifest = json.loads(Path("native-release.json").read_text())
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            def module(*args):
                name = args[-1]
                return {"Path": name, "Version": manifest["version"], "Dir": directory}
            for platform in manifest["platforms"]:
                (root / (platform + ".gz")).write_bytes(b"expected")
                manifest["platforms"][platform] = hashlib.sha256(b"expected").hexdigest()
            archive = root / "lib.gz"
            archive.write_bytes(b"expected")
            with patch.dict(verify.__globals__, go=module), patch.object(Path, "read_text", return_value=json.dumps(manifest)):
                verify(root)
                archive.write_bytes(b"stale")
                with self.assertRaisesRegex(SystemExit, "lib.gz"):
                    verify(root)
                archive.write_bytes(b"expected")
                (root / "windows_amd64.gz").write_bytes(b"stale")
                with self.assertRaisesRegex(SystemExit, "windows_amd64"):
                    verify(root)

    def test_unknown_host(self):
        script = Path("scripts/github-known-hosts").read_text()
        self.assertTrue(subprocess.check_output(["sh", "-c", script]).startswith(b"github.com ssh-ed25519 "))
        result = subprocess.run(["sh", "-c", script.replace("GKJl", "GKJm")], capture_output=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(result.stdout)


if __name__ == "__main__":
    unittest.main()
