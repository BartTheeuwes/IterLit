#!/usr/bin/env python3
"""
Package the IterLit Web Clipper browser extension into clean, store-ready ZIPs:
  - dist/iterlit-extension-chrome.zip   (Chrome Web Store, Edge Add-ons, Brave, Arc, Load Unpacked)
  - dist/iterlit-extension-firefox.zip  (Firefox Add-ons AMO — MV3 with gecko ID & background.scripts)

Usage:
  python scripts/package_extension.py
  python scripts/package_extension.py --out-dir dist
"""

from __future__ import annotations

import argparse
import copy
import json
from pathlib import Path
import zipfile

ROOT = Path(__file__).resolve().parent.parent
EXT_DIR = ROOT / "browser_extension"

# Exact runtime files to ship inside extension packages (no README, .DS_Store, etc.)
EXTENSION_FILES = [
    "background.js",
    "popup.html",
    "popup.css",
    "popup.js",
    "icons/icon16.png",
    "icons/icon48.png",
    "icons/icon128.png",
]


def build_zip(out_zip: Path, manifest_obj: dict) -> None:
    out_zip.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(out_zip, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as zf:
        zf.writestr(
            "manifest.json",
            json.dumps(manifest_obj, indent=2, ensure_ascii=False) + "\n",
        )
        for rel in EXTENSION_FILES:
            src = EXT_DIR / rel
            if not src.is_file():
                raise FileNotFoundError(f"Missing browser extension asset: {src}")
            zf.write(src, arcname=rel)


def main() -> int:
    parser = argparse.ArgumentParser(description="Package IterLit Web Clipper for Chrome/Edge and Firefox")
    parser.add_argument("--out-dir", default=str(ROOT / "dist"), help="Output directory for extension ZIPs")
    parser.add_argument(
        "--gecko-id",
        default="clipper@iterlit.app",
        help="Firefox AMO extension ID for browser_specific_settings.gecko.id",
    )
    args = parser.parse_args()

    out_dir = Path(args.out_dir)
    manifest_path = EXT_DIR / "manifest.json"
    base_manifest = json.loads(manifest_path.read_text(encoding="utf-8"))

    # 1. Chromium (Chrome Web Store / Microsoft Edge Add-ons / Brave / Arc / Vivaldi / Opera)
    chrome_zip = out_dir / "iterlit-extension-chrome.zip"
    build_zip(chrome_zip, base_manifest)

    # 2. Firefox (AMO — MV3 requires browser_specific_settings.gecko and background.scripts)
    ff_manifest = copy.deepcopy(base_manifest)
    ff_manifest["background"] = {"scripts": ["background.js"]}
    ff_manifest["browser_specific_settings"] = {
        "gecko": {
            "id": args.gecko_id,
            "strict_min_version": "121.0",
        }
    }
    firefox_zip = out_dir / "iterlit-extension-firefox.zip"
    build_zip(firefox_zip, ff_manifest)

    print(f"[OK] Chrome / Edge package : {chrome_zip} ({chrome_zip.stat().st_size:,} bytes)")
    print(f"[OK] Firefox AMO package   : {firefox_zip} ({firefox_zip.stat().st_size:,} bytes)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
