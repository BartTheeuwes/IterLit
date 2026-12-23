#!/usr/bin/env python3
"""
Package IterLit for sharing / GitHub Releases.

Creates inside `dist/`:
  1. IterLit-Setup-x64.exe           - All-in-one Windows x64 installer (when Inno Setup ISCC.exe is available)
  2. IterLit-Windows-x64.zip         - All-in-one portable desktop app (exe + PDFium + ONNX Runtime + AI panel models + Word plugin + Extension)
  3. iterlit-extension-chrome.zip    - Store-ready Chrome / Edge / Brave extension ZIP
  4. iterlit-extension-firefox.zip   - Store-ready Firefox AMO extension ZIP
  5. IterLit-AI-Models.zip           - Standalone ONNX figure/OCR models archive (for uploading to `models-v1` release)
  6. manifest.production.xml         - Optional hosted Word Add-in manifest (when `--pages-url` is provided)

Usage:
  python scripts/package_release.py
  python scripts/package_release.py --pages-url https://barttheeuwes.github.io/IterLit
  python scripts/package_release.py --skip-app                       # build only IterLit-AI-Models.zip + extensions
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

REQUIRED_MODEL_REL_PATHS = (
    "figpanel_yolov12/v4.onnx",
    "medpmc_yolov10/model.onnx",
    "ocr/ch_PP-OCRv4_det_infer.onnx",
    "ocr/ch_PP-OCRv4_rec_infer.onnx",
)


def iter_clean_files(src_dir: Path):
    for path in sorted(src_dir.rglob("*")):
        if any(part in SKIP_NAMES for part in path.parts):
            continue
        if path.suffix.lower() in {".pyc", ".pyo", ".docx"}:
            continue
        if path.is_file():
            yield path


def copy_clean_tree(src_dir: Path, dst_dir: Path) -> int:
    count = 0
    for path in iter_clean_files(src_dir):
        rel = path.relative_to(src_dir)
        target = dst_dir / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(path, target)
        count += 1
    return count


def find_local_models() -> tuple[list[Path], list[str]]:
    models_dir = ROOT / "data" / "models"
    found: list[Path] = []
    missing: list[str] = []
    for rel in REQUIRED_MODEL_REL_PATHS:
        p = models_dir / rel
        if p.is_file() and p.stat().st_size > 0:
            found.append(p)
        else:
            missing.append(rel)
    return found, missing


def stage_windows_app(
    stage_root: Path,
    bundle_models: bool = True,
    require_models: bool = False,
) -> tuple[Path, bool]:
    exe = ROOT / "target" / "release" / "iterlit.exe"
    if not exe.is_file():
        raise FileNotFoundError(
            f"Release executable not found at {exe}. Run `cargo build --release --bin iterlit` first."
        )

    if stage_root.exists():
        shutil.rmtree(stage_root)
    stage_root.mkdir(parents=True, exist_ok=True)

    shutil.copy2(exe, stage_root / "iterlit.exe")
    for f in ("LICENSE", "README.md", "Launch IterLit.ps1"):
        fp = ROOT / f
        if fp.is_file():
            shutil.copy2(fp, stage_root / f)

    # Required & optional runtime DLLs from bin/
    bin_dir = ROOT / "bin"
    dst_bin = stage_root / "bin"
    dst_bin.mkdir(parents=True, exist_ok=True)
    for dll in ("pdfium.dll", "onnxruntime.dll", "onnxruntime_providers_shared.dll", "LICENSE"):
        dp = bin_dir / dll
        if dp.is_file():
            shutil.copy2(dp, dst_bin / dll)
    if (bin_dir / "licenses").is_dir():
        copy_clean_tree(bin_dir / "licenses", dst_bin / "licenses")

    # Icons, Word Plugin / Add-in, Browser Extension
    for subdir in ("assets", "word_addin", "browser_extension"):
        sd = ROOT / subdir
        if sd.is_dir():
            copy_clean_tree(sd, stage_root / subdir)

    # Offline AI figure-panel detection & OCR ONNX models
    models_bundled = False
    if bundle_models:
        found_models, missing_models = find_local_models()
        if found_models and not missing_models:
            models_dir = ROOT / "data" / "models"
            for mf in found_models:
                rel = mf.relative_to(models_dir)
                target = stage_root / "data" / "models" / rel
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(mf, target)
            models_bundled = True
            print(f"[OK] Bundled AI models     : {len(found_models)}/4 ONNX models included in app package")
        else:
            msg = f"Missing offline ONNX models in data/models/: {missing_models}"
            if require_models:
                raise FileNotFoundError(msg)
            print(f"[WARN] {msg} (app will auto-download on first launch)")

    return stage_root, models_bundled


def package_windows_portable(stage_root: Path, out_dir: Path) -> Path:
    out_zip = out_dir / "IterLit-Windows-x64.zip"
    root_folder = "IterLit"
    with zipfile.ZipFile(out_zip, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=6) as zf:
        for path in sorted(stage_root.rglob("*")):
            if path.is_file():
                rel = path.relative_to(stage_root).as_posix()
                zf.write(path, arcname=f"{root_folder}/{rel}")

    print(f"[OK] Portable Windows app  : {out_zip} ({out_zip.stat().st_size / (1024*1024):.1f} MB)")
    return out_zip


def find_inno_setup_compiler() -> Path | None:
    on_path = shutil.which("ISCC.exe") or shutil.which("iscc")
    if on_path:
        return Path(on_path)
    for cand in (
        Path(r"C:\Program Files (x86)\Inno Setup 6\ISCC.exe"),
        Path(r"C:\Program Files\Inno Setup 6\ISCC.exe"),
        Path(r"C:\Program Files (x86)\Inno Setup 5\ISCC.exe"),
    ):
        if cand.is_file():
            return cand
    return None


def package_windows_installer(
    stage_root: Path,
    out_dir: Path,
    version: str,
    require_installer: bool = False,
) -> Path | None:
    iss_path = ROOT / "installer" / "iterlit.iss"
    if not iss_path.is_file():
        if require_installer:
            raise FileNotFoundError(f"Inno Setup script not found: {iss_path}")
        return None

    iscc = find_inno_setup_compiler()
    if iscc is None:
        msg = "Inno Setup (ISCC.exe) not found; skipping IterLit-Setup-x64.exe (GitHub Release CI builds it automatically)."
        if require_installer:
            raise FileNotFoundError(msg)
        print(f"[INFO] {msg}")
        return None

    cmd = [
        str(iscc),
        f"/DMyAppVersion={version}",
        f"/DStageDir={stage_root.resolve()}",
        f"/DOutDir={out_dir.resolve()}",
        f"/DSourceRoot={ROOT.resolve()}",
        str(iss_path),
    ]
    subprocess.run(cmd, check=True)
    out_exe = out_dir / "IterLit-Setup-x64.exe"
    if not out_exe.is_file():
        raise FileNotFoundError(f"Inno Setup finished but {out_exe} was not created.")
    print(f"[OK] Windows Setup (.exe)  : {out_exe} ({out_exe.stat().st_size / (1024*1024):.1f} MB)")
    return out_exe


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
    print(f"[OK] Standalone AI models  : {out_zip} ({out_zip.stat().st_size / (1024*1024):.1f} MB)")
    return out_zip


def main() -> int:
    parser = argparse.ArgumentParser(description="Package IterLit desktop app, installer, extensions, and Word add-in")
    parser.add_argument("--out-dir", default=str(ROOT / "dist"), help="Output directory")
    parser.add_argument("--version", default="0.1.0", help="App version embedded in the Windows installer")
    parser.add_argument("--skip-app", action="store_true", help="Skip desktop portable ZIP and installer")
    parser.add_argument("--skip-models", action="store_true", help="Skip creating standalone IterLit-AI-Models.zip (still bundles local models into the app unless --no-bundle-models is set)")
    parser.add_argument("--no-bundle-models", action="store_true", help="Do not bundle data/models/*.onnx inside the Windows app ZIP / installer")
    parser.add_argument("--require-models", action="store_true", help="Fail if all 4 offline ONNX models are not present to bundle")
    parser.add_argument("--require-installer", action="store_true", help="Fail if Inno Setup (ISCC.exe) is unavailable")
    parser.add_argument("--pages-url", default="", help="Optional HTTPS base URL to also generate manifest.production.xml")
    args = parser.parse_args()

    out_dir = Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)

    # 1. Browser extensions (Chrome/Edge + Firefox)
    subprocess.run(
        [sys.executable, str(ROOT / "scripts" / "package_extension.py"), "--out-dir", str(out_dir)],
        check=True,
    )

    # 2. All-in-one Portable Windows desktop bundle + Windows Setup (.exe)
    if not args.skip_app:
        stage_base = out_dir / "_stage"
        stage_root = stage_base / "IterLit"
        try:
            stage_windows_app(
                stage_root,
                bundle_models=not args.no_bundle_models,
                require_models=args.require_models,
            )
            package_windows_portable(stage_root, out_dir)
            package_windows_installer(
                stage_root,
                out_dir,
                version=args.version.lstrip("v") or "0.1.0",
                require_installer=args.require_installer,
            )
        finally:
            if stage_base.exists():
                shutil.rmtree(stage_base, ignore_errors=True)

    # 3. Standalone AI models archive (for uploading once to the `models-v1` GitHub Release)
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
