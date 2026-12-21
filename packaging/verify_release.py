#!/usr/bin/env python3
"""Fail-closed release artifact verifier (CI tool, stdlib only).

Per-target mode (--directory/--target): checks the exact expected asset
exists alone, validates its container format and CPU architecture
(ELF e_machine, PE machine, Mach-O cputype), checks macOS zip members
against an exact allowlist, and scans decompressed bytes for generic
private-content patterns plus an optional canary list file
(--canary-file or $CV_PRIVATE_CANARY_FILE, never committed).
--require-canaries makes missing/empty canary material fail closed
(the publish path); build-only runs may omit it.

Final-release mode (--final-directory/--version/--repository): validates
the public destination slug and the version, inventories exactly the
five platform assets plus THIRD_PARTY_NOTICES.md, re-checks each asset's
container format and CPU architecture (macOS: the inner executable),
and generates or re-verifies SHA256SUMS (sorted by final filename)
over the five.

Failure output reports only artifact, class, and offset -- never any
matched bytes or canary values.
"""

import argparse
import hashlib
import json
import os
import re
import struct
import sys
import tomllib
import zipfile
from pathlib import Path

TARGET_ASSETS = {
    "x86_64-pc-windows-msvc": "cv-windows-x64.exe",
    "aarch64-apple-darwin": "cv-macos-arm64.zip",
    "x86_64-apple-darwin": "cv-macos-x64.zip",
    "x86_64-unknown-linux-gnu": "cv-linux-x64",
    "aarch64-unknown-linux-gnu": "cv-linux-arm64",
}

MAC_ASSETS = {"cv-macos-arm64.zip", "cv-macos-x64.zip"}
MAC_EXECUTABLE = "CV.app/Contents/MacOS/cv-rust"
MAC_REQUIRED_MEMBERS = {
    MAC_EXECUTABLE,
    "CV.app/Contents/Info.plist",
    "CV.app/Contents/Resources/CV.icns",
    "CV.app/Contents/Resources/LICENSE.md",
    "CV.app/Contents/Resources/THIRD_PARTY_NOTICES.md",
}
# Present only when a real Mach-O bundle was ad-hoc re-signed at packaging.
MAC_ALLOWED_MEMBERS = MAC_REQUIRED_MEMBERS | {"CV.app/Contents/_CodeSignature/CodeResources"}

# Generic private-content patterns, applied to UTF-8 bytes and to
# UTF-16LE stride views. Matched text is never printed.
PATTERNS = [
    ("home-path", re.compile(r"(?:/Users/|/home/|/root/)[A-Za-z0-9._-]+/")),
    ("home-path", re.compile(r"[A-Za-z]:\\Users\\[A-Za-z0-9._-]+\\")),
    # secret-assignment is handled by find_secret_assignment below:
    # a token-wide regex backtracks badly on packed binary strings.
    ("provider-key", re.compile(r"sk-ant-[A-Za-z0-9_-]{16,}")),
    ("provider-key", re.compile(r"sk-or-v1-[A-Za-z0-9]{16,}")),
    ("provider-key", re.compile(r"\bsk-[A-Za-z0-9_-]{20,}")),
    ("provider-key", re.compile(r"AIza[0-9A-Za-z_-]{20,}")),
    ("provider-key", re.compile(r"ghp_[A-Za-z0-9]{20,}")),
    ("provider-key", re.compile(r"gsk_[A-Za-z0-9]{20,}")),
    ("provider-key", re.compile(r"xai-[A-Za-z0-9]{20,}")),
    ("provider-key", re.compile(r"-----BEGIN (?:RSA |EC |OPENSSH )?PRIVATE KEY-----")),
]

FORBIDDEN_SUFFIXES = (".map", ".pdb", ".dSYM", ".sym", ".log", ".sqlite", ".db")

EXPECTED_PLATFORM_ASSETS = sorted(TARGET_ASSETS.values())
ASSET_TARGETS = {asset: target for target, asset in TARGET_ASSETS.items()}
CHECKSUMS_NAME = "SHA256SUMS"
NOTICES_NAME = "THIRD_PARTY_NOTICES.md"
STABLE_VERSION = re.compile(r"(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)")

ELF_MACHINES = {
    "x86_64-unknown-linux-gnu": 62,  # EM_X86_64
    "aarch64-unknown-linux-gnu": 183,  # EM_AARCH64
}
MAC_CPUTYPES = {
    "aarch64-apple-darwin": 0x0100000C,  # CPU_TYPE_ARM64 | CPU_ARCH_ABI64
    "x86_64-apple-darwin": 0x01000007,  # CPU_TYPE_X86_64 | CPU_ARCH_ABI64
}
REPO_ROOT = Path(__file__).resolve().parent.parent

SECRET_KEYWORD = re.compile(
    r"(?i)(?:SECRET|API[_-]?KEY|APP[_-]?KEY|PASSWORD|PASSWD|ACCESS[_-]TOKEN|AUTH[_-]TOKEN|PRIVATE[_-]KEY)"
)
SECRET_VALUE = re.compile(r"[ \t]*=[ \t]*[\"']?([A-Za-z0-9][A-Za-z0-9._\-+/=]{15,})")
# Packed tables and minified strings concatenate identifiers; only treat a
# keyword as an assignment key when it sits on a real identifier boundary and
# the surrounding token is plausibly a key name.
MAX_SECRET_KEY_LENGTH = 64


def keyword_aligned(text, token_start, keyword_start, keyword_end, token_end):
    before = keyword_start == token_start or text[keyword_start - 1] in "_-" or (
        text[keyword_start - 1].islower() and text[keyword_start].isupper()
    )
    after = keyword_end == token_end or text[keyword_end] in "_-" or (
        text[keyword_end - 1].islower() and text[keyword_end].isupper()
    )
    return before and after


def find_secret_assignment(text):
    checked_ends = set()
    for keyword in SECRET_KEYWORD.finditer(text):
        start, end = keyword.start(), keyword.end()
        while start > 0 and (text[start - 1].isalnum() or text[start - 1] == "_"):
            start -= 1
        while end < len(text) and (text[end].isalnum() or text[end] == "_"):
            end += 1
        if end in checked_ends:
            continue
        checked_ends.add(end)
        if end - start > MAX_SECRET_KEY_LENGTH:
            continue
        if not keyword_aligned(text, start, keyword.start(), keyword.end(), end):
            continue
        if SECRET_VALUE.match(text, end):
            return start
    return None


def fail(cls, artifact, offset=None):
    line = f"FAIL class={cls} artifact={artifact}"
    if offset is not None:
        line += f" offset={offset}"
    print(line, file=sys.stderr)
    return 1


def load_canaries(path):
    entries = []
    for line in Path(path).read_text(encoding="utf-8", errors="strict").splitlines():
        line = line.strip()
        if line and not line.startswith("#") and len(line) >= 4:
            entries.append(line)
    return entries


def macho_cputypes(data):
    """All CPU types in a Mach-O thin/fat image, or None if unparseable."""
    if len(data) < 8:
        return None
    magic = data[:4]
    if magic in (b"\xcf\xfa\xed\xfe", b"\xce\xfa\xed\xfe"):
        return {struct.unpack("<I", data[4:8])[0]}
    if magic in (b"\xfe\xed\xfa\xcf", b"\xfe\xed\xfa\xce"):
        return {struct.unpack(">I", data[4:8])[0]}
    if magic == b"\xca\xfe\xba\xbe":
        stride = 20
    elif magic == b"\xca\xfe\xba\xbf":
        stride = 32
    else:
        return None
    count = struct.unpack(">I", data[4:8])[0]
    types = set()
    for i in range(count):
        at = 8 + i * stride
        if at + 4 > len(data):
            return None
        types.add(struct.unpack(">I", data[at:at + 4])[0])
    return types


def format_failure(target, data):
    """Return a failure class for non-empty bytes of the wrong format/arch."""
    machine = ELF_MACHINES.get(target)
    if machine is not None:
        if len(data) < 20 or data[:4] != b"\x7fELF" or data[4] != 2:
            return "invalid-format"
        if data[5] == 1:
            found = struct.unpack("<H", data[18:20])[0]
        elif data[5] == 2:
            found = struct.unpack(">H", data[18:20])[0]
        else:
            return "invalid-format"
        return None if found == machine else "wrong-arch"
    if target == "x86_64-pc-windows-msvc":
        if len(data) < 64 or data[:2] != b"MZ":
            return "invalid-format"
        pe_at = struct.unpack("<I", data[0x3C:0x40])[0]
        if pe_at + 6 > len(data) or data[pe_at:pe_at + 4] != b"PE\x00\x00":
            return "invalid-format"
        found = struct.unpack("<H", data[pe_at + 4:pe_at + 6])[0]
        return None if found == 0x8664 else "wrong-arch"
    cputype = MAC_CPUTYPES.get(target)
    if cputype is not None:
        found = macho_cputypes(data)
        if found is None:
            return "invalid-format"
        return None if cputype in found else "wrong-arch"
    return "unknown-target"


def scan_bytes(data, artifact, canaries):
    """Return (class, offset) of the first hit, or None. Never returns matched text."""
    for canary in canaries:
        for needle in (canary.encode("utf-8"), canary.encode("utf-16le")):
            at = data.find(needle)
            if at != -1:
                return ("private-canary", at)
    latin1 = data.decode("latin-1")
    secret_at = find_secret_assignment(latin1)
    if secret_at is not None:
        return ("secret-assignment", secret_at)
    for cls, pattern in PATTERNS:
        match = pattern.search(latin1)
        if match:
            return (cls, match.start())
    # UTF-16LE runs only: printable ASCII each followed by a zero byte.
    # (Stride views of arbitrary binary assemble false tokens.)
    for run in re.finditer(rb"(?:[\x20-\x7e]\x00){4,}", data):
        text = run.group().decode("utf-16le")
        secret_at = find_secret_assignment(text)
        if secret_at is not None:
            return ("secret-assignment", run.start() + secret_at * 2)
        for cls, pattern in PATTERNS:
            match = pattern.search(text)
            if match:
                return (cls, run.start() + match.start() * 2)
    return None


def scan_members(named_bytes, canaries):
    for name, data in named_bytes:
        base = name.rsplit("/", 1)[-1]
        if base == ".DS_Store" or base == ".env" or name.lower().endswith(FORBIDDEN_SUFFIXES):
            return ("forbidden-member", name)
        hit = scan_bytes(data, name, canaries)
        if hit:
            return (hit[0], name, hit[1])
    return None


def verify(directory, target, canary_file, require_canaries=False):
    asset = TARGET_ASSETS.get(target)
    if asset is None:
        return fail("unknown-target", "-")
    if require_canaries and not canary_file:
        return fail("canary-material-missing", asset)
    if canary_file is not None and not Path(canary_file).is_file():
        return fail("canary-file-unavailable", asset)
    try:
        canaries = load_canaries(canary_file) if canary_file else []
    except Exception:
        return fail("canary-file-unavailable", asset)
    if require_canaries and not canaries:
        return fail("canary-material-missing", asset)

    root = Path(directory)
    if not root.is_dir():
        return fail("missing-directory", asset)
    try:
        entries = list(os.scandir(root))
    except OSError:
        return fail("unreadable-directory", asset)
    names = {entry.name for entry in entries}
    if asset not in names:
        return fail("missing-artifact", asset)
    if names - {asset}:
        return fail("unexpected-artifact", asset)
    artifact_path = root / asset
    if artifact_path.is_symlink() or not artifact_path.is_file():
        return fail("not-regular-file", asset)

    if asset in MAC_ASSETS:
        return verify_mac(artifact_path, asset, target, canaries)

    if target in ELF_MACHINES:
        try:
            mode = artifact_path.stat().st_mode
        except OSError:
            return fail("unreadable-artifact", asset)
        if mode & 0o100 == 0:
            return fail("missing-exec-bit", asset)
    try:
        data = artifact_path.read_bytes()
    except OSError:
        return fail("unreadable-artifact", asset)
    if not data:
        return fail("empty-artifact", asset)
    bad = format_failure(target, data)
    if bad:
        return fail(bad, asset)
    hit = scan_bytes(data, asset, canaries)
    if hit:
        return fail(hit[0], asset, hit[1])
    print(f"OK artifact={asset} target={target}")
    return 0


def verify_mac(artifact_path, asset, target, canaries):
    try:
        if artifact_path.stat().st_size == 0:
            return fail("empty-artifact", asset)
        with zipfile.ZipFile(artifact_path) as zf:
            infos = zf.infolist()
            names = [info.filename for info in infos]
            if (
                len(names) != len(set(names))
                or not MAC_REQUIRED_MEMBERS.issubset(names)
                or not set(names).issubset(MAC_ALLOWED_MEMBERS)
            ):
                return fail("unexpected-zip-members", asset)
            if sum(info.file_size for info in infos) > 2 * 1024 * 1024 * 1024:
                return fail("oversized-artifact", asset)
            mode = None
            executable = None
            members = []
            for info in infos:
                data = zf.read(info.filename)
                if info.filename == MAC_EXECUTABLE:
                    mode = info.external_attr >> 16
                    executable = data
                members.append((info.filename, data))
    except zipfile.BadZipFile:
        return fail("invalid-zip", asset)
    except OSError:
        return fail("unreadable-artifact", asset)
    if mode is None or (mode & 0o100) == 0:
        return fail("missing-exec-bit", asset)
    if not executable:
        return fail("empty-artifact", asset)
    bad = format_failure(target, executable)
    if bad:
        return fail(bad, asset)
    hit = scan_members(members, canaries)
    if hit:
        if len(hit) == 3:
            return fail(hit[0], f"{asset}!{hit[1]}", hit[2])
        return fail(hit[0], f"{asset}!{hit[1]}")
    print(f"OK artifact={asset}")
    return 0


def _valid_slug_part(part):
    # Mirrors updates::validate_slug in the Rust supervisor.
    return (
        bool(part)
        and len(part) <= 100
        and part not in (".", "..")
        and not part.startswith(".")
        and not part.endswith(".")
        and all(c.isascii() and (c.isalnum() or c in "-_.") for c in part)
    )


def valid_destination(slug):
    """Public release destination: <owner>/cv (this repository) or the
    legacy separate <owner>/cv-releases, nothing else."""
    if not slug:
        return False
    parts = slug.strip().split("/")
    if len(parts) != 2:
        return False
    owner, repo = parts
    return _valid_slug_part(owner) and _valid_slug_part(repo) and repo in ("cv", "cv-releases")


def cargo_version_or_none():
    """Cargo.toml package version beside this script, or None when the
    script runs from release collateral without a checkout (the publish
    job cross-checks the tag against the attested VERSION file instead).
    """
    manifest = REPO_ROOT / "Cargo.toml"
    if not manifest.is_file():
        return None
    with open(manifest, "rb") as fh:
        return tomllib.load(fh)["package"]["version"]


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


CHECKSUMS_CLASSES = {
    "malformed-checksums",
    "duplicate-checksum-entry",
    "checksum-inventory-mismatch",
    "checksums-not-sorted",
    "checksum-mismatch",
    "missing-checksums",
    "unreadable-checksums",
}


def validate_checksums(root):
    """Return a failure class, or None when SHA256SUMS matches the five
    platform assets exactly (names, sorted order, digests)."""
    try:
        text = (root / CHECKSUMS_NAME).read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError):
        return "unreadable-checksums"
    checksums = {}
    order = []
    for line in text.splitlines():
        match = re.fullmatch(r"([0-9a-f]{64})  (\S+)", line)
        if not match:
            return "malformed-checksums"
        digest, name = match.groups()
        if name in checksums:
            return "duplicate-checksum-entry"
        checksums[name] = digest
        order.append(name)
    if set(checksums) != set(EXPECTED_PLATFORM_ASSETS):
        return "checksum-inventory-mismatch"
    if order != EXPECTED_PLATFORM_ASSETS:
        return "checksums-not-sorted"
    for name in EXPECTED_PLATFORM_ASSETS:
        try:
            actual = sha256_file(root / name)
        except OSError:
            return "unreadable-artifact"
        if actual != checksums[name]:
            return "checksum-mismatch"
    return None


def write_checksums(root):
    lines = [f"{sha256_file(root / name)}  {name}" for name in EXPECTED_PLATFORM_ASSETS]
    (root / CHECKSUMS_NAME).write_text("\n".join(lines) + "\n", encoding="utf-8")


def _final_format_failure(root, name):
    """Format/arch class for one final asset, reusing the per-target
    format_failure machinery. macOS assets are checked on the inner
    executable extracted from the zip in memory."""
    target = ASSET_TARGETS[name]
    path = root / name
    try:
        if name in MAC_ASSETS:
            try:
                with zipfile.ZipFile(path) as zf:
                    data = zf.read(MAC_EXECUTABLE)
            except KeyError:
                return "invalid-format"
            except zipfile.BadZipFile:
                return "invalid-format"
            except RuntimeError:
                return "invalid-format"
        else:
            data = path.read_bytes()
    except OSError:
        return "unreadable-artifact"
    if not data:
        return "empty-artifact"
    return format_failure(target, data)


def final_inventory(directory, version, repository, checksums_required, validate):
    """Return a failure class, or None when the final directory,
    version, and destination all agree."""
    if not valid_destination(repository):
        return "invalid-destination"
    if not STABLE_VERSION.fullmatch(version or ""):
        return "invalid-version"
    expected_version = cargo_version_or_none()
    if expected_version is not None and expected_version != version:
        return "version-mismatch"
    root = Path(directory)
    if not root.is_dir():
        return "missing-directory"
    try:
        entries = list(os.scandir(root))
    except OSError:
        return "unreadable-directory"
    for entry in entries:
        if entry.is_symlink():
            return "symlink-artifact"
        if not entry.is_file():
            return "not-regular-file"
    names = {entry.name for entry in entries}
    required = set(EXPECTED_PLATFORM_ASSETS) | {NOTICES_NAME}
    if checksums_required:
        required.add(CHECKSUMS_NAME)
    if required - names:
        return "missing-checksums" if checksums_required and CHECKSUMS_NAME not in names else "missing-artifact"
    if names - required - {CHECKSUMS_NAME}:
        return "unexpected-artifact"
    for name in EXPECTED_PLATFORM_ASSETS:
        if (root / name).stat().st_size == 0:
            return "empty-artifact"
    for name in EXPECTED_PLATFORM_ASSETS:
        bad = _final_format_failure(root, name)
        if bad:
            return bad
    if validate and CHECKSUMS_NAME in names:
        return validate_checksums(root)
    return None


PUBLIC_DOC_FILES = {"README.md", "INSTALL.md", "RELEASE_NOTES.md"}


def check_public_tree(path):
    """Verify a GitHub recursive tree listing (JSON) from the public
    repository contains only public documentation at its root:
    README.md/INSTALL.md/RELEASE_NOTES.md and LICENSE* files. Anything
    else (source, nested paths, stray dotfiles) fails closed, as does a
    truncated listing that cannot be fully inventoried."""
    try:
        data = json.loads(Path(path).read_text(encoding="utf-8"))
    except OSError:
        return fail("unreadable-public-tree", "-")
    except (ValueError, UnicodeDecodeError):
        return fail("invalid-public-tree", "-")
    if not isinstance(data, dict) or not isinstance(data.get("tree"), list):
        return fail("invalid-public-tree", "-")
    if data.get("truncated"):
        return fail("public-tree-truncated", "-")
    for entry in data["tree"]:
        if not isinstance(entry, dict) or not isinstance(entry.get("path"), str):
            return fail("invalid-public-tree", "-")
        if entry.get("type") not in (None, "blob"):
            continue
        name = entry["path"]
        if "/" in name or not (name in PUBLIC_DOC_FILES or name.startswith("LICENSE")):
            return fail("public-tree-unexpected-path", "-")
    print("OK public-tree documentation-only")
    return 0


def verify_final(directory, version, repository, write=False, check=False):
    bad = final_inventory(
        directory, version, repository,
        checksums_required=check, validate=not write,
    )
    if bad:
        return fail(bad, CHECKSUMS_NAME if bad in CHECKSUMS_CLASSES else "-")
    if write:
        root = Path(directory)
        try:
            write_checksums(root)
        except OSError:
            return fail("unreadable-artifact", "-")
        bad = validate_checksums(root)
        if bad:
            return fail(bad, CHECKSUMS_NAME)
    print(f"OK final version={version} repository={repository.strip()}")
    return 0


def main():
    parser = argparse.ArgumentParser(description="Verify a packaged standalone release artifact.")
    parser.add_argument("--directory")
    parser.add_argument("--target")
    parser.add_argument(
        "--canary-file",
        default=os.environ.get("CV_PRIVATE_CANARY_FILE") or None,
        help="Optional private canary list (one entry per line); never committed.",
    )
    parser.add_argument(
        "--require-canaries",
        action="store_true",
        help="Fail closed when canary material is missing or empty (publish path).",
    )
    parser.add_argument("--final-directory")
    parser.add_argument("--version")
    parser.add_argument("--repository")
    parser.add_argument(
        "--check-public-tree",
        metavar="FILE",
        help="Verify a saved GitHub tree JSON contains only public documentation.",
    )
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--write-checksums", action="store_true")
    mode.add_argument("--verify-final", action="store_true")
    args = parser.parse_args()
    try:
        if args.check_public_tree:
            return check_public_tree(args.check_public_tree)
        if args.final_directory:
            if not args.version or not args.repository:
                parser.error("--final-directory requires --version and --repository")
            return verify_final(
                args.final_directory, args.version, args.repository,
                write=args.write_checksums, check=args.verify_final,
            )
        if not args.directory or not args.target:
            parser.error("per-target mode requires --directory and --target")
        return verify(
            args.directory, args.target, args.canary_file,
            require_canaries=args.require_canaries,
        )
    except Exception:
        return fail("internal-error", "-")


if __name__ == "__main__":
    sys.exit(main())
