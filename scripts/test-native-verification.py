"""Exercise publication rejection paths without network or deploy credentials."""
from pathlib import Path
import runpy
import subprocess
import tempfile
import unittest
from unittest.mock import patch

verify = runpy.run_path("scripts/verify-native.py")["verify"]


class ReleaseChecks(unittest.TestCase):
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
