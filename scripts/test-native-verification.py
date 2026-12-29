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

    def test_ranked_default_output(self):
        import os
        import shutil
        with tempfile.TemporaryDirectory() as directory:
            scripts = Path(directory, "scripts")
            scripts.mkdir()
            shutil.copy("scripts/package-purego", scripts)
            for name, command in [
                ("rustc", "echo rustc 1.97.1"),
                ("zig", "echo 0.17.1"),
                ("build-purego", 'echo "$INDICIS_RANKED_CODECS $INDICIS_LIB_DIR"'),
            ]:
                path = scripts / name
                path.write_text("#!/bin/sh\n" + command + "\n")
                path.chmod(0o700)
            env = {"PATH": str(scripts) + os.pathsep + os.environ["PATH"], "INDICIS_RANKED_MODULES": "1"}
            package = [str(scripts / "package-purego")]
            paths = subprocess.check_output(package, env=env, text=True).splitlines()
            self.assertEqual(paths, ["0 go/internal/native/lib", "1 go/internal/native/lib/ranked"] * 5)
            bad = subprocess.run(package, env=dict(env, INDICIS_RANKED_MODULES="2"), capture_output=True)
            self.assertNotEqual(bad.returncode, 0)
            self.assertFalse(bad.stdout)

    def test_symbol_strings_are_not_exports(self):
        import gzip
        # A valid header and four names in the image used to pass, even
        # when the legacy entry point was absent from the dynamic table.
        elf = b"\x7fELF\x02\x01" + bytes(10) + b"\x03\x00\x3e\x00"
        names = b"indicis_batch_v1 indicis_call_v1 indicis_resident_v1 indicis_resident_v2"
        data = gzip.compress(elf + names)
        table = b"000 T indicis_batch_v1\n001 T indicis_call_v1\n002 T indicis_resident_v2\n"
        with patch.object(subprocess, "check_output", return_value=table + b"003 T indicis_resident_v10\n"):
            with self.assertRaisesRegex(SystemExit, "missing native exports.*indicis_resident_v1"):
                stage["inspect_archive"]("linux_amd64", data)
        with patch.object(subprocess, "check_output", side_effect=FileNotFoundError):
            with self.assertRaisesRegex(SystemExit, "cannot inspect.*llvm-nm"):
                stage["inspect_archive"]("linux_amd64", data)
            stage["inspect_archive"]("linux_amd64", data, exports=False)

    def test_placeholder_rejected(self):
        import gzip
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for platform in stage["PLATFORMS"]:
                (root / (platform + ".gz")).write_bytes(gzip.compress(b"placeholder"))
            with self.assertRaisesRegex(SystemExit, "invalid native library"):
                stage["prepare"](root, "v0.3.0-rc.7", "a" * 40)
            self.assertFalse((root / "native-release.json").exists())

    @patch.dict(stage["prepare"].__globals__, inspect_archive=lambda *_, **kw: None)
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

    @patch.dict(stage["prepare"].__globals__, inspect_archive=lambda *_, **kw: None)
    def test_ranked_profiles(self):
        import json
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            version, revision = "v0.3.0-rc.7", "a" * 40
            (root / "ranked").mkdir()
            for platform in stage["PLATFORMS"]:
                for prefix in ("", "ranked"):
                    (root / prefix / (platform + ".gz")).write_bytes((prefix + platform).encode())
            stage["prepare"](root, version, revision, ranked=True)
            dest = root / "checkout"
            stage["install"](root, version, revision, dest)
            for platform in stage["PLATFORMS"]:
                self.assertEqual((dest / "ranked" / platform / "lib.gz").read_bytes(),
                                 ("ranked" + platform).encode())
                self.assertIn(f"/ranked/{platform}", (dest / "ranked" / platform / "go.mod").read_text())
            manifest = root / "native-release.json"
            metadata = json.loads(manifest.read_bytes())

            def module(*args):
                name, _, pin = args[-1].partition("@")
                target = dest / name.removeprefix(stage["ORIGIN"] + "/")
                if "/ranked/" in name:
                    self.assertEqual(pin, version)
                return {"Path": name, "Version": version, "Dir": str(target)}

            with patch.dict(verify.__globals__, go=module), patch.object(Path, "read_text", return_value=manifest.read_text()):
                verify(root)
                (dest / "ranked/linux_amd64/lib.gz").write_bytes(b"linux_amd64")
                with self.assertRaisesRegex(SystemExit, "lib.gz"):
                    verify(root)
            (root / "ranked/linux_amd64.gz").write_bytes(b"linux_amd64")
            with self.assertRaisesRegex(SystemExit, "mismatch"):
                stage["install"](root, version, revision, dest)
            with self.assertRaisesRegex(SystemExit, "matches the minimal"):
                stage["prepare"](root, version, revision, ranked=True)
                stage["install"](root, version, revision, dest)
            del metadata["ranked"]["windows_amd64"]
            manifest.write_text(json.dumps(metadata))
            with self.assertRaisesRegex(SystemExit, "platform"):
                stage["install"](root, version, revision, dest)

    def test_unknown_host(self):
        script = Path("scripts/github-known-hosts").read_text()
        self.assertTrue(subprocess.check_output(["sh", "-c", script]).startswith(b"github.com ssh-ed25519 "))
        result = subprocess.run(["sh", "-c", script.replace("GKJl", "GKJm")], capture_output=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(result.stdout)


if __name__ == "__main__":
    unittest.main()
