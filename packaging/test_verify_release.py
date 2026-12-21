import hashlib
import importlib.util
import json
import os
import plistlib
import stat
import struct
import subprocess
import sys
import tempfile
import tomllib
import unittest
import zipfile
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
PACKAGE = REPO / "packaging" / "package.py"
VERIFY = REPO / "packaging" / "verify_release.py"

with open(REPO / "Cargo.toml", "rb") as fh:
    CARGO_VERSION = tomllib.load(fh)["package"]["version"]

def elf64(machine):
    return (
        b"\x7fELF"
        + bytes([2, 1, 1, 0])
        + b"\x00" * 8
        + struct.pack("<HHI", 2, machine, 1)
        + b"\x00" * 40
        + b"synthetic-clean-binary\n"
    )


def pe64(machine=0x8664):
    hdr = bytearray(64)
    hdr[:2] = b"MZ"
    struct.pack_into("<I", hdr, 0x3C, 64)
    return bytes(hdr) + b"PE\x00\x00" + struct.pack("<HH", machine, 0) + b"\x00" * 16 + b"synthetic-clean-binary\n"


def _seg64(name, vmaddr, vmsize, fileoff, filesize, nsects=0):
    return struct.pack(
        "<II16sQQQQIIII", 0x19, 72 + nsects * 80, name.ljust(16, b"\x00")[:16],
        vmaddr, vmsize, fileoff, filesize, 7, 7, nsects, 0,
    )


def macho64(cputype, text_payload=b""):
    # Minimal but signable Mach-O (one __TEXT segment + section,
    # __LINKEDIT, LC_SYMTAB) so packaging can ad-hoc re-sign it.
    sect = struct.pack(
        "<16s16sQQIIIIIIII", b"__text".ljust(16, b"\x00"), b"__TEXT".ljust(16, b"\x00"),
        0x100000000 + 0x1000, 32, 0x1000, 2, 0, 0, 0x80000400, 0, 0, 0,
    )
    cmds = (
        _seg64(b"__TEXT", 0x100000000, 0x4000, 0, 0x5000, 1)
        + sect
        + _seg64(b"__LINKEDIT", 0x100004000, 0x1000, 0x4000, 0x1000)
        + struct.pack("<IIIIII", 0x2, 24, 0x4000, 0, 0x4000, 1)
    )
    hdr = struct.pack("<IIIIIIII", 0xFEEDFACF, cputype, 0, 2, 3, len(cmds), 0x200085, 0)
    data = bytearray((hdr + cmds).ljust(0x4000, b"\x00") + b"\x00" * 0x1000)
    if text_payload:
        data[0x1000:0x1000 + len(text_payload)] = text_payload
    return bytes(data)


ARM64 = 0x0100000C
X86_64 = 0x01000007

MAC_MEMBERS = {
    "CV.app/Contents/MacOS/cv-rust": macho64(ARM64),
    "CV.app/Contents/Info.plist": (
        b'<?xml version="1.0" encoding="UTF-8"?><plist><dict>'
        b"<key>CFBundleShortVersionString</key><string>"
        + CARGO_VERSION.encode()
        + b"</string></dict></plist>\n"
    ),
    "CV.app/Contents/Resources/CV.icns": b"icns-synthetic\n",
    "CV.app/Contents/Resources/LICENSE.md": b"The MIT License (synthetic control)\n",
    "CV.app/Contents/Resources/THIRD_PARTY_NOTICES.md": b"Synthetic notices\n",
}


def run_script(script, *args):
    return subprocess.run(
        [sys.executable, str(script), *args],
        cwd=REPO,
        capture_output=True,
        text=True,
        timeout=60,
    )


def run_verify(directory, target, canary_file=None, require_canaries=False):
    args = ["--directory", str(directory), "--target", target]
    if canary_file is not None:
        args += ["--canary-file", str(canary_file)]
    if require_canaries:
        args += ["--require-canaries"]
    return run_script(VERIFY, *args)


def run_final(directory, version=CARGO_VERSION, repository="owner/cv-releases", mode=None):
    args = [
        "--final-directory", str(directory),
        "--version", version,
        "--repository", repository,
    ]
    if mode:
        args += [mode]
    return run_script(VERIFY, *args)


def write_file(path, data, mode=0o644):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    path.chmod(mode)
    return path


def make_mac_zip(path, members=None, executable_bits=True, executable_mode=None, cputype=None):
    path.parent.mkdir(parents=True, exist_ok=True)
    if cputype is None:
        cputype = X86_64 if "x64" in path.name else ARM64
    all_members = dict(MAC_MEMBERS)
    all_members["CV.app/Contents/MacOS/cv-rust"] = macho64(cputype)
    if members:
        all_members.update(members)
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as zf:
        for name, data in all_members.items():
            info = zipfile.ZipInfo(name)
            info.create_system = 3
            if name.endswith("/cv-rust"):
                if executable_mode is not None:
                    mode = executable_mode
                else:
                    mode = 0o755 if executable_bits else 0o644
            else:
                mode = 0o644
            info.external_attr = mode << 16
            zf.writestr(info, data)
    return path


class VerifyReleaseTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)

    def dist(self, label):
        path = self.root / label
        path.mkdir(parents=True, exist_ok=True)
        return path

    def test_forbidden_payloads(self):
        cases = {}

        dist = self.dist("env-member")
        make_mac_zip(dist / "cv-macos-arm64.zip", {".env": b"AI_API_KEY=private-canary-value-1234567890\n"})
        cases["env member"] = (dist, "aarch64-apple-darwin")

        dist = self.dist("ds-store")
        make_mac_zip(dist / "cv-macos-arm64.zip", {".DS_Store": b"junk"})
        cases["dot store"] = (dist, "aarch64-apple-darwin")

        dist = self.dist("symbol-sidecar")
        make_mac_zip(dist / "cv-macos-arm64.zip", {"CV.app/Contents/MacOS/cv-rust.pdb": b"symbols"})
        cases["symbol sidecar"] = (dist, "aarch64-apple-darwin")

        dist = self.dist("sourcemap")
        make_mac_zip(dist / "cv-macos-arm64.zip", {"CV.app/Contents/Resources/app.js.map": b"{}"})
        cases["sourcemap"] = (dist, "aarch64-apple-darwin")

        dist = self.dist("source-member")
        make_mac_zip(dist / "cv-macos-arm64.zip", {"src/main.rs": b"fn main() {}\n"})
        cases["source member"] = (dist, "aarch64-apple-darwin")

        dist = self.dist("host-marker")
        make_mac_zip(
            dist / "cv-macos-arm64.zip",
            {"CV.app/Contents/Resources/LICENSE.md": b"host=/Users/private-canary-workstation/secret\n"},
        )
        cases["host marker in decompressed file"] = (dist, "aarch64-apple-darwin")

        dist = self.dist("env-assignment")
        write_file(dist / "cv-linux-x64", elf64(62) + b"xx AI_API_KEY=private-canary-value-1234567890 yy\n", 0o755)
        cases["env assignment"] = (dist, "x86_64-unknown-linux-gnu")

        dist = self.dist("provider-key")
        write_file(dist / "cv-linux-x64", elf64(62) + b"key sk-ant-syntheticprivatecanaryvalue1234567890 end\n", 0o755)
        cases["provider key shape"] = (dist, "x86_64-unknown-linux-gnu")

        dist = self.dist("utf16-canary")
        write_file(dist / "cv-linux-x64", elf64(62) + b"xx" + "private-canary-utf16".encode("utf-16le") + b"yy", 0o755)
        canary = write_file(self.root / "canaries.txt", b"private-canary-utf16\n")
        utf16 = run_verify(dist, "x86_64-unknown-linux-gnu", canary_file=canary)
        self.assertNotEqual(utf16.returncode, 0)
        self.assertNotIn("private-canary-utf16", utf16.stdout + utf16.stderr)

        dist = self.dist("utf16-home")
        write_file(
            dist / "cv-linux-x64",
            elf64(62) + b"xx" + "/Users/private-canary-workstation/secret".encode("utf-16le") + b"yy",
            0o755,
        )
        utf16_home = run_verify(dist, "x86_64-unknown-linux-gnu")
        self.assertNotEqual(utf16_home.returncode, 0)
        self.assertNotIn("private-canary", utf16_home.stdout + utf16_home.stderr)

        for label, (directory, target) in cases.items():
            with self.subTest(label=label):
                bad = run_verify(directory, target)
                self.assertNotEqual(bad.returncode, 0)
                self.assertNotIn("private-canary", bad.stdout + bad.stderr)

        clean_dir = self.dist("clean")
        write_file(clean_dir / "cv-linux-x64", elf64(62), 0o755)
        clean = run_verify(clean_dir, "x86_64-unknown-linux-gnu")
        self.assertEqual(clean.returncode, 0, clean.stdout + clean.stderr)

    def test_packed_binary_tokens_do_not_trigger_secret_assignment(self):
        packed = (
            b"leadersecretsecond = abcdefghijklmnopqrstuvwxyz123456\n"
            b"completionPasswordTooLongFormattedBacktraceStylefgbgunderlineeffectsMissingInvalidEncodingInvalidLengthcipherlength"
            b" = abcdefghijklmnopqrstuvwxyz123456\n"
        )
        dist = self.dist("packed-binary-tokens")
        write_file(dist / "cv-linux-x64", elf64(62) + packed, 0o755)

        clean = run_verify(dist, "x86_64-unknown-linux-gnu")

        self.assertEqual(clean.returncode, 0, clean.stdout + clean.stderr)

    def test_real_secret_assignments_still_fail_in_ascii_and_utf16(self):
        secret = b"abcdefghijklmnopqrstuvwxyz123456"
        cases = {
            "ascii": b"xx AWS_SECRET_ACCESS_KEY=" + secret + b" yy\n",
            "quoted": b'xx client_secret = "' + secret + b'" yy\n',
            "utf16": ("xx AI_API_KEY=" + secret.decode() + " yy\n").encode("utf-16le"),
        }
        for label, payload in cases.items():
            with self.subTest(label=label):
                dist = self.dist(f"real-secret-{label}")
                write_file(dist / "cv-linux-x64", elf64(62) + payload, 0o755)

                bad = run_verify(dist, "x86_64-unknown-linux-gnu")

                self.assertNotEqual(bad.returncode, 0)
                self.assertIn("class=secret-assignment", bad.stderr)
                self.assertNotIn(secret.decode(), bad.stdout + bad.stderr)

    def test_only_expected_artifact(self):
        clean_dir = self.dist("only-clean")
        write_file(clean_dir / "cv-linux-x64", elf64(62), 0o755)
        clean = run_verify(clean_dir, "x86_64-unknown-linux-gnu")
        self.assertEqual(clean.returncode, 0, clean.stdout + clean.stderr)

        missing = self.dist("only-missing")
        self.assertNotEqual(run_verify(missing, "x86_64-unknown-linux-gnu").returncode, 0)

        extra = self.dist("only-extra")
        write_file(extra / "cv-linux-x64", elf64(62), 0o755)
        write_file(extra / "cv-linux-x64.pdb", b"symbols")
        self.assertNotEqual(run_verify(extra, "x86_64-unknown-linux-gnu").returncode, 0)

        wrong = self.dist("only-wrong-name")
        write_file(wrong / "cv-linux-arm64", elf64(183), 0o755)
        self.assertNotEqual(run_verify(wrong, "x86_64-unknown-linux-gnu").returncode, 0)

        notes = self.dist("only-notes")
        write_file(notes / "cv-linux-x64", elf64(62), 0o755)
        write_file(notes / "NOTES.txt", b"unexpected sidecar\n")
        self.assertNotEqual(run_verify(notes, "x86_64-unknown-linux-gnu").returncode, 0)

        link_dir = self.dist("only-symlink")
        target_file = write_file(self.root / "real-binary", elf64(62), 0o755)
        try:
            (link_dir / "cv-linux-x64").symlink_to(target_file)
        except (OSError, NotImplementedError):
            self.skipTest("symlinks unavailable")
        self.assertNotEqual(run_verify(link_dir, "x86_64-unknown-linux-gnu").returncode, 0)

    def test_macos_bundle_permissions(self):
        dist = self.dist("bundle-exec")
        asset = make_mac_zip(dist / "cv-macos-arm64.zip")
        with zipfile.ZipFile(asset) as zf:
            info = zf.getinfo("CV.app/Contents/MacOS/cv-rust")
        bundle_mode = info.external_attr >> 16
        self.assertEqual(bundle_mode & 0o111, 0o111)
        clean = run_verify(dist, "aarch64-apple-darwin")
        self.assertEqual(clean.returncode, 0, clean.stdout + clean.stderr)

        dist = self.dist("bundle-signed")
        make_mac_zip(
            dist / "cv-macos-arm64.zip",
            {"CV.app/Contents/_CodeSignature/CodeResources": b"synthetic-sealed-resources\n"},
        )
        signed = run_verify(dist, "aarch64-apple-darwin")
        self.assertEqual(signed.returncode, 0, signed.stdout + signed.stderr)

        dist = self.dist("bundle-noexec")
        make_mac_zip(dist / "cv-macos-arm64.zip", executable_bits=False)
        bad = run_verify(dist, "aarch64-apple-darwin")
        self.assertNotEqual(bad.returncode, 0)

    def test_all_targets_clean_fixtures_pass(self):
        fixtures = {
            "x86_64-pc-windows-msvc": ("cv-windows-x64.exe", pe64(), 0o644),
            "aarch64-apple-darwin": ("cv-macos-arm64.zip", None, 0o644),
            "x86_64-apple-darwin": ("cv-macos-x64.zip", None, 0o644),
            "x86_64-unknown-linux-gnu": ("cv-linux-x64", elf64(62), 0o755),
            "aarch64-unknown-linux-gnu": ("cv-linux-arm64", elf64(183), 0o755),
        }
        for target, (asset, data, mode) in fixtures.items():
            with self.subTest(target=target):
                dist = self.dist("clean-" + target.replace("/", "-"))
                if data is None:
                    make_mac_zip(dist / asset)
                else:
                    write_file(dist / asset, data, mode)
                result = run_verify(dist, target)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_missing_canary_file_fails_closed(self):
        dist = self.dist("canary-missing")
        write_file(dist / "cv-linux-x64", elf64(62), 0o755)
        bad = run_verify(dist, "x86_64-unknown-linux-gnu", canary_file=self.root / "absent.txt")
        self.assertNotEqual(bad.returncode, 0)

    def test_rejects_empty_and_wrong_arch(self):
        cases = {}

        dist = self.dist("empty-linux")
        write_file(dist / "cv-linux-x64", b"", 0o755)
        cases["empty linux binary"] = (dist, "x86_64-unknown-linux-gnu")

        dist = self.dist("arm-in-x64")
        write_file(dist / "cv-linux-x64", elf64(183), 0o755)
        cases["aarch64 ELF for x86_64"] = (dist, "x86_64-unknown-linux-gnu")

        dist = self.dist("x64-in-arm")
        write_file(dist / "cv-linux-arm64", elf64(62), 0o755)
        cases["x86_64 ELF for aarch64"] = (dist, "aarch64-unknown-linux-gnu")

        dist = self.dist("text-linux")
        write_file(dist / "cv-linux-x64", b"just text, not a binary\n", 0o755)
        cases["non-ELF linux"] = (dist, "x86_64-unknown-linux-gnu")

        dist = self.dist("pe-i386")
        write_file(dist / "cv-windows-x64.exe", pe64(0x14C), 0o644)
        cases["i386 PE for x86_64"] = (dist, "x86_64-pc-windows-msvc")

        dist = self.dist("mz-only")
        write_file(dist / "cv-windows-x64.exe", b"MZ", 0o644)
        cases["truncated PE"] = (dist, "x86_64-pc-windows-msvc")

        dist = self.dist("arm-mac-in-x64-zip")
        make_mac_zip(dist / "cv-macos-x64.zip", cputype=ARM64)
        cases["arm64 Mach-O in x64 zip"] = (dist, "x86_64-apple-darwin")

        dist = self.dist("text-mac")
        make_mac_zip(dist / "cv-macos-arm64.zip", {"CV.app/Contents/MacOS/cv-rust": b"plain text\n"})
        cases["non-Mach-O mac executable"] = (dist, "aarch64-apple-darwin")

        for label, (directory, target) in cases.items():
            with self.subTest(label=label):
                self.assertNotEqual(run_verify(directory, target).returncode, 0)

    def test_owner_exec_bit_semantics(self):
        dist = self.dist("group-x-only")
        write_file(dist / "cv-linux-x64", elf64(62), 0o050)
        self.assertNotEqual(run_verify(dist, "x86_64-unknown-linux-gnu").returncode, 0)

        dist = self.dist("owner-x-only")
        write_file(dist / "cv-linux-x64", elf64(62), 0o500)
        self.assertEqual(run_verify(dist, "x86_64-unknown-linux-gnu").returncode, 0)

        dist = self.dist("mac-owner-x-only")
        make_mac_zip(dist / "cv-macos-arm64.zip", executable_mode=0o700)
        self.assertEqual(run_verify(dist, "aarch64-apple-darwin").returncode, 0)

    def test_require_canaries_fails_closed(self):
        dist = self.dist("canary-required")
        write_file(dist / "cv-linux-x64", elf64(62), 0o755)

        self.assertNotEqual(
            run_verify(dist, "x86_64-unknown-linux-gnu", require_canaries=True).returncode, 0
        )

        empty = write_file(self.root / "empty-canaries.txt", b"# comments only\n\n")
        self.assertNotEqual(
            run_verify(dist, "x86_64-unknown-linux-gnu", canary_file=empty, require_canaries=True).returncode, 0
        )
        # Without the requirement, an empty/comment-only list stays generic.
        self.assertEqual(
            run_verify(dist, "x86_64-unknown-linux-gnu", canary_file=empty).returncode, 0
        )

        real = write_file(self.root / "real-canaries.txt", b"private-canary-value-1\n")
        self.assertEqual(
            run_verify(dist, "x86_64-unknown-linux-gnu", canary_file=real, require_canaries=True).returncode, 0
        )


class PackageTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)

    def dist(self, label):
        return self.root / label

    def package(self, target, binary, out, version=CARGO_VERSION):
        return run_script(
            PACKAGE,
            "--target",
            target,
            "--version",
            version,
            "--out",
            str(out),
            "--binary",
            str(binary),
        )

    def test_package_linux_windows_and_macos(self):
        binary = write_file(self.root / "bin" / "cv-rust", elf64(62), 0o755)

        out = self.dist("dist-linux")
        result = self.package("x86_64-unknown-linux-gnu", binary, out)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        asset = out / "cv-linux-x64"
        self.assertEqual(asset.read_bytes(), elf64(62))
        self.assertEqual(stat.S_IMODE(asset.stat().st_mode) & 0o111, 0o111)
        self.assertEqual(run_verify(out, "x86_64-unknown-linux-gnu").returncode, 0)

        win_binary = write_file(self.root / "bin" / "cv-rust.exe", pe64(), 0o755)
        out = self.dist("dist-windows")
        result = self.package("x86_64-pc-windows-msvc", win_binary, out)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual((out / "cv-windows-x64.exe").read_bytes(), pe64())

        payload = b"synthetic /Users/builder/.cargo/registry/src/x end\n"
        mac_data = macho64(ARM64, text_payload=payload)
        mac_binary = write_file(self.root / "bin" / "cv-rust-mac", mac_data, 0o755)
        out = self.dist("dist-macos")
        result = self.package("aarch64-apple-darwin", mac_binary, out)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        with zipfile.ZipFile(out / "cv-macos-arm64.zip") as zf:
            names = set(zf.namelist())
            self.assertTrue(set(MAC_MEMBERS).issubset(names))
            member = zf.read("CV.app/Contents/MacOS/cv-rust")
            self.assertNotIn(b"/Users/", member)
            mode = zf.getinfo("CV.app/Contents/MacOS/cv-rust").external_attr >> 16
            self.assertEqual(mode & 0o111, 0o111)
            self.assertIn(CARGO_VERSION.encode(), zf.read("CV.app/Contents/Info.plist"))
            plist = plistlib.loads(zf.read("CV.app/Contents/Info.plist"))
            self.assertIs(plist.get("LSUIElement"), True, "macOS bundle must stay a background UI element")
            notices = zf.read("CV.app/Contents/Resources/THIRD_PARTY_NOTICES.md")
            self.assertIn(b"MIT License", notices)
            self.assertIn(b"## Fonts", notices)
            self.assertIn(b"Inter-LICENSE.txt", notices)
        self.assertEqual(run_verify(out, "aarch64-apple-darwin").returncode, 0)

    def test_package_remaps_windows_home_path_encodings_and_separators(self):
        payload = (
            b"prefix "
            b"C:\\Users\\RUNNER~1\\CARGO~1\\registry\\src\\crate\\a.c "
            b"C:\\Users\\runneradmin\\AppData\\Local\\Temp\\b.c "
            b"C:/Users/runneradmin/AppData/Local/Temp/c.c "
            b"C:/Users/runneradmin/.cargo/registry/src/d.c "
            + "C:\\Users\\runneradmin\\AppData\\Local\\Temp\\e.c".encode("utf-16le")
            + "C:/Users/runneradmin/AppData/Local/Temp/f.c".encode("utf-16le")
            + b" suffix\n"
        )
        binary = write_file(self.root / "bin" / "cv-rust-short.exe", pe64() + payload, 0o755)
        out = self.dist("dist-windows-short")
        result = self.package("x86_64-pc-windows-msvc", binary, out)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        packaged = (out / "cv-windows-x64.exe").read_bytes()
        self.assertEqual(len(packaged), len(pe64() + payload), "remap preserves byte length")
        self.assertNotIn(b"Users", packaged)
        self.assertNotIn("Users".encode("utf-16le"), packaged)
        self.assertIn(b"CARGO~1\\registry\\src\\crate\\a.c", packaged)
        self.assertIn(b"suffix", packaged)
        verified = run_verify(out, "x86_64-pc-windows-msvc")
        self.assertEqual(verified.returncode, 0, verified.stdout + verified.stderr)

    def test_package_rejects_version_mismatch_and_unknown_target(self):
        binary = write_file(self.root / "bin" / "cv-rust", elf64(62), 0o755)

        out = self.dist("dist-version")
        bad = self.package("x86_64-unknown-linux-gnu", binary, out, version="9.9.9")
        self.assertNotEqual(bad.returncode, 0)
        self.assertFalse((out / "cv-linux-x64").exists())

        out = self.dist("dist-unknown")
        bad = self.package("x86_64-unknown-freebsd", binary, out)
        self.assertNotEqual(bad.returncode, 0)


EXPECTED_PLATFORM_ASSETS = {
    "cv-linux-arm64",
    "cv-linux-x64",
    "cv-macos-arm64.zip",
    "cv-macos-x64.zip",
    "cv-windows-x64.exe",
}


def build_final_dir(root, label="final"):
    dist = root / label
    dist.mkdir(parents=True, exist_ok=True)
    write_file(dist / "cv-linux-x64", elf64(62), 0o755)
    write_file(dist / "cv-linux-arm64", elf64(183), 0o755)
    write_file(dist / "cv-windows-x64.exe", pe64(), 0o644)
    make_mac_zip(dist / "cv-macos-arm64.zip")
    make_mac_zip(dist / "cv-macos-x64.zip")
    write_file(dist / "THIRD_PARTY_NOTICES.md", b"synthetic notices\n")
    return dist


class FinalReleaseTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)

    def test_final_release_inventory(self):
        final = build_final_dir(self.root)
        generated = run_final(final, mode="--write-checksums")
        self.assertEqual(generated.returncode, 0, generated.stdout + generated.stderr)

        lines = (final / "SHA256SUMS").read_text(encoding="utf-8").splitlines()
        checksums = {}
        for line in lines:
            digest, name = line.split("  ")
            checksums[name] = digest
        self.assertEqual(set(checksums), EXPECTED_PLATFORM_ASSETS)
        self.assertTrue(all(len(digest) == 64 for digest in checksums.values()))
        self.assertEqual([line.split("  ")[1] for line in lines], sorted(EXPECTED_PLATFORM_ASSETS))
        for name, digest in checksums.items():
            self.assertEqual(digest, hashlib.sha256((final / name).read_bytes()).hexdigest())

        verified = run_final(final, mode="--verify-final")
        self.assertEqual(verified.returncode, 0, verified.stdout + verified.stderr)

        missing = build_final_dir(self.root, "final-missing")
        (missing / "cv-linux-arm64").unlink()
        self.assertNotEqual(run_final(missing, mode="--write-checksums").returncode, 0)

        extra = build_final_dir(self.root, "final-extra")
        write_file(extra / "cv-source.tar.gz", b"generated source archive\n")
        self.assertNotEqual(run_final(extra, mode="--write-checksums").returncode, 0)
        self.assertNotEqual(run_final(extra, mode="--verify-final").returncode, 0)

        duplicate = build_final_dir(self.root, "final-duplicate")
        self.assertEqual(run_final(duplicate, mode="--write-checksums").returncode, 0)
        sums = (duplicate / "SHA256SUMS").read_text(encoding="utf-8")
        (duplicate / "SHA256SUMS").write_text(sums + sums.splitlines()[0] + "\n", encoding="utf-8")
        self.assertNotEqual(run_final(duplicate, mode="--verify-final").returncode, 0)

        wrong_digest = build_final_dir(self.root, "final-wrong-digest")
        self.assertEqual(run_final(wrong_digest, mode="--write-checksums").returncode, 0)
        sums = (wrong_digest / "SHA256SUMS").read_text(encoding="utf-8")
        flipped = ("0" if sums[0] != "0" else "1") + sums[1:]
        (wrong_digest / "SHA256SUMS").write_text(flipped, encoding="utf-8")
        bad_digest = run_final(wrong_digest, mode="--verify-final")
        self.assertNotEqual(bad_digest.returncode, 0)
        self.assertIn("class=checksum-mismatch", bad_digest.stderr)

        unsorted = build_final_dir(self.root, "final-unsorted")
        self.assertEqual(run_final(unsorted, mode="--write-checksums").returncode, 0)
        lines = (unsorted / "SHA256SUMS").read_text(encoding="utf-8").splitlines()
        (unsorted / "SHA256SUMS").write_text("\n".join(reversed(lines)) + "\n", encoding="utf-8")
        self.assertNotEqual(run_final(unsorted, mode="--verify-final").returncode, 0)

        linked = build_final_dir(self.root, "final-symlink")
        (linked / "cv-linux-x64").unlink()
        try:
            (linked / "cv-linux-x64").symlink_to(self.root / "elsewhere")
        except (OSError, NotImplementedError):
            self.skipTest("symlinks unavailable")
        self.assertNotEqual(run_final(linked, mode="--write-checksums").returncode, 0)

    def test_final_rejects_wrong_arch_and_empty(self):
        # ELF aarch64 binary named as the linux-x64 asset.
        wrong = build_final_dir(self.root, "final-wrong-arch-linux")
        write_file(wrong / "cv-linux-x64", elf64(183), 0o755)
        for mode_args in ({}, {"mode": "--write-checksums"}):
            bad = run_final(wrong, **mode_args)
            self.assertNotEqual(bad.returncode, 0)
            self.assertIn("class=wrong-arch", bad.stderr)
        # An altered asset must also fail once checksums exist.
        altered = build_final_dir(self.root, "final-wrong-arch-after-sums")
        self.assertEqual(run_final(altered, mode="--write-checksums").returncode, 0)
        write_file(altered / "cv-linux-x64", elf64(183), 0o755)
        bad = run_final(altered, mode="--verify-final")
        self.assertNotEqual(bad.returncode, 0)
        self.assertIn("class=wrong-arch", bad.stderr)

        # x86_64 Mach-O inside the arm64 macOS zip (inner executable).
        wrong_mac = build_final_dir(self.root, "final-wrong-arch-mac")
        make_mac_zip(wrong_mac / "cv-macos-arm64.zip", cputype=X86_64)
        bad = run_final(wrong_mac)
        self.assertNotEqual(bad.returncode, 0)
        self.assertIn("class=wrong-arch", bad.stderr)

        # i386 PE named as the windows-x64 asset.
        wrong_pe = build_final_dir(self.root, "final-wrong-arch-pe")
        write_file(wrong_pe / "cv-windows-x64.exe", pe64(0x14C), 0o644)
        bad = run_final(wrong_pe)
        self.assertNotEqual(bad.returncode, 0)
        self.assertIn("class=wrong-arch", bad.stderr)

        # Empty file named as a platform asset.
        empty = build_final_dir(self.root, "final-empty")
        write_file(empty / "cv-linux-x64", b"", 0o755)
        bad = run_final(empty)
        self.assertNotEqual(bad.returncode, 0)
        self.assertIn("class=empty-artifact", bad.stderr)

        # Non-binary text named as a platform asset.
        text = build_final_dir(self.root, "final-text")
        write_file(text / "cv-linux-arm64", b"just text, not a binary\n", 0o755)
        bad = run_final(text)
        self.assertNotEqual(bad.returncode, 0)
        self.assertIn("class=invalid-format", bad.stderr)

    def test_release_destination(self):
        final = build_final_dir(self.root)
        good = run_final(final, repository="owner/cv-releases")
        self.assertEqual(good.returncode, 0, good.stdout + good.stderr)
        same_repo = run_final(final, repository="owner/cv")
        self.assertEqual(same_repo.returncode, 0, same_repo.stdout + same_repo.stderr)

        for bad_slug in (
            "owner/cv-rust",
            "owner/other-repo",
            "cv-releases",
            "owner/cv-releases/extra",
            "https://github.com/owner/cv-releases",
            "../cv-releases",
            "owner/.cv-releases",
            "owner//cv-releases",
            "",
        ):
            with self.subTest(slug=bad_slug):
                bad = run_final(final, repository=bad_slug)
                self.assertNotEqual(bad.returncode, 0)
                if bad_slug:
                    self.assertIn("class=invalid-destination", bad.stderr)

    def test_version_agreement(self):
        final = build_final_dir(self.root)
        good = run_final(final, version=CARGO_VERSION)
        self.assertEqual(good.returncode, 0, good.stdout + good.stderr)

        for bad_version in ("9.9.9", "v" + CARGO_VERSION, "0.1", CARGO_VERSION + "-rc1", ""):
            with self.subTest(version=bad_version):
                bad = run_final(final, version=bad_version)
                self.assertNotEqual(bad.returncode, 0)
                if bad_version:
                    self.assertIn("class=", bad.stderr)
                    self.assertNotIn("class=internal-error", bad.stderr)


class PublicTreeTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)

    def check_tree(self, payload):
        tree_file = write_file(self.root / "tree.json", json.dumps(payload).encode())
        return run_script(VERIFY, "--check-public-tree", str(tree_file))

    def test_public_tree_allowlist(self):
        good = self.check_tree({
            "truncated": False,
            "tree": [
                {"path": "README.md", "type": "blob"},
                {"path": "INSTALL.md", "type": "blob"},
                {"path": "LICENSE", "type": "blob"},
                {"path": "LICENSE-MIT", "type": "blob"},
            ],
        })
        self.assertEqual(good.returncode, 0, good.stdout + good.stderr)

        source = self.check_tree({"tree": [{"path": "src/main.rs", "type": "blob"}]})
        self.assertNotEqual(source.returncode, 0)
        self.assertIn("class=public-tree-unexpected-path", source.stderr)

        nested = self.check_tree({"tree": [{"path": "docs/README.md", "type": "blob"}]})
        self.assertNotEqual(nested.returncode, 0)

        stray = self.check_tree({"tree": [{"path": ".gitignore", "type": "blob"}]})
        self.assertNotEqual(stray.returncode, 0)

        truncated = self.check_tree({"truncated": True, "tree": [{"path": "README.md", "type": "blob"}]})
        self.assertNotEqual(truncated.returncode, 0)
        self.assertIn("class=public-tree-truncated", truncated.stderr)

        malformed = write_file(self.root / "bad.json", b"not json\n")
        bad = run_script(VERIFY, "--check-public-tree", str(malformed))
        self.assertNotEqual(bad.returncode, 0)
        self.assertIn("class=invalid-public-tree", bad.stderr)


def load_package_module():
    spec = importlib.util.spec_from_file_location("cv_package_under_test", PACKAGE)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def make_js_repo(root, with_unsourced=False):
    write_file(root / "LICENSE.md", b"Synthetic CV license\n")
    write_file(root / "Cargo.lock", b'version = 3\n', 0o644)
    (root / "public" / "fonts").mkdir(parents=True, exist_ok=True)

    def js_pkg(name, version, license_value, license_text=None):
        meta = {"name": name, "version": version}
        if license_value is not None:
            meta["license"] = license_value
        pkg_dir = root / "node_modules" / name
        write_file(pkg_dir / "package.json", json.dumps(meta).encode())
        if license_text is not None:
            write_file(pkg_dir / "LICENSE", license_text)

    js_pkg("foo", "1.0.0", "MIT", b"foo MIT license text\n")
    js_pkg("bar", "2.0.0", "ISC")
    js_pkg("baz", "3.0.0", "ISC", b"baz ISC license text\n")
    if with_unsourced:
        js_pkg("qux", "0.1.0", None)
    return root


class JsNoticesTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.module = load_package_module()

    def test_js_license_texts_included_and_canonical_fallback(self):
        repo = make_js_repo(self.root / "repo")
        self.module.REPO = repo
        notices = self.module.build_notices(complete=True)
        self.assertIn("## JavaScript dependencies", notices)
        self.assertIn("### foo@1.0.0", notices)
        self.assertIn("foo MIT license text", notices)
        self.assertIn("### bar@2.0.0", notices)
        self.assertIn("(canonical ISC text; this package ships no license file)", notices)
        self.assertIn("baz ISC license text", notices)

    def test_js_unsourced_fails_complete_mode(self):
        repo = make_js_repo(self.root / "repo-unsourced", with_unsourced=True)
        self.module.REPO = repo
        with self.assertRaises(self.module.NoticesIncomplete) as ctx:
            self.module.build_notices(complete=True)
        self.assertIn("npm:qux@0.1.0", ctx.exception.crates)
        embedded = self.module.build_notices(complete=False)
        self.assertIn("### qux@0.1.0", embedded)
        self.assertIn("(license text not available in this build environment)", embedded)

    def test_missing_node_modules_fails_complete_mode(self):
        repo = make_js_repo(self.root / "repo-none")
        import shutil
        shutil.rmtree(repo / "node_modules")
        self.module.REPO = repo
        with self.assertRaises(self.module.NoticesIncomplete):
            self.module.build_notices(complete=True)


if __name__ == "__main__":
    unittest.main()
