#!/usr/bin/env python3
"""
Package IterLit for sharing / GitHub Releases.

Creates inside `dist/`:
  1. IterLit-Windows-x64.zip         - Portable desktop app (exe + PDFium + ONNX Runtime + assets + Word add-in + Extension)
  2. iterlit-extension-chrome.zip    - Store-ready Chrome / Edge / Brave extension ZIP
  3. iterlit-extension-firefox.zip   - Store-ready Firefox AMO extension ZIP
  4. IterLit-AI-Models.zip           - Optional local ONNX figure/OCR models (if `data/models/` exists locally)
  5. manifest.production.xml         - Optional hosted Word Add-in manifest (when `--pages-url` is provided)

Usage:
  python scripts/package_release.py
  python scripts/package_release.py --pages-url https://<username>.github.io/IterLit
"""

from __future__ import annotations

import argparse
from pathlib import Path
import shutil
import subprocess
import sys
import zipfile

ROOT = Path(__file__).resolve().parent.parent

SKIP_NAMES = {"__pycache__", "dist", ".DS_Store", "Thumbs.db"}


def add_dir_to_zip(zf: zipfile.ZipFile, src_dir: Path, arc_prefix: str) -> int:
    count = 0
    for path in sorted(src_dir.rglob("*")):
        if any(part in SKIP_NAMES for part in path.parts):
            continue
        if path.suffix.lower() in {".pyc", ".pyo", ".docx"}:
            continue
        if path.is_file():
            rel = path.relative_to(src_dir).as_posix()
            zf.write(path, arcname=f"{arc_prefix}/{rel}")
            count += 1
    return count


def package_windows_portable(out_dir: Path) -> Path:
    exe = ROOT / "target" / "release" / "iterlit.exe"
    if not exe.is_file():
        raise FileNotFoundError(
            f"Release executable not found at {exe}. Run `cargo build --release --workspace` first."
        )

    out_zip = out_dir / "IterLit-Windows-x64.zip"
    root_folder = "IterLit"
    with zipfile.ZipFile(out_zip, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=6) as zf:
        zf.write(exe, arcname=f"{root_folder}/iterlit.exe")
        for f in ("LICENSE", "README.md", "Launch IterLit.ps1"):
            fp = ROOT / f
            if fp.is_file():
                zf.write(fp, arcname=f"{root_folder}/{f}")

        # Required & optional runtime DLLs from bin/
        bin_dir = ROOT / "bin"
        for dll in ("pdfium.dll", "onnxruntime.dll", "onnxruntime_providers_shared.dll", "LICENSE"):
            dp = bin_dir / dll
            if dp.is_file():
                zf.write(dp, arcname=f"{root_folder}/bin/{dll}")
        if (bin_dir / "licenses").is_dir():
            add_dir_to_zip(zf, bin_dir / "licenses", f"{root_folder}/bin/licenses")

        # Icons, Word Add-in, Browser Extension
        for subdir in ("assets", "word_addin", "browser_extension"):
            sd = ROOT / subdir
            if sd.is_dir():
                add_dir_to_zip(zf, sd, f"{root_folder}/{subdir}")

    print(f"[OK] Portable Windows app  : {out_zip} ({out_zip.stat().st_size / (1024*1024):.1f} MB)")
    return out_zip


def package_ai_models(out_dir: Path) -> Path | None:
    models_dir = ROOT / "data" / "models"
    onnx_files = sorted(models_dir.rglob("*.onnx")) if models_dir.is_dir() else []
    if not onnx_files:
        print("[INFO] No local ONNX models in data/models/; skipping IterLit-AI-Models.zip.")
        return None

    out_zip = out_dir / "IterLit-AI-Models.zip"
    with zipfile.ZipFile(out_zip, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=6) as zf:
        for f in onnx_files:
            rel = f.relative_to(models_dir).as_posix()
            zf.write(f, arcname=f"data/models/{rel}")
    print(f"[OK] Optional AI models    : {out_zip} ({out_zip.stat().st_size / (1024*1024):.1f} MB)")
    return out_zip


def main() -> int:
    parser = argparse.ArgumentParser(description="Package IterLit desktop app, extensions, and Word add-in")
    parser.add_argument("--out-dir", default=str(ROOT / "dist"), help="Output directory")
    parser.add_argument("--skip-app", action="store_true", help="Skip desktop portable ZIP")
    parser.add_argument("--skip-models", action="store_true", help="Skip ONNX models ZIP")
    parser.add_argument("--pages-url", default="", help="Optional HTTPS base URL to also generate manifest.production.xml")
    args = parser.parse_args()

    out_dir = Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)

    # 1. Browser extensions (Chrome/Edge + Firefox)
    subprocess.run(
        [sys.executable, str(ROOT / "scripts" / "package_extension.py"), "--out-dir", str(out_dir)],
        check=True,
    )

    # 2. Portable Windows desktop bundle
    if not args.skip_app:
        package_windows_portable(out_dir)

    # 3. Optional local AI models bundle
    if not args.skip_models:
        package_ai_models(out_dir)

    # 4. Optional hosted Word Add-in manifest
    if args.pages_url.strip():
        subprocess.run(
            [
                sys.executable,
                str(ROOT / "word_addin" / "build_appsource_bundle.py"),
                "--base-url",
                args.pages_url.strip(),
            ],
            check=True,
        )
        prod_manifest = ROOT / "word_addin" / "dist" / "manifest.production.xml"
        if prod_manifest.is_file():
            shutil.copy2(prod_manifest, out_dir / "manifest.production.xml")
            print(f"[OK] Word hosted manifest  : {out_dir / 'manifest.production.xml'}")

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
