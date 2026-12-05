"""Generates the pinned install data for Vibe: what Vibe Work downloads, from where, with which
checksums, when it installs Vibe for the user at setup (crate `vw-vibe-install`).

Vibe Work ships no Vibe. With the user's consent it installs, into an app-private folder:
- uv, from Astral's official GitHub release, checked against the release's SHA-256;
- a Python through that uv;
- `mistral-vibe==<version>` from PyPI with `--require-hashes`, from a requirements file generated here from Vibe's
  own `uv.lock` at the pinned tag (every dependency pinned and hashed), plus the hashes of Mistral's published
  wheels for `mistral-vibe` itself.

Sources (all official, all fetched at generation time and written into the data with their checksums):
- the tag: `git clone --depth 1 --branch v<version>` of github.com/mistralai/mistral-vibe, commit checked against
  `--commit`; `uv export --frozen --no-dev --no-emit-project` of its lock;
- PyPI's JSON API for `mistral-vibe/<version>` (wheel names, sizes, SHA-256);
- GitHub's release API for `astral-sh/uv` `<uv version>` (asset sizes and digests), cross-checked with the release's
  own `<asset>.sha256` files (two independent statements of the same checksum must agree).
Consistency checks (generation fails otherwise): the export names exactly the packages and versions that the
published wheel's `Requires-Dist` pins; a wheel exists for every target we ship.

Security overrides ([`SECURITY_OVERRIDES`]): a dependency that Vibe's lock pins at a version with a published
advisory is replaced in the requirements file by its fixed release (version and hashes from PyPI's JSON API), until
a Vibe tag locks the fixed version itself. Because `mistral-vibe`'s own metadata pins every dependency exactly
(`Requires-Dist: x==v`), a resolving install would refuse the replacement; the installer therefore runs uv with
`--no-deps`: this file is the complete install set (the check above proves it names every package the wheel
requires), so nothing is resolved and nothing outside it can be installed. Every package keeps `--require-hashes`.

Usage: python3 -I generate_pin.py --vibe 3.1.5 --commit <sha> --uv 0.12.24 --python 3.14.8 --out <crate>/pin [--work <scratch>]
For a dependency-preserving or removal-only bump, --reuse-pin <previous pin dir> uses only PyPI:
the previous requirements hash is checked, every retained dependency (including its marker) must match both
published releases exactly, and the already-reviewed uv assets and security override blocks are reused.
New security overrides are fetched and applied after that check. Existing overrides must still match exactly.
For changed exact pins, --published-pin <previous pin dir> uses the published Requires-Dist set and
non-yanked wheel hashes for new/changed dependencies. The previous pin supplies uv and unchanged
dependency blocks. Before adoption, resolve the complete set with the security overrides and check
binary installation on the shipping targets. Review the supplied source commit against PyPI provenance
before using either PyPI-only mode.
Needs: git, uv, network (only PyPI with --reuse-pin). Writes `vibe-install.json` and `vibe.requirements.txt` into --out.
Called by: maintainers when bumping Vibe (with tools/public/codegen/vibe.pin, regenerated types, bench, gate).
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import subprocess
import sys
import tempfile
import tomllib
import urllib.request
from pathlib import Path

VIBE_REPO = "https://github.com/mistralai/mistral-vibe.git"
OVERRIDE_HEADER = "# Security overrides (generate_pin.py SECURITY_OVERRIDES): "
# Targets Vibe Work ships, as (Rust target triple, uv asset suffix, wheel platform tag).
TARGETS = {
    "x86_64-unknown-linux-gnu": ("x86_64-unknown-linux-gnu.tar.gz", "manylinux_2_28_x86_64"),
    "aarch64-apple-darwin": ("aarch64-apple-darwin.tar.gz", "macosx_11_0_arm64"),
    "x86_64-pc-windows-msvc": ("x86_64-pc-windows-msvc.zip", "win_amd64"),
}

# Published wheel inventory includes architectures beyond the app's shipping targets.
WHEEL_PLATFORMS = {target: platform for target, (_asset, platform) in TARGETS.items()} | {
    "x86_64-apple-darwin": "macosx_11_0_x86_64",
    "aarch64-unknown-linux-gnu": "manylinux_2_28_aarch64",
}

# Security overrides: package -> (fixed version, the advisories it fixes). Generation fails when an entry is stale
# (the tag's lock already has that version or a later one) or names a package the lock does not have: remove it then.
# The fixed release must be a pure-Python wheel (`py3-none-any`, not yanked), so one file serves every target.
# The OpenTelemetry packages pin each other exactly (sdk==api, proto-http==proto-common==proto, ...), so the
# advisory in opentelemetry-api moves the whole set Vibe locks to the matching fixed release.
SECURITY_OVERRIDES = {
    "filelock": ("4.3.3", "published filelock security advisories fixed in 4.3.0"),
    "opentelemetry-api": ("1.45.2", "GHSA-mf5v-w3w3-f6cg"),
    "opentelemetry-exporter-http-transport": ("0.66b2", "with opentelemetry-api, GHSA-mf5v-w3w3-f6cg"),
    "opentelemetry-exporter-otlp-common": ("0.66b2", "with opentelemetry-api, GHSA-mf5v-w3w3-f6cg"),
    "opentelemetry-exporter-otlp-proto-common": ("1.45.2", "with opentelemetry-api, GHSA-mf5v-w3w3-f6cg"),
    "opentelemetry-exporter-otlp-proto-http": ("1.45.2", "with opentelemetry-api, GHSA-mf5v-w3w3-f6cg"),
    "opentelemetry-proto": ("1.45.2", "with opentelemetry-api, GHSA-mf5v-w3w3-f6cg"),
    "opentelemetry-sdk": ("1.45.2", "with opentelemetry-api, GHSA-mf5v-w3w3-f6cg"),
    "opentelemetry-semantic-conventions": ("0.66b2", "with opentelemetry-api, GHSA-mf5v-w3w3-f6cg"),
}


# A pre-release sorts below its release: a < b < rc < final (PEP 440 order for this subset).
PRE_RELEASE = {"a": 0, "b": 1, "rc": 2}


def version_key(version: str) -> tuple[tuple[int, ...], tuple[int, int]]:
    """(release, phase) for plain dotted releases and their `aN`/`bN`/`rcN` pre-releases; anything else (dev, post,
    local) fails closed. The release stays its own tuple so releases of different lengths compare as before."""
    match = re.fullmatch(r"(\d+(?:\.\d+)*)(?:(a|b|rc)(\d+))?", version)
    if not match:
        raise SystemExit(f"review version {version!r}: only dotted releases and a/b/rc pre-releases are compared")
    release = tuple(map(int, match.group(1).split(".")))
    phase = (PRE_RELEASE[match.group(2)], int(match.group(3))) if match.group(2) else (len(PRE_RELEASE), 0)
    return release, phase


def apply_overrides(export: str, overrides: dict, pypi_files: dict) -> str:
    """Replaces each overridden package's version and hashes in the export (markers and `# via` lines stay)."""
    for name, (version, advisories) in overrides.items():
        if not advisories:
            raise SystemExit(f"security override {name}: name the advisories it fixes")
        block = re.compile(rf"^({re.escape(name)})==([^\s;]+)((?: ;[^\\\n]*)?) \\\n((?:    --hash=sha256:[0-9a-f]{{64}}(?: \\)?\n)+)",
                           re.M)
        found = list(block.finditer(export))
        if len(found) != 1:
            raise SystemExit(f"security override {name}: the lock has {len(found)} entries for it (remove the override?)")
        locked = found[0].group(2)
        if version_key(locked) >= version_key(version):
            raise SystemExit(f"security override {name}: the lock has {locked}, not older than {version}: remove it")
        files = [f for f in pypi_files[name] if not f.get("yanked")]
        if not any(f["packagetype"] == "bdist_wheel" and f["filename"].endswith("-py3-none-any.whl") for f in files):
            raise SystemExit(f"security override {name} {version}: no pure-Python wheel on PyPI (review it by hand)")
        hashes = " \\\n".join(f"    --hash=sha256:{f['digests']['sha256']}"
                              for f in sorted(files, key=lambda f: f["filename"]))
        start, end = found[0].span()
        export = f"{export[:start]}{name}=={version}{found[0].group(3)} \\\n{hashes}\n{export[end:]}"
    return export


def check_python(python: str, required: str, lock_required: str) -> None:
    """Require an exact patch and matching published/locked Python floors; unknown specifiers fail closed."""
    if not re.fullmatch(r"3\.\d+\.\d+", python):
        raise SystemExit("--python must pin an exact CPython patch, such as 3.14.8")
    floor = re.fullmatch(r">=(\d+)\.(\d+)(?:\.(\d+))?", required)
    if not floor or lock_required != required:
        raise SystemExit(f"review Python constraints: wheel {required!r}, lock {lock_required!r}")
    minimum = tuple(int(v or 0) for v in floor.groups())
    if tuple(map(int, python.split("."))) < minimum:
        raise SystemExit(f"Python {python} does not satisfy {required}")


def fetch(url: str) -> bytes:
    request = urllib.request.Request(url, headers={"User-Agent": "vibe-work-pin-generator"})
    with urllib.request.urlopen(request, timeout=60) as response:
        return response.read()


def norm(name: str) -> str:
    return re.sub(r"[-_.]+", "-", name).lower()


def exported(tag_dir: Path) -> str:
    result = subprocess.run(["uv", "export", "--frozen", "--no-dev", "--no-emit-project", "--format",
                             "requirements-txt", "--no-header"], cwd=tag_dir, check=True, capture_output=True, text=True)
    return result.stdout


def check_consistency(export: str, requires_dist: list[str]) -> None:
    pinned = {}
    for item in requires_dist:
        match = re.match(r"([A-Za-z0-9_.\-]+)(?:\[[^\]]*\])?\s*==\s*([^\s;]+)", item)
        if match:
            pinned[norm(match.group(1))] = match.group(2)
        elif "extra ==" not in item:
            raise SystemExit(f"the wheel has an unpinned requirement outside an extra: {item}")
    locked = {norm(m.group(1)): m.group(2) for m in re.finditer(r"^([a-z0-9_.\-]+)==([^\s;]+)", export, re.M)}
    if pinned != locked:
        raise SystemExit(f"lock export and wheel Requires-Dist differ: only wheel {sorted(set(pinned) - set(locked))}, "
                         f"only lock {sorted(set(locked) - set(pinned))}, "
                         f"versions {[k for k in pinned.keys() & locked.keys() if pinned[k] != locked[k]]}")


def reused_export(previous: str, old_requires: list[str], new_requires: list[str],
                  overrides: dict | None = None) -> str:
    """Reuse reviewed hashes only when the published exact pins and markers have not changed."""
    def required(items):
        return {norm(item.split("==", 1)[0]): item for item in items if "extra ==" not in item}

    old, new = required(old_requires), required(new_requires)
    if any(old.get(name) != item for name, item in new.items()):
        raise SystemExit("dependencies changed or were added: regenerate from the tag's lock")
    blocks = re.split(r"(?=^[a-z0-9_.-]+==)", previous, flags=re.M)
    export = "".join(block for block in blocks if norm(block.split("==", 1)[0]) in new)
    # The reviewed file can carry security overrides beyond the upstream lock. Check every
    # retained block against the old published pin before accepting its hashes unchanged.
    validation = export
    for name, (version, _advisories) in (overrides or {}).items():
        old_pin = old.get(norm(name))
        match = re.match(r"[A-Za-z0-9_.\-]+==([^\s;]+)", old_pin or "")
        if not match or name not in new:
            raise SystemExit(f"security override {name}: dependency absent from both releases")
        pattern = rf"(?m)^{re.escape(name)}==([^\s;]+)"
        found = list(re.finditer(pattern, validation))
        if len(found) != 1 or found[0].group(1) != version:
            raise SystemExit(f"security override {name}: previous reviewed version differs")
        validation = re.sub(pattern, f"{name}=={match.group(1)}", validation, count=1)
    check_consistency(validation, new_requires)
    return export


def check_reuse(previous: str, pinned_uv: str, uv: str, overrides: dict) -> dict:
    """Validate the previous override header and return the new overrides to apply."""
    if pinned_uv != uv:
        raise SystemExit("reuse requires unchanged uv")
    lines = previous.splitlines()
    if len(lines) <= 2 or not lines[2].startswith(OVERRIDE_HEADER) or not lines[2].endswith("."):
        raise SystemExit("reuse requires a previous pin with reviewed security overrides")
    stated = lines[2][len(OVERRIDE_HEADER):-1]
    prior = [] if stated == "none" else stated.split("; ")
    records = {name: f"{name} {version} ({advisories})" for name, (version, advisories) in overrides.items()}
    if prior != [record for record in records.values() if record in prior]:
        raise SystemExit("reuse requires the exact reviewed security overrides for the previous pin")
    return {name: overrides[name] for name, record in records.items() if record not in prior}


def wheel_requirement(name: str, version: str, marker: str) -> str:
    """Generate a changed package block from its version-specific PyPI wheel inventory."""
    files = json.loads(fetch(f"https://pypi.org/pypi/{name}/{version}/json"))["urls"]
    hashes = sorted({item["digests"]["sha256"] for item in files
                     if item["packagetype"] == "bdist_wheel" and not item.get("yanked")})
    if not hashes or not all(re.fullmatch(r"[a-f0-9]{64}", digest) for digest in hashes):
        raise SystemExit(f"{name} {version}: requires valid non-yanked PyPI wheel hashes")
    requirement = f"{name}=={version}" + (f" ; {marker}" if marker else "")
    return " \\\n".join([requirement, *(f"    --hash=sha256:{digest}" for digest in hashes)]) + "\n"


def published_export(previous: str, old_requires: list[str], new_requires: list[str], overrides: dict) -> str:
    """Reuse unchanged reviewed blocks and obtain new exact pins from PyPI, preserving markers."""
    old = set(old_requires)
    unchanged = [item for item in new_requires if item in old]
    retained = reused_export(previous, old_requires, unchanged, overrides)
    blocks = [block for block in re.split(r"(?=^[a-z0-9_.-]+==)", retained, flags=re.M) if block]
    names = {norm(block.split("==", 1)[0]) for block in blocks}
    for item in new_requires:
        if item in old:
            continue
        requirement, _, marker = item.partition(";")
        match = re.fullmatch(r"([a-zA-Z0-9_.-]+)==([a-zA-Z0-9_.+-]+)", requirement.strip())
        if not match:
            raise SystemExit(f"review unexpected published requirement: {item}")
        name, version = match.groups()
        name = norm(name)
        if name in names:
            raise SystemExit(f"review duplicate published requirement: {name}")
        blocks.append(wheel_requirement(name, version, marker.strip()))
        names.add(name)
    return "".join(sorted(blocks, key=lambda block: block.split("==", 1)[0]))


def reuse_pin(directory: Path, pypi: dict, uv: str, python: str, *, published: bool = False) -> tuple[str, dict, dict]:
    """Validate the old requirements file and compare both releases' PyPI metadata."""
    pin = json.loads((directory / "vibe-install.json").read_text())
    previous = (directory / pin["vibe"]["requirements"]).read_bytes()
    if hashlib.sha256(previous).hexdigest() != pin["vibe"]["requirementsSha256"]:
        raise SystemExit("previous requirements checksum differs from its pin")
    additions = check_reuse(previous.decode(), pin["uv"]["version"], uv, SECURITY_OVERRIDES)
    reviewed = {name: override for name, override in SECURITY_OVERRIDES.items() if name not in additions}
    old = json.loads(fetch(f"https://pypi.org/pypi/mistral-vibe/{pin['vibe']['version']}/json"))
    check_python(python, pypi["info"]["requires_python"], old["info"]["requires_python"])
    export = published_export if published else reused_export
    return (export(previous.decode(), old["info"]["requires_dist"],
                   pypi["info"]["requires_dist"], reviewed),
            pin["uv"], additions)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--vibe", required=True)
    parser.add_argument("--commit", required=True)
    parser.add_argument("--uv", required=True)
    parser.add_argument("--python", required=True)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--work", type=Path)
    reuse = parser.add_mutually_exclusive_group()
    reuse.add_argument("--reuse-pin", type=Path)
    reuse.add_argument("--published-pin", type=Path)
    args = parser.parse_args()
    pypi = json.loads(fetch(f"https://pypi.org/pypi/mistral-vibe/{args.vibe}/json"))
    reused_uv = None
    additions = SECURITY_OVERRIDES
    previous = args.reuse_pin or args.published_pin
    if previous:
        export, reused_uv, additions = reuse_pin(previous, pypi, args.uv, args.python,
                                                published=args.published_pin is not None)
    else:
        work = args.work or Path(tempfile.mkdtemp(prefix="vibe-pin-"))
        tag_dir = work / f"mistral-vibe-{args.vibe}"
        if not tag_dir.exists():
            subprocess.run(["git", "-c", "core.autocrlf=false", "clone", "-q", "--depth", "1", "--branch", f"v{args.vibe}",
                            VIBE_REPO, str(tag_dir)], check=True)
        head = subprocess.run(["git", "-C", str(tag_dir), "rev-parse", "HEAD"], check=True, capture_output=True,
                              text=True).stdout.strip()
        if head != args.commit:
            raise SystemExit(f"tag v{args.vibe} is {head}, expected {args.commit}")

        lock = tomllib.loads((tag_dir / "uv.lock").read_text(encoding="utf-8"))
        check_python(args.python, pypi["info"]["requires_python"], lock["requires-python"])
        uv_version = subprocess.check_output(["uv", "--version"], text=True).split()[1]
        if uv_version != args.uv:
            raise SystemExit(f"run the generator with uv {args.uv}, found {uv_version}")
        export = exported(tag_dir)
        check_consistency(export, pypi["info"]["requires_dist"] or [])
    if additions:
        pypi_files = {name: json.loads(fetch(f"https://pypi.org/pypi/{name}/{version}/json"))["urls"]
                      for name, (version, _advisories) in additions.items()}
        export = apply_overrides(export, additions, pypi_files)
    overridden = "; ".join(f"{name} {version} ({advisories})" for name, (version, advisories) in SECURITY_OVERRIDES.items())
    wheels = {}
    for target, platform_tag in WHEEL_PLATFORMS.items():
        found = [u for u in pypi["urls"] if u["packagetype"] == "bdist_wheel" and u["filename"].endswith(f"{platform_tag}.whl")]
        if len(found) != 1:
            raise SystemExit(f"expected one mistral-vibe wheel for {platform_tag}, found {len(found)}")
        wheels[target] = {"filename": found[0]["filename"], "bytes": found[0]["size"],
                          "sha256": found[0]["digests"]["sha256"], "url": found[0]["url"]}
    hashes = " \\\n".join(f"    --hash=sha256:{w['sha256']}" for w in sorted(wheels.values(), key=lambda w: w["filename"]))
    if args.published_pin:
        origin = "published exact requirements, with previously reviewed hashes for unchanged dependencies"
    elif args.reuse_pin:
        origin = "previous reviewed lock export, checked against both published releases"
    else:
        origin = "`uv export --frozen --no-dev --no-emit-project` of the tag's uv.lock"
    requirements = (f"# Generated by tools/public/vibe-install/generate_pin.py: mistral-vibe {args.vibe} (tag v{args.vibe},"
                    f" commit {args.commit}).\n# Dependencies: {origin}; mistral-vibe: Mistral's published wheels on PyPI.\n"
                    f"{OVERRIDE_HEADER}{overridden or 'none'}.\n# Installed with --require-hashes --only-binary :all:"
                    f" --no-deps (this file is the complete set). Do not edit by hand.\nmistral-vibe=={args.vibe} \\\n{hashes}\n{export}")

    if reused_uv:
        uv_assets = reused_uv["assets"]
    else:
        release = json.loads(fetch(f"https://api.github.com/repos/astral-sh/uv/releases/tags/{args.uv}"))
        by_name = {a["name"]: a for a in release["assets"]}
        uv_assets = {}
        for target, (suffix, _tag) in TARGETS.items():
            name = f"uv-{suffix}"
            asset, sums = by_name.get(name), by_name.get(f"{name}.sha256")
            if not asset or not sums:
                raise SystemExit(f"uv {args.uv} has no {name} (+ .sha256)")
            stated = fetch(sums["browser_download_url"]).decode().split()[0].lower()
            digest = (asset.get("digest") or "").removeprefix("sha256:").lower()
            if not re.fullmatch(r"[0-9a-f]{64}", stated) or stated != digest:
                raise SystemExit(f"{name}: the .sha256 file ({stated}) and the release digest ({digest}) disagree")
            uv_assets[target] = {"url": asset["browser_download_url"], "bytes": asset["size"], "sha256": stated,
                                 "archive": "zip" if name.endswith(".zip") else "tar.gz"}

    req_name = "vibe.requirements.txt"  # fixed name: the crate embeds it with include_str!
    data = {
        "_comment": "Generated by tools/public/vibe-install/generate_pin.py. Read by crates/vw-vibe-install (embedded). "
                    "Bumping Vibe = regenerate this with the new tag, plus tools/public/codegen/vibe.pin, types, bench, gate.",
        "vibe": {"version": args.vibe, "tag": f"v{args.vibe}", "commit": args.commit, "python": args.python,
                 "pypiPage": f"https://pypi.org/project/mistral-vibe/{args.vibe}/",
                 "docs": "https://github.com/mistralai/mistral-vibe#readme", "license": "Apache-2.0",
                 "requirements": req_name, "requirementsSha256": hashlib.sha256(requirements.encode()).hexdigest(),
                 "packages": len(re.findall(r"^[a-z0-9_.\-]+==", export, re.M)) + 1, "wheels": wheels},
        "uv": {"version": args.uv, "releasePage": f"https://github.com/astral-sh/uv/releases/tag/{args.uv}",
               "assets": uv_assets},
    }
    args.out.mkdir(parents=True, exist_ok=True)
    (args.out / req_name).write_text(requirements, encoding="utf-8", newline="\n")
    (args.out / "vibe-install.json").write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8", newline="\n")
    print(json.dumps({"vibe": args.vibe, "uv": args.uv, "packages": data["vibe"]["packages"],
                      "requirementsSha256": data["vibe"]["requirementsSha256"]}))
    return 0


if __name__ == "__main__":
    sys.exit(main())
