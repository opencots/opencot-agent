#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Join a trusted npm pack with CI kernels for the same committed kernel tree."""
import argparse
import copy
import hashlib
import io
import json
import subprocess
import tarfile
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
VERSION = json.loads((ROOT / "package.json").read_text(encoding="utf8"))["version"]
TREE = subprocess.check_output(["git", "rev-parse", "HEAD:kernel"], cwd=ROOT, text=True).strip()
TARGETS = ["linux-x64", "linux-arm64", "darwin-arm64"]


def require(check, message):
    if not check:
        raise ValueError(message)


def assemble(base, native, out, target):
    platform, arch = target.split("-")
    with tarfile.open(native, "r:gz") as kernel:
        items = kernel.getmembers()
        require(sorted(m.name for m in items) == ["kernel-tree", "opencot-host-core", "platform.json"]
                and all(m.isreg() and m.size < 200_000_000 for m in items), "Unknown CI artifact")
        require(kernel.extractfile("kernel-tree").read().decode().strip() == TREE, "Kernel tree differs")
        require(json.load(kernel.extractfile("platform.json")) == dict(platform=platform, arch=arch),
                "Kernel target differs")
        head = kernel.extractfile("opencot-host-core").read(32)
        if platform == "linux":
            machine = 62 if arch == "x64" else 183
            require(head[:6] == b"\x7fELF\x02\x01" and int.from_bytes(head[18:20], "little") == machine,
                    "Unexpected ELF architecture")
        else:
            require(head[:8] == bytes.fromhex("cffaedfe0c000001"), "Expected Apple Silicon Mach-O")
        expected = set()
        with tarfile.open(base, "r:gz") as src, tarfile.open(out, "w:gz", format=tarfile.PAX_FORMAT) as dest:
            for item in src:
                name = item.name
                require(item.isreg() and name.startswith("package/") and ".." not in name.split("/")
                        and name not in expected, "Invalid npm pack")
                if name.startswith("package/runtime/"):
                    continue
                stream = src.extractfile(item)
                if name == "package/package.json":
                    pkg = json.load(stream)
                    require(pkg["version"] == VERSION and pkg["name"] == "opencot-agent", "Wrong package")
                    pkg.update(os=[platform], cpu=[arch])
                    stream = io.BytesIO((json.dumps(pkg, indent=2) + "\n").encode())
                    item = copy.copy(item)
                    item.size = len(stream.getvalue())
                if name == "package/src/cli.mjs":
                    item.mode = 0o755
                expected.add(name)
                dest.addfile(item, stream)
            require({"package/package.json", "package/src/cli.mjs", "package/deploy/start.sh",
                     "package/kernel/NOTICE", "package/kernel/native/Cargo.lock"} <= expected, "Incomplete base")
            for name in ("opencot-host-core", "platform.json"):
                item = tarfile.TarInfo("package/runtime/" + name)
                item.size = kernel.getmember(name).size
                item.mode = 0o755 if name == "opencot-host-core" else 0o644
                expected.add(item.name)
                dest.addfile(item, kernel.extractfile(name))
            if platform == "darwin":
                folder = native.parent.parent / "desktop-darwin-arm64"
                src_hash = hashlib.sha256((ROOT / "portable/desktop-mac.m").read_bytes()).hexdigest()
                require((folder / "desktop-mac-sha").read_text().strip() == src_hash, "Mac helper source differs")
                notice = folder / "LICENSE-OpenSSL.txt"
                if notice.is_file():
                    license_data = notice.read_bytes()
                    require(b"Apache License" in license_data, "Invalid OpenSSL notice")
                    info = tarfile.TarInfo("package/runtime/LICENSE-OpenSSL.txt")
                    info.size, info.mode = len(license_data), 0o644
                    dest.addfile(info, io.BytesIO(license_data))
                    expected.add(info.name)
                helper = (folder / "opencot-desktop-mac").read_bytes()
                require(helper[:8] == bytes.fromhex("cffaedfe0c000001"), "Not a native Mac ARM64 helper")
                item = tarfile.TarInfo("package/runtime/opencot-desktop-mac")
                item.size, item.mode = len(helper), 0o755
                expected.add(item.name)
                dest.addfile(item, io.BytesIO(helper))
        with tarfile.open(out, "r:gz") as check:
            require(set(check.getnames()) == expected and len(check.getmembers()) == len(expected), "Bad output")
        print(target, len(expected), out.name)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("base", type=Path)
    parser.add_argument("ci", type=Path)
    parser.add_argument("out", type=Path)
    parser.add_argument("--target", choices=TARGETS)
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    for target in ([args.target] if args.target else TARGETS):
        native = args.ci / ("kernel-" + target) / (target + ".tar.gz")
        assemble(args.base, native, args.out / f"opencot-agent-{VERSION}-{target}.tgz", target)
    with zipfile.ZipFile(args.out / f"opencot-agent-{VERSION}-deploy.zip", "w", zipfile.ZIP_DEFLATED) as deploy:
        for path in ["deploy/Dockerfile", "deploy/Dockerfile.dockerignore", "deploy/compose.yaml",
                     "deploy/opencot-agent.service", "deploy/start.sh", "docs/portable-v20.md", "LICENSE"]:
            deploy.write(ROOT / path, path)
