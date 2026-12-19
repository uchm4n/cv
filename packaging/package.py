#!/usr/bin/env python3
"""Package the approved standalone executable (CI tool, stdlib only).

    python3 packaging/package.py --target <rust-triple> --version <semver> --out dist

The version must agree with Cargo.toml. macOS targets produce a zip
containing only CV.app (binary, Info.plist, icon, license notices);
Windows/Linux targets produce the single executable asset. Nothing
else (no source, .env, logs, or databases) is copied.
"""

import argparse
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
import zipfile
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent

TARGET_ASSETS = {
    "x86_64-pc-windows-msvc": "cv-windows-x64.exe",
    "aarch64-apple-darwin": "cv-macos-arm64.zip",
    "x86_64-apple-darwin": "cv-macos-x64.zip",
    "x86_64-unknown-linux-gnu": "cv-linux-x64",
    "aarch64-unknown-linux-gnu": "cv-linux-arm64",
}
MAC_TARGETS = {"aarch64-apple-darwin", "x86_64-apple-darwin"}
# env!/proc-macro strings bypass rustc --remap-path-prefix, and MSVC C
# builds have no file-prefix-map so __FILE__/file!() leak the build user's
# home path. Cover the same home-path shapes verify_release.py rejects in
# both ASCII and UTF-16LE. Same-length rewrite; all other bytes untouched.
BUILD_PATH_PATTERNS = [
    re.compile(rb"/(?:Users|home|root)/[^/\x00\"']{1,64}/"),
    re.compile(rb"[A-Za-z]:\\Users\\[^\\\x00\"']{1,64}\\", re.IGNORECASE),
    re.compile(
        rb"/\x00(?:U\x00s\x00e\x00r\x00s\x00/\x00|h\x00o\x00m\x00e\x00/\x00|r\x00o\x00o\x00t\x00/\x00)"
        rb"(?:[A-Za-z0-9._-]\x00){1,64}/\x00"
    ),
    re.compile(
        rb"[A-Za-z]\x00:\x00\\\x00U\x00s\x00e\x00r\x00s\x00\\\x00"
        rb"(?:[A-Za-z0-9._-]\x00){1,64}\\\x00",
        re.IGNORECASE,
    ),
]
MACHO_MAGICS = {
    b"\xfe\xed\xfa\xce",
    b"\xce\xfa\xed\xfe",
    b"\xfe\xed\xfa\xcf",
    b"\xcf\xfa\xed\xfe",
    b"\xca\xfe\xba\xbe",
}
SEMVER = re.compile(
    r"(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)"
    r"(?:-[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?"
    r"(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?"
)


def fail(cls):
    print(f"FAIL class={cls}", file=sys.stderr)
    return 1


def remap_build_paths(data):
    def replace(match):
        raw = match.group()
        if b"\x00" in raw:
            text = raw.decode("utf-16le")
            if text.startswith("/"):
                out = "/" + "x" * (len(text) - 2) + "/"
            else:
                out = text[:3] + "x" * (len(text) - 4) + "\\"
            return out.encode("utf-16le")
        if raw.startswith(b"/"):
            return b"/" + b"x" * (len(raw) - 2) + b"/"
        return raw[:3] + b"x" * (len(raw) - 4) + b"\\"

    for pattern in BUILD_PATH_PATTERNS:
        data = pattern.sub(replace, data)
    return data


def cargo_version():
    with open(REPO / "Cargo.toml", "rb") as fh:
        return tomllib.load(fh)["package"]["version"]


def host_triple():
    system = platform.system().lower()
    machine = platform.machine().lower()
    arch = {"x86_64": "x86_64", "amd64": "x86_64", "arm64": "aarch64", "aarch64": "aarch64"}.get(machine)
    if arch is None:
        return None
    if system == "darwin":
        return f"{arch}-apple-darwin"
    if system == "linux":
        return f"{arch}-unknown-linux-gnu"
    if system == "windows":
        return f"{arch}-pc-windows-msvc"
    return None


def binary_name(target):
    return "cv-rust.exe" if target == "x86_64-pc-windows-msvc" else "cv-rust"


def find_binary(target, explicit, target_dir):
    if explicit:
        path = Path(explicit)
        return path if path.is_file() else None
    base = Path(target_dir or os.environ.get("CARGO_TARGET_DIR") or (REPO / "target"))
    if not base.is_absolute():
        base = REPO / base
    name = binary_name(target)
    triple_path = base / target / "release" / name
    if triple_path.is_file():
        return triple_path
    host_path = base / "release" / name
    # A host build only qualifies when it actually is the requested target.
    if host_path.is_file() and host_triple() == target:
        return host_path
    return None


class NoticesIncomplete(Exception):
    def __init__(self, crates):
        self.crates = crates


def _registry_src_dirs():
    roots = []
    cargo_home = os.environ.get("CARGO_HOME")
    if cargo_home:
        roots.append(Path(cargo_home) / "registry" / "src")
    roots.append(Path.home() / ".cargo" / "registry" / "src")
    found = []
    for root in roots:
        if root.is_dir():
            found.extend(p for p in sorted(root.iterdir()) if p.is_dir())
    return found


def _crate_dir(pkg, src_dirs):
    if "source" not in pkg:
        patched = REPO / "patches" / pkg["name"]
        return patched if (patched / "Cargo.toml").is_file() else None
    dirname = f"{pkg['name']}-{pkg['version']}"
    for src in src_dirs:
        candidate = src / dirname
        if candidate.is_dir():
            return candidate
    return None


def _crate_license(crate_dir):
    manifest = crate_dir / "Cargo.toml"
    if not manifest.is_file():
        return None, None
    try:
        with open(manifest, "rb") as fh:
            package = tomllib.load(fh).get("package", {})
    except Exception:
        return None, None
    return package.get("license"), package.get("license-file")


def _texts_from_paths(paths):
    texts = []
    seen = set()
    for path in paths:
        data = path.read_bytes()
        if data in seen:
            continue
        seen.add(data)
        texts.append(data.decode("utf-8", errors="replace"))
    return texts


def _crate_license_texts(crate_dir, license_file):
    if license_file:
        only = crate_dir / license_file
        paths = [only] if only.is_file() else []
    else:
        paths = sorted(
            f for f in crate_dir.iterdir()
            if f.is_file() and f.name.upper().startswith(("LICENSE", "LICENCE"))
        )
    return _texts_from_paths(paths)


def _js_license_expr(meta):
    lic = meta.get("license")
    if isinstance(lic, str) and lic.strip():
        return lic.strip()
    if isinstance(lic, dict) and lic.get("type"):
        return str(lic["type"])
    values = lic if isinstance(lic, list) else meta.get("licenses")
    if isinstance(values, list):
        types = [str(v["type"]) for v in values if isinstance(v, dict) and v.get("type")]
        if types:
            return " OR ".join(types)
    return None


def _js_packages():
    """Every package under node_modules (top-level, scoped, and nested),
    as (name, version, license expr, license texts). None when
    node_modules does not exist (npm ci has not run)."""
    root = REPO / "node_modules"
    if not root.is_dir():
        return None
    found = {}
    stack = [root]
    while stack:
        current = stack.pop()
        if current != root:
            manifest = current / "package.json"
            if manifest.is_file():
                try:
                    with open(manifest, encoding="utf-8", errors="replace") as fh:
                        meta = json.load(fh)
                except Exception:
                    meta = {}
                if isinstance(meta, dict):
                    name = str(meta.get("name") or current.name)
                    version = str(meta.get("version") or "0.0.0")
                    found.setdefault((name, version), (current, _js_license_expr(meta)))
        if current == root:
            child_dirs = [p for p in current.iterdir() if p.is_dir()]
        else:
            nested = current / "node_modules"
            child_dirs = [p for p in nested.iterdir() if p.is_dir()] if nested.is_dir() else []
        for child in sorted(child_dirs, reverse=True):
            if child.name.startswith("@"):
                stack.extend(p for p in sorted(child.iterdir(), reverse=True) if p.is_dir())
            elif current == root and child.name == "node_modules":
                continue
            else:
                stack.append(child)
    entries = []
    for (name, version), (directory, expr) in sorted(found.items()):
        paths = sorted(
            f for f in directory.iterdir()
            if f.is_file() and f.name.upper().startswith(("LICENSE", "LICENCE", "COPYING"))
        )
        entries.append({
            "name": name,
            "version": version,
            "expr": expr,
            "texts": _texts_from_paths(paths),
        })
    return entries


def _expr_ids(expr):
    expr = re.sub(r"\bWITH\s+\S+", "", expr).replace("(", " ").replace(")", " ")
    ids = []
    for part in re.split(r"\s+(?:OR|AND)\s+|/", expr):
        part = part.strip()
        if part and part not in ("OR", "AND"):
            ids.append(part)
    return ids


def _ensure_newline(text):
    return text if text.endswith("\n") else text + "\n"


def build_notices(complete=False):
    """Full license texts for CV, fonts, the icon note, every Cargo.lock
    crate, and every JavaScript package under node_modules. Crates and
    packages ship their texts (used verbatim); one with no license file
    falls back to the canonical SPDX text harvested from a
    single-license sibling (or vendored under packaging/licenses/).
    With complete=True anything that cannot be located or sourced
    raises NoticesIncomplete (the publish-collateral gate); otherwise
    such entries are noted inline and only covers what this build
    environment actually downloaded / installed.
    """
    license_path = REPO / "LICENSE.md"
    if not license_path.is_file():
        return None
    parts = [
        "# Third-party notices\n",
        "## CV\n",
        license_path.read_text(encoding="utf-8"),
        "\nThe application icon (CV.icns) ships with CV under the license above.\n",
        "\n## Fonts\n",
    ]
    font_dir = REPO / "public" / "fonts"
    for font_license in sorted(font_dir.glob("*LICENSE*.txt")):
        parts.append(f"\n### {font_license.name}\n")
        parts.append(font_license.read_text(encoding="utf-8"))
    parts.append(
        "\n## Rust dependencies\n\n"
        "Full license texts for the crates in Cargo.lock, as shipped by each "
        "crate. Where a crate ships no license file, the canonical SPDX text "
        "is reproduced instead and noted per crate.\n"
    )

    packages = []
    lock_path = REPO / "Cargo.lock"
    if lock_path.is_file():
        with open(lock_path, "rb") as fh:
            packages = tomllib.load(fh).get("package", [])
    pkgs = sorted(
        {(p["name"], str(p["version"])): p for p in packages if p.get("name") != "cv-rust"}.items()
    )
    src_dirs = _registry_src_dirs()
    located = {}
    for (name, version), pkg in pkgs:
        crate_dir = _crate_dir(pkg, src_dirs)
        if crate_dir is not None:
            located[(name, version)] = crate_dir

    js_entries = _js_packages()
    canonical = {}
    for (name, version), crate_dir in sorted(located.items()):
        expr, license_file = _crate_license(crate_dir)
        if expr and re.fullmatch(r"[A-Za-z0-9.+\-]+", expr.strip()):
            texts = _crate_license_texts(crate_dir, license_file)
            if texts:
                canonical.setdefault(expr.strip(), texts[0])
    for entry in js_entries or []:
        expr = entry["expr"]
        if expr and re.fullmatch(r"[A-Za-z0-9.+\-]+", expr.strip()) and entry["texts"]:
            canonical.setdefault(expr.strip(), entry["texts"][0])
    vendored = REPO / "packaging" / "licenses"
    if vendored.is_dir():
        for vendored_file in sorted(vendored.glob("*.txt")):
            canonical[vendored_file.stem] = vendored_file.read_text(
                encoding="utf-8", errors="replace"
            )

    unsourced = []
    for (name, version), _pkg in pkgs:
        parts.append(f"\n### {name} {version}\n")
        crate_dir = located.get((name, version))
        if crate_dir is None:
            unsourced.append(f"{name}-{version}")
            if not complete:
                parts.append("\n(not downloaded in this build environment)\n")
            continue
        expr, license_file = _crate_license(crate_dir)
        label = license_file or expr or "unknown"
        parts.append(f"\nLicense: {label}\n")
        texts = _crate_license_texts(crate_dir, license_file)
        if texts:
            for text in texts:
                parts.append("\n" + _ensure_newline(text))
            continue
        ids = _expr_ids(expr) if expr else []
        if ids and all(spdx in canonical for spdx in ids):
            for spdx in ids:
                parts.append(f"\n(canonical {spdx} text; this crate ships no license file)\n\n")
                parts.append(_ensure_newline(canonical[spdx]))
            continue
        unsourced.append(f"{name}-{version}")
        if not complete:
            parts.append("\n(license text not available in this build environment)\n")

    parts.append(
        "\n## JavaScript dependencies\n\n"
        "Full license texts for the JavaScript packages under node_modules "
        "(the superset bundled into the frontend), as shipped by each "
        "package. Where a package ships no license file, the canonical SPDX "
        "text is reproduced instead and noted per package.\n"
    )
    if not js_entries:
        unsourced.append("node_modules")
        if not complete:
            parts.append("\n(node_modules not available in this build environment)\n")
    else:
        for entry in js_entries:
            name, version = entry["name"], entry["version"]
            expr, texts = entry["expr"], entry["texts"]
            parts.append(f"\n### {name}@{version}\n")
            parts.append(f"\nLicense: {expr or 'unknown'}\n")
            if texts:
                for text in texts:
                    parts.append("\n" + _ensure_newline(text))
                continue
            ids = _expr_ids(expr) if expr else []
            if ids and all(spdx in canonical for spdx in ids):
                for spdx in ids:
                    parts.append(f"\n(canonical {spdx} text; this package ships no license file)\n\n")
                    parts.append(_ensure_newline(canonical[spdx]))
                continue
            unsourced.append(f"npm:{name}@{version}")
            if not complete:
                parts.append("\n(license text not available in this build environment)\n")
    if complete and unsourced:
        raise NoticesIncomplete(sorted(set(unsourced)))
    return "".join(parts)


def package(target, version, out_dir, binary):
    asset = TARGET_ASSETS[target]
    out = Path(out_dir)
    if not out.is_absolute():
        out = REPO / out
    if out.resolve() in (REPO.resolve(), Path(out.anchor), Path.home().resolve()):
        return fail("invalid-out-directory")
    binary = Path(binary)
    if not binary.is_file() or binary.is_symlink():
        return fail("binary-unavailable")
    out.mkdir(parents=True, exist_ok=True)

    if target in MAC_TARGETS:
        return package_mac(target, version, out, asset, binary)
    return package_plain(out, asset, binary)


def package_plain(out, asset, binary):
    data = remap_build_paths(binary.read_bytes())
    tmp = out / (asset + ".tmp")
    tmp.write_bytes(data)
    tmp.chmod(0o755)
    os.replace(tmp, out / asset)
    print(f"OK packaged asset={asset}")
    return 0


def package_mac(target, version, out, asset, binary):
    plist_src = REPO / "packaging" / "macos" / "Info.plist"
    icon_src = REPO / "packaging" / "macos" / "CV.icns"
    notices = build_notices()
    if not plist_src.is_file() or not icon_src.is_file() or notices is None:
        return fail("bundle-assets-unavailable")
    plist_text = plist_src.read_text(encoding="utf-8")
    if "__VERSION__" not in plist_text:
        return fail("plist-version-placeholder-missing")
    binary_data = remap_build_paths(binary.read_bytes())
    members = {
        "CV.app/Contents/MacOS/cv-rust": (binary_data, 0o755),
        "CV.app/Contents/Info.plist": (plist_text.replace("__VERSION__", version).encode(), 0o644),
        "CV.app/Contents/Resources/CV.icns": (icon_src.read_bytes(), 0o644),
        "CV.app/Contents/Resources/LICENSE.md": (
            (REPO / "LICENSE.md").read_bytes(),
            0o644,
        ),
        "CV.app/Contents/Resources/THIRD_PARTY_NOTICES.md": (notices.encode(), 0o644),
    }
    tmp_zip = out / (asset + ".tmp")
    with tempfile.TemporaryDirectory(prefix="cv-package-") as staging:
        # Stage on disk so a patched Mach-O can be ad-hoc re-signed
        # (signature validity only; not Developer ID/Gatekeeper signing).
        stage_root = Path(staging)
        for name, (data, mode) in members.items():
            staged = stage_root / name
            staged.parent.mkdir(parents=True, exist_ok=True)
            staged.write_bytes(data)
            staged.chmod(mode)
        if binary_data[:4] in MACHO_MAGICS and sys.platform == "darwin":
            codesign = shutil.which("codesign")
            if codesign is None:
                return fail("resign-unavailable")
            result = subprocess.run(
                [codesign, "--force", "--sign", "-", "--timestamp=none", str(stage_root / "CV.app")],
                capture_output=True,
                timeout=120,
            )
            if result.returncode != 0:
                return fail("resign-failed")
            members["CV.app/Contents/MacOS/cv-rust"] = (
                (stage_root / "CV.app/Contents/MacOS/cv-rust").read_bytes(),
                0o755,
            )
            code_resources = stage_root / "CV.app/Contents/_CodeSignature/CodeResources"
            if code_resources.is_file():
                members["CV.app/Contents/_CodeSignature/CodeResources"] = (
                    code_resources.read_bytes(),
                    0o644,
                )
        stage_zip = stage_root / asset
        with zipfile.ZipFile(stage_zip, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as zf:
            for name in sorted(members):
                data, mode = members[name]
                info = zipfile.ZipInfo(name, date_time=(1980, 1, 1, 0, 0, 0))
                info.compress_type = zipfile.ZIP_DEFLATED
                info.create_system = 3
                info.external_attr = mode << 16
                zf.writestr(info, data)
        shutil.copyfile(stage_zip, tmp_zip)
    tmp_zip.chmod(0o644)
    os.replace(tmp_zip, out / asset)
    print(f"OK packaged asset={asset}")
    return 0


def main():
    parser = argparse.ArgumentParser(description="Package the standalone executable for a target.")
    parser.add_argument("--target")
    parser.add_argument("--version")
    parser.add_argument("--out")
    parser.add_argument("--binary", default=None, help="Explicit built binary (default: from target dir).")
    parser.add_argument("--target-dir", default=None, help="Cargo target directory (default: $CARGO_TARGET_DIR or target/).")
    parser.add_argument(
        "--generate-notices",
        metavar="PATH",
        help="Write complete THIRD_PARTY_NOTICES.md to PATH and exit (publish collateral).",
    )
    args = parser.parse_args()
    try:
        if args.generate_notices:
            try:
                notices = build_notices(complete=True)
            except NoticesIncomplete as exc:
                print(
                    f"FAIL class=notices-incomplete crates={','.join(exc.crates)}",
                    file=sys.stderr,
                )
                return 1
            if notices is None:
                return fail("notices-unavailable")
            Path(args.generate_notices).write_text(notices, encoding="utf-8")
            print(f"OK notices path={args.generate_notices}")
            return 0
        if not args.target or not args.version or not args.out:
            parser.error("--target, --version and --out are required (or use --generate-notices)")
        if args.target not in TARGET_ASSETS:
            return fail("unknown-target")
        if not SEMVER.fullmatch(args.version):
            return fail("invalid-version")
        if args.version != cargo_version():
            return fail("version-mismatch")
        binary = find_binary(args.target, args.binary, args.target_dir)
        if binary is None:
            return fail("binary-unavailable")
        return package(args.target, args.version, args.out, binary)
    except Exception:
        return fail("internal-error")


if __name__ == "__main__":
    sys.exit(main())
