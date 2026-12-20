#!/usr/bin/env python3
"""Assemble F/public from verified showcase/site + F/final (whitelist only).

Sources (both required, fail-closed):
  site   <tree>/showcase/site     web assets, subdirectories allowed
                                  (e.g. media/clip.mp4, assets/*.js)
  final  /var/tmp/lw-film/final   finished deliverables, top level only
                                  (*.zip *.pptx *.pdf *.mp4 *.webm *.vtt *.jpg *.png),
                                  assembled to media/<file> (the site references
                                  media/story.mp4 etc., never top-level media)
Output:
  /var/tmp/lw-film/public/        assembled static root
  /var/tmp/lw-film/public.manifest.json   sibling of the output dir (not served)

Aborts before writing anything on: missing inputs, any symlink in a
source or the output, forbidden names (feedback records, secrets/keys,
dotfiles, *.md, *.log), unknown extensions, MIME magic mismatch
(mp4 without a moov box counts), HTML/CSS local references that do not
resolve inside the assembled set, paths present in both sources, or
unexpected files already sitting in the output.

Idempotent: reruns copy only sha256-changed files, prune stale
whitelisted files from a previous run, and rewrite a byte-stable
manifest (sorted, no timestamps). `--check` performs every validation
and prints the plan without writing or deleting anything.
Private or feedback material is rejected on sight, never copied.
"""

import argparse
import hashlib
import json
import os
import posixpath
import re
import shutil
import sys
from pathlib import Path

MIME = {
    '.html': 'text/html', '.css': 'text/css', '.js': 'text/javascript',
    '.mjs': 'text/javascript', '.json': 'application/json',
    '.txt': 'text/plain', '.ico': 'image/x-icon', '.png': 'image/png',
    '.jpg': 'image/jpeg', '.jpeg': 'image/jpeg', '.svg': 'image/svg+xml',
    '.webp': 'image/webp', '.gif': 'image/gif', '.avif': 'image/avif',
    '.woff': 'font/woff', '.woff2': 'font/woff2', '.ttf': 'font/ttf',
    '.otf': 'font/otf', '.mp4': 'video/mp4', '.webm': 'video/webm',
    '.vtt': 'text/vtt',
    '.pptx': 'application/vnd.openxmlformats-officedocument.presentationml.presentation',
    '.zip': 'application/zip', '.pdf': 'application/pdf',
}
SITE_EXTS = set(MIME)
FINAL_EXTS = {'.zip', '.pptx', '.pdf', '.mp4', '.webm', '.vtt', '.jpg', '.jpeg', '.png'}
FORBIDDEN_PARTS = ('feedback', 'secret', 'credential', '.env', 'id_rsa', 'id_ed25519')
FORBIDDEN_SUFFIXES = {'.md', '.log', '.key', '.pem', '.p12', '.pfx', '.bak',
                      '.tmp', '.part', '.swp', '.swo', '.crdownload'}
# never copied from the site tree: intermediate/temp material
FORBIDDEN_DIRS = {'tmp', 'temp', 'raw', 'draft', 'drafts', 'scratch', 'intermediate'}
REF_RE = re.compile(r'''(?:src|href)\s*=\s*(?:"([^"]+)"|'([^']+)')''')
CSS_URL_RE = re.compile(r'''url\(\s*(?:"([^"]+)"|'([^']+)'|([^)]+?))\s*\)''')


def is_forbidden(name):
    low = name.lower()
    return (any(p in low for p in FORBIDDEN_PARTS)
            or Path(low).suffix in FORBIDDEN_SUFFIXES
            or low.startswith('.') or low.endswith('~')
            or low in FORBIDDEN_DIRS)


def hash_and_scan(path, want_moov):
    """sha256 + size in one streaming pass; also reports b'moov' presence."""
    h = hashlib.sha256()
    size = 0
    tail = b''
    found = False
    with open(path, 'rb') as f:
        while True:
            chunk = f.read(1 << 20)
            if not chunk:
                break
            h.update(chunk)
            size += len(chunk)
            if want_moov:
                data = tail + chunk
                if b'moov' in data:
                    found = True
                tail = data[-3:]
    return h.hexdigest(), size, found


def check_magic(rel, path, problems):
    ext = Path(rel).suffix.lower()
    with open(path, 'rb') as f:
        head = f.read(16)
    ok = True
    if ext == '.mp4':
        ok = len(head) >= 8 and head[4:8] == b'ftyp'
    elif ext == '.webm':
        ok = head[:4] == b'\x1a\x45\xdf\xa3'
    elif ext in ('.zip', '.pptx'):
        ok = head[:4] in (b'PK\x03\x04', b'PK\x05\x06', b'PK\x07\x08')
    elif ext in ('.jpg', '.jpeg'):
        ok = head[:3] == b'\xff\xd8\xff'
    elif ext == '.png':
        ok = head[:8] == b'\x89PNG\r\n\x1a\n'
    elif ext == '.gif':
        ok = head[:6] in (b'GIF87a', b'GIF89a')
    elif ext == '.pdf':
        ok = head[:4] == b'%PDF'
    elif ext == '.vtt':
        ok = head.decode('utf-8', 'ignore').lstrip('\ufeff \t').startswith('WEBVTT')
    if not ok:
        problems.append(f'MIME magic mismatch: {rel}')
    return ok


def scan_site(root, problems):
    found = {}
    if not root.is_dir():
        problems.append(f'missing input: showcase/site ({root})')
        return found
    for dirpath, dirnames, filenames in os.walk(root, followlinks=False):
        base = Path(dirpath)
        for d in list(dirnames):
            p = base / d
            if p.is_symlink():
                problems.append(f'symlink in showcase/site: {p.relative_to(root)}')
                dirnames.remove(d)
            elif is_forbidden(d):
                problems.append(f'forbidden directory in showcase/site: {p.relative_to(root)}')
                dirnames.remove(d)
        for name in filenames:
            p = base / name
            rel = p.relative_to(root).as_posix()
            if p.is_symlink():
                problems.append(f'symlink in showcase/site: {rel}')
            elif is_forbidden(name):
                problems.append(f'forbidden file in showcase/site: {rel}')
            elif Path(name).suffix.lower() not in SITE_EXTS:
                problems.append(f'non-whitelisted extension in showcase/site: {rel}')
            else:
                found[rel] = p
    if 'index.html' not in found:
        problems.append('missing input: showcase/site/index.html')
    return found


def scan_final(root, problems):
    found = {}
    if not root.is_dir():
        problems.append(f'missing input: F/final ({root})')
        return found
    for p in sorted(root.iterdir()):
        if p.is_symlink():
            problems.append(f'symlink in F/final: {p.name}')
        elif p.is_dir():
            problems.append(f'unexpected subdirectory in F/final: {p.name} (top level only)')
        elif is_forbidden(p.name):
            problems.append(f'forbidden file in F/final: {p.name}')
        elif p.suffix.lower() not in FINAL_EXTS:
            problems.append(f'non-whitelisted extension in F/final: {p.name}')
        else:
            found[p.name] = p
    return found


def check_refs(desired, problems):
    names = set(desired)
    for rel, src in desired.items():
        ext = Path(rel).suffix.lower()
        if ext not in ('.html', '.css'):
            continue
        text = src.read_bytes().decode('utf-8', 'ignore')
        refs = [a or b for a, b in REF_RE.findall(text)] if ext == '.html' \
            else [a or b or c for a, b, c in CSS_URL_RE.findall(text)]
        base = posixpath.dirname(rel)
        for ref in refs:
            ref = ref.strip()
            if not ref or ref.startswith(('#', 'data:', 'mailto:', 'tel:',
                                           'javascript:', '//')) or '://' in ref:
                continue
            target = ref.split('#')[0].split('?')[0]
            if not target:
                continue
            resolved = posixpath.normpath(
                target.lstrip('/') if target.startswith('/')
                else posixpath.join(base, target))
            if resolved not in names:
                problems.append(f'unresolved local reference: {rel} -> {ref}')


def main():
    tree = Path(__file__).resolve().parents[2]
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument('--site', type=Path, default=tree / 'showcase' / 'site')
    ap.add_argument('--final', type=Path, default=Path('/var/tmp/lw-film/final'))
    ap.add_argument('--out', type=Path, default=Path('/var/tmp/lw-film/public'))
    ap.add_argument('--check', action='store_true', help='validate and print plan only')
    args = ap.parse_args()

    problems = []
    site = scan_site(args.site, problems)
    final = scan_final(args.final, problems)
    # F/final/<file> lands at media/<file> in the output (site refs use media/).
    final = {f'media/{name}': path for name, path in final.items()}
    for rel in sorted(set(site) & set(final)):
        problems.append(f'path in both sources: {rel}')

    desired = {}
    for label, srcs in (('site', site), ('final', final)):
        for rel, path in sorted(srcs.items()):
            ext = Path(rel).suffix.lower()
            if not check_magic(rel, path, problems):
                continue
            sha, size, has_moov = hash_and_scan(path, want_moov=ext == '.mp4')
            if ext == '.mp4' and not has_moov:
                problems.append(f'invalid mp4 (no moov box, truncated?): {rel}')
                continue
            desired[rel] = {'source': label, 'path': str(path), 'sha256': sha,
                            'size': size, 'mime': MIME[ext]}
    check_refs({rel: Path(v['path']) for rel, v in desired.items()}, problems)

    # Output-side validation: no symlinks, no unexpected files.
    prune = []
    if args.out.exists():
        if args.out.is_symlink() or not args.out.is_dir():
            problems.append(f'output is not a plain directory: {args.out}')
        else:
            for dirpath, dirnames, filenames in os.walk(args.out, followlinks=False):
                base = Path(dirpath)
                for d in dirnames:
                    if (base / d).is_symlink():
                        problems.append(f'symlink in output: {(base / d).relative_to(args.out)}')
                for name in filenames:
                    rel = (base / name).relative_to(args.out).as_posix()
                    if (base / name).is_symlink():
                        problems.append(f'symlink in output: {rel}')
                    elif rel in desired:
                        pass
                    elif Path(name).suffix.lower() in MIME or Path(name).suffix.lower() in FINAL_EXTS:
                        prune.append(rel)
                    else:
                        problems.append(f'unexpected file in output: {rel}')

    if problems:
        print('assemble: refusing to write; problems found:')
        for p in problems:
            print(f'  - {p}')
        return 2

    plan_copy = [rel for rel, info in desired.items()
                 if not (args.out / rel).is_file()
                 or hash_and_scan(args.out / rel, False)[0] != info['sha256']]
    total = sum(v['size'] for v in desired.values())
    print(f'assemble: site={len(site)} final={len(final)} desired={len(desired)} '
          f'bytes={total} {"would copy" if args.check else "copying"}={len(plan_copy)} '
          f'{"would prune" if args.check else "pruning"}={len(prune)}')
    if args.check:
        for rel in plan_copy:
            print(f'  copy {rel}')
        for rel in prune:
            print(f'  prune {rel}')
        print(f'assemble: check OK -> {args.out}')
        return 0

    args.out.mkdir(parents=True, exist_ok=True)
    for rel in prune:
        (args.out / rel).unlink()
    for rel in plan_copy:
        dst = args.out / rel
        dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(desired[rel]['path'], dst)
    # Prune now-empty directories left by stale removals.
    for dirpath, dirnames, _ in os.walk(args.out, topdown=False):
        if Path(dirpath) != args.out and not os.listdir(dirpath):
            os.rmdir(dirpath)
    manifest = args.out.parent / (args.out.name + '.manifest.json')
    manifest.write_text(json.dumps(
        {'output': str(args.out), 'files': {k: desired[k] for k in sorted(desired)}},
        indent=1, sort_keys=True) + '\n')
    print(f'assemble: OK -> {args.out} (manifest {manifest})')
    return 0


if __name__ == '__main__':
    sys.exit(main())
