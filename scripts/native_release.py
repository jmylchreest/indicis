"""Shared native module names and layout, including minimal-only releases."""

import gzip
import re
import subprocess
import zlib

ORIGIN = "github.com/jmylchreest/indicis-go"
PLATFORMS = ("darwin_amd64", "darwin_arm64", "linux_amd64", "linux_arm64", "windows_amd64")


def profiles(manifest):
    result = {"lib": manifest["platforms"]}
    if "ranked" in manifest:
        result["ranked"] = manifest["ranked"]
    if manifest["origin"] != ORIGIN or any(set(hashes) != set(PLATFORMS) for hashes in result.values()):
        raise SystemExit("unexpected origin or incomplete native platform set")
    if "ranked" in result and any(result["lib"][p] == result["ranked"][p] for p in PLATFORMS):
        raise SystemExit("ranked archive matches the minimal build")
    return result


def archives(source, manifest):
    for profile, hashes in profiles(manifest).items():
        directory = source if profile == "lib" else source / profile
        for platform in PLATFORMS:
            name = f"{ORIGIN}/{profile}/{platform}"
            yield platform, name, directory / f"{platform}.gz", hashes[platform]


def check_exports(platform, system, image):
    # Only the release builder needs LLVM. Read the loader's exports, since
    # names in debug strings or imports do not establish an entry point.
    if system == "linux":
        command = ["llvm-nm", "-D", "-g", "--defined-only"]
        pattern = rb"^[0-9a-fA-F]+ +T +(\w+)$"
    elif system == "darwin":
        command = ["llvm-objdump", "--macho", "--exports-trie"]
        pattern = rb"^0x[0-9a-fA-F]+ +_(\w+)$"
    else:
        command = ["llvm-readobj", "--coff-exports"]
        pattern = rb"^ +Name: +(\w+)$"
    try:
        output = subprocess.check_output([*command, "-"], input=image)
    except (OSError, subprocess.CalledProcessError) as error:
        raise SystemExit(f"cannot inspect {platform} exports with {command[0]}: {error}") from error
    required = {b"indicis_batch_v1", b"indicis_call_v1", b"indicis_resident_v1", b"indicis_resident_v2"}
    missing = required.difference(re.findall(pattern, output, re.MULTILINE))
    if missing:
        names = b", ".join(sorted(missing)).decode("ascii")
        raise SystemExit(f"missing native exports for {platform}: {names}")


def inspect_archive(platform, data, *, exports=True):
    # Runtime tests cover the execution hosts. Also catch an empty, swapped or
    # non-library payload on targets that this release runner cannot execute.
    try:
        image = gzip.decompress(data)
    except (EOFError, OSError, zlib.error) as error:
        raise SystemExit(f"invalid gzip archive for {platform}") from error
    system, arch = platform.split("_")
    if system == "linux":
        machine = 62 if arch == "amd64" else 183
        valid = (image.startswith(b"\x7fELF\x02\x01") and image[16:18] == b"\x03\x00"
                 and int.from_bytes(image[18:20], "little") == machine)
    elif system == "darwin":
        machine = 0x01000007 if arch == "amd64" else 0x0100000c
        valid = (image.startswith(b"\xcf\xfa\xed\xfe") and int.from_bytes(image[4:8], "little") == machine
                 and int.from_bytes(image[12:16], "little") == 6)
    else:
        offset = int.from_bytes(image[60:64], "little")
        flags = int.from_bytes(image[offset + 22:offset + 24], "little")
        valid = (image.startswith(b"MZ") and image[offset:offset + 6] == b"PE\0\0\x64\x86"
                 and flags & 0x2000 and image[offset + 24:offset + 26] == b"\x0b\x02")
    if not valid:
        raise SystemExit(f"invalid native library for {platform}")
    if exports:
        check_exports(platform, system, image)
