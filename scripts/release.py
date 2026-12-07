#!/usr/bin/env python3
"""Validate and assemble the KoelRelay CLI release (Python 3.11+)."""

import argparse
import hashlib
import re
import shutil
import subprocess
import tempfile
import time
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def check_version(tag):
    package = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["package"]
    lock = tomllib.loads((ROOT / "Cargo.lock").read_text(encoding="utf-8"))
    locked_package = next(
        entry for entry in lock["package"]
        if entry["name"] == package["name"] and "source" not in entry
    )
    version = package["version"]
    if locked_package["version"] != version:
        raise SystemExit("Cargo.lock and Cargo.toml have different package versions")
    if package.get("publish") is not False:
        raise SystemExit("KoelRelay must keep publish = false")
    if tag is not None and tag != f"v{version}":
        raise SystemExit(f"Expected tag v{version}, got {tag}")
    release_notes(version)
    return version


def release_notes(version):
    changelog = (ROOT / "CHANGELOG.md").read_text(encoding="utf-8")
    heading = re.escape(version)
    section = re.search(rf"^## {heading}\n(.*?)(?=^## |\Z)", changelog, re.MULTILINE | re.DOTALL)
    if section is None or not section[1].strip():
        raise SystemExit(f"Missing release notes for {version} in CHANGELOG.md")
    return section[1].strip()


def run_cli(binary, *args):
    return subprocess.run(
        [binary, *args], check=True, capture_output=True, text=True, timeout=30
    )


def smoke(binary):
    """Run the README's two-identity echo, with an OS-assigned server port."""
    with tempfile.TemporaryDirectory(prefix="koel-relay-echo-") as directory:
        scratch = Path(directory)
        host_key = scratch / "host.key"
        client_key = scratch / "client.key"
        host_id = run_cli(binary, "id", host_key).stdout.strip()
        client_id = run_cli(binary, "id", client_key).stdout.strip()
        output = scratch / "host.log"

        with output.open("wb") as log, subprocess.Popen(
            [binary, "serve", "--identity", host_key, "--allow", client_id,
             "--bind", "127.0.0.1:0"],
            stdout=log, stderr=subprocess.STDOUT,
        ) as host:
            try:
                deadline = time.monotonic() + 15
                while host.poll() is None and time.monotonic() < deadline:
                    address = next(
                        (line.removeprefix("addr=") for line in output.read_text().splitlines()
                         if line.startswith("addr=127.0.0.1:") and not line.endswith(":")),
                        None,
                    )
                    if address is not None:
                        break
                    time.sleep(0.1)
                else:
                    raise SystemExit(f"Echo host did not start:\n{output.read_text()}")

                result = run_cli(
                    binary, "request", "--identity", client_key, "--host", host_id,
                    "--bind", "127.0.0.1:0", "--addr", address,
                    "--message", "synthetic speech",
                )
                if result.stdout.strip() != "synthetic speech" or "path=Some(Direct)" not in result.stderr:
                    raise SystemExit(f"Unexpected echo result: {result.stdout!r}, {result.stderr!r}")
            finally:
                if host.poll() is None:
                    host.kill()
    print("Local echo passed (Direct)")


def package(binary, target, notices, destination):
    version = check_version(None)
    windows = target.endswith("-windows-msvc")
    name = f"koel-relay-v{version}-{target}"
    rust_docs = Path(subprocess.check_output(
        ["rustc", "--print", "sysroot"], text=True
    ).strip()) / "share" / "doc" / "rust"
    destination.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="koel-relay-package-") as directory:
        folder = Path(directory) / name
        folder.mkdir()
        executable = folder / ("koel-relay.exe" if windows else "koel-relay")
        shutil.copy2(binary, executable)
        executable.chmod(0o755)
        shutil.copyfile(ROOT / "LICENSE", folder / "LICENSE")
        shutil.copyfile(ROOT / "README.md", folder / "README.md")
        shutil.copyfile(notices, folder / "THIRD-PARTY-LICENSES.txt")
        rust_licenses = folder / "rust-licenses"
        shutil.copytree(rust_docs / "licenses", rust_licenses)
        shutil.copyfile(rust_docs / "COPYRIGHT-library.html", rust_licenses / "COPYRIGHT-library.html")
        archive = shutil.make_archive(
            str(destination.resolve() / name), "zip" if windows else "gztar", directory, name
        )
    print(f"{Path(archive).name}: {Path(archive).stat().st_size} bytes")


def checksums(directory):
    version = check_version(None)
    targets = {
        "aarch64-apple-darwin.tar.gz",
        "x86_64-unknown-linux-gnu.tar.gz",
        "x86_64-pc-windows-msvc.zip",
    }
    expected = {f"koel-relay-v{version}-{target}" for target in targets}
    actual = {file.name for file in directory.iterdir() if file.name != "SHA256SUMS"}
    if actual != expected:
        raise SystemExit(f"Unexpected release assets (missing: {expected - actual}, extra: {actual - expected})")
    with (directory / "SHA256SUMS").open("w", encoding="ascii", newline="\n") as output:
        for name in sorted(expected):
            with (directory / name).open("rb") as archive:
                digest = hashlib.file_digest(archive, "sha256").hexdigest()
            print(f"{digest}  {name}", file=output)
            print(f"{name}: {(directory / name).stat().st_size} bytes")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    check = commands.add_parser("check", help="validate the manifest, lockfile and prospective tag")
    check.add_argument("--tag")
    commands.add_parser("notes", help="print the changelog section for the Cargo version")
    smoke_command = commands.add_parser("smoke", help="exercise a CLI binary over loopback")
    smoke_command.add_argument("binary", type=Path)
    archive = commands.add_parser("package", help="bundle a CLI with redistributable notices")
    archive.add_argument("binary", type=Path)
    archive.add_argument("target")
    archive.add_argument("notices", type=Path)
    archive.add_argument("destination", type=Path)
    checksum = commands.add_parser("checksums", help="verify the asset set and write SHA256SUMS")
    checksum.add_argument("directory", type=Path)
    args = parser.parse_args()

    match args.command:
        case "check":
            print(f"v{check_version(args.tag)}")
        case "notes":
            print(release_notes(check_version(None)))
        case "smoke":
            smoke(args.binary.resolve())
        case "package":
            package(args.binary, args.target, args.notices, args.destination)
        case "checksums":
            checksums(args.directory)


if __name__ == "__main__":
    main()
