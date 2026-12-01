#!/usr/bin/env python3
"""Trunk post_build hook: populates sw.js with the hashed app-shell assets and cache version."""

import hashlib
import json
import os
import sys
from pathlib import Path


def main() -> int:
    viewer_dir = Path(__file__).resolve().parent
    staging = Path(os.environ.get("TRUNK_STAGING_DIR") or (viewer_dir / "dist"))
    if not staging.is_dir():
        print(f"build-sw.py: staging directory not found: {staging}", file=sys.stderr)
        return 1

    index_file = staging / "index.html"
    if not index_file.is_file():
        print(f"build-sw.py: missing {index_file}", file=sys.stderr)
        return 1

    js_files = sorted(p.name for p in staging.glob("jpfe-viewer-*.js") if p.is_file())
    wasm_files = sorted(p.name for p in staging.glob("jpfe-viewer-*_bg.wasm") if p.is_file())
    if not js_files or not wasm_files:
        print(
            f"build-sw.py: missing hashed jpfe-viewer JS/WASM assets in {staging} "
            f"(js={js_files}, wasm={wasm_files})",
            file=sys.stderr,
        )
        return 1

    precache_rel = [
        "index.html",
        *js_files,
        *wasm_files,
    ]
    for optional in [
        "assets/NotoSansJP-Regular.otf",
        "manifest.json",
        "apple-touch-icon.png",
        "icon-192.png",
        "icon-512.png",
    ]:
        if (staging / optional).is_file():
            precache_rel.append(optional)

    sw_template_path = viewer_dir / "sw.js"
    sw_template = sw_template_path.read_text(encoding="utf-8")
    if "__CACHE_NAME__" not in sw_template or "__PRECACHE_URLS__" not in sw_template:
        print("build-sw.py: sw.js template is missing required placeholders", file=sys.stderr)
        return 1

    hasher = hashlib.sha256()
    hasher.update(sw_template.encode("utf-8"))
    for rel in precache_rel:
        hasher.update(rel.encode("utf-8"))
        hasher.update((staging / rel).read_bytes())

    cache_name = f"jpfe-{hasher.hexdigest()[:16]}"
    precache_urls = [f"./{rel}" for rel in precache_rel]

    rendered = (
        sw_template
        .replace("__CACHE_NAME__", cache_name)
        .replace("__PRECACHE_URLS__", json.dumps(precache_urls))
    )
    (staging / "sw.js").write_text(rendered, encoding="utf-8")
    print(f"build-sw.py: wrote {staging / 'sw.js'} ({cache_name}, {len(precache_urls)} precached files)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
