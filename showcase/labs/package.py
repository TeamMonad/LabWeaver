#!/usr/bin/env python3
"""Generate scene download zips from showcase/labs/<scene>/ directories.

Stdlib only. Each direct subdirectory of the labs root is a scene
(classroom, xv6, network, gpu, ai). Zip layout mirrors the published
packages: scene files at the zip root (recursively), top-level frame
images ``NN.png`` collected under ``frames/``, and for xv6 the vendored
source tarball from the repository (examples/xv6-lab/xv6/) added as
``xv6/xv6-source.tar.gz``. The tarball itself is never duplicated into
the showcase tree. ``notes.txt``, generated ``*.zip`` files, caches
(__pycache__, *.pyc, .DS_Store) and symlinks are skipped. Output is
deterministic: sorted members, fixed timestamps and permissions.

Examples:
  python3 -I showcase/labs/package.py
  python3 -I showcase/labs/package.py --out /var/tmp/lw-film/final
  python3 -I showcase/labs/package.py --labs-root path/to/labs --out out/
"""
import argparse
import hashlib
import re
import zipfile
from pathlib import Path

SCENES_FALLBACK = ("classroom", "xv6", "network", "gpu", "ai")
FRAME_RE = re.compile(r"^\d+\.png$")
SKIP_DIRS = {"__pycache__", ".git", "node_modules"}
FIXED_DATE = (2026, 12, 20, 0, 0, 0)


def find_xv6_tar(labs_root, explicit=None):
    if explicit:
        return Path(explicit)
    candidates = [
        labs_root.parent.parent / "examples/xv6-lab/xv6/xv6-source.tar.gz",
        Path(__file__).resolve().parent.parent.parent / "examples/xv6-lab/xv6/xv6-source.tar.gz",
        Path.cwd() / "examples/xv6-lab/xv6/xv6-source.tar.gz",
    ]
    for c in candidates:
        if c.is_file() and not c.is_symlink():
            return c
    return None


def collect_members(scene_dir, scene, labs_root, xv6_tar):
    members = {}  # arcname -> source path
    for path in sorted(scene_dir.rglob("*")):
        if path.is_symlink():
            continue
        if path.is_dir():
            if path.name in SKIP_DIRS:
                continue
            continue
        rel = path.relative_to(scene_dir)
        if any(part in SKIP_DIRS for part in rel.parts):
            continue
        if path.suffix in (".pyc", ".zip") or path.name == ".DS_Store":
            continue
        if len(rel.parts) == 1 and rel.name == "notes.txt":
            continue
        arc = rel.as_posix()
        if len(rel.parts) == 1 and FRAME_RE.match(rel.name):
            arc = "frames/" + rel.name
        members[arc] = path
    if scene == "xv6":
        if xv6_tar is None:
            raise SystemExit("xv6: vendored xv6-source.tar.gz not found; "
                             "pass --xv6-tar or run from the repository tree")
        members["xv6/xv6-source.tar.gz"] = xv6_tar
    return members


def write_zip(out_path, members):
    out_path.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(out_path, "w", zipfile.ZIP_DEFLATED) as z:
        for arc in sorted(members):
            info = zipfile.ZipInfo(arc, date_time=FIXED_DATE)
            info.compress_type = zipfile.ZIP_DEFLATED
            info.create_system = 3
            info.external_attr = 0o644 << 16
            z.writestr(info, members[arc].read_bytes())
    digest = hashlib.sha256(out_path.read_bytes()).hexdigest()[:16]
    return out_path.stat().st_size, digest


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--labs-root", default=str(Path(__file__).resolve().parent),
                    help="directory containing scene subdirectories (default: this script's directory)")
    ap.add_argument("--out", default="/var/tmp/lw-film/final",
                    help="output directory for <scene>.zip files (default: /var/tmp/lw-film/final)")
    ap.add_argument("--scene", action="append",
                    help="only package this scene (repeatable); default: all scene directories present")
    ap.add_argument("--xv6-tar", default=None,
                    help="path to vendored xv6-source.tar.gz (default: search repository tree)")
    args = ap.parse_args()

    labs_root = Path(args.labs_root)
    if not labs_root.is_dir():
        raise SystemExit(f"labs root not found: {labs_root}")
    scenes = sorted(p.name for p in labs_root.iterdir()
                    if p.is_dir() and not p.is_symlink())
    if args.scene:
        scenes = [s for s in scenes if s in args.scene]
    if not scenes:
        raise SystemExit(f"no scene directories under {labs_root}")
    xv6_tar = find_xv6_tar(labs_root, args.xv6_tar)

    for scene in scenes:
        members = collect_members(labs_root / scene, scene, labs_root, xv6_tar)
        out_path = Path(args.out) / f"{scene}.zip"
        size, digest = write_zip(out_path, members)
        print(f"{scene}: {len(members)} files, {size} bytes, sha256:{digest} -> {out_path}")


if __name__ == "__main__":
    main()
