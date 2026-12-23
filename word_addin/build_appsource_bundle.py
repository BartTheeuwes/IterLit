#!/usr/bin/env python3
"""
Build & Pre-flight Validate the Microsoft AppSource Bundle for IterLit Cite.

This script NEVER modifies your local development `word_addin/manifest.xml` (localhost:8443).
Instead, it outputs a clean, self-contained production bundle under `word_addin/dist/`:

  word_addin/dist/
    manifest.production.xml   <- Ready to upload to Microsoft Partner Center,
                                 Microsoft 365 Admin Center, or Word Online ("Upload My Add-in")
    site/                     <- Static HTTPS files ready for GitHub Pages, Cloudflare Pages,
      index.html                 Netlify, Vercel, or any HTTPS static host
      taskpane.html
      taskpane.js
      taskpane.css
      support.html
      privacy.html
      manifest.production.xml <- Direct manifest download link served by GitHub Pages
      assets/icon-*.png

Usage:
  python word_addin/build_appsource_bundle.py --base-url https://cite.yourdomain.com
  python word_addin/build_appsource_bundle.py --base-url https://YOURNAME.github.io/IterLit --version 1.0.0.0
"""

from __future__ import annotations

import argparse
from pathlib import Path
import re
import shutil
import sys
from urllib.parse import urlparse
import xml.etree.ElementTree as ET

WORD_ADDIN_DIR = Path(__file__).resolve().parent
TEMPLATE_PATH = WORD_ADDIN_DIR / "manifest.appsource.template.xml"

SITE_FILES = [
    "index.html",
    "taskpane.html",
    "taskpane.js",
    "taskpane.css",
    "support.html",
    "privacy.html",
]

REQUIRED_ICONS: dict[str, tuple[int, int]] = {
    "icon-16.png": (16, 16),
    "icon-32.png": (32, 32),
    "icon-64.png": (64, 64),
    "icon-80.png": (80, 80),
    "icon-128.png": (128, 128),
    "icon-300.png": (300, 300),
}


def validate_base_url(raw_url: str) -> tuple[str, str]:
    url = raw_url.strip().rstrip("/")
    parsed = urlparse(url)
    if parsed.scheme != "https":
        raise ValueError(f"--base-url must use https:// (got: {raw_url!r})")
    if not parsed.netloc:
        raise ValueError(f"--base-url is missing a hostname (got: {raw_url!r})")
    host_low = (parsed.hostname or "").lower()
    if host_low in {"localhost", "127.0.0.1", "::1"} or host_low.endswith(".local"):
        raise ValueError(
            "Microsoft AppSource strictly forbids localhost / loopback URLs. "
            "Use a real public HTTPS domain (e.g. https://cite.yourdomain.com or https://<user>.github.io/<repo>)."
        )
    origin = f"{parsed.scheme}://{parsed.netloc}"
    return url, origin


def build_bundle(base_url: str, out_dir: Path, version: str | None = None) -> tuple[Path, Path]:
    clean_base, origin = validate_base_url(base_url)

    if not TEMPLATE_PATH.is_file():
        raise FileNotFoundError(f"Template manifest not found: {TEMPLATE_PATH}")

    site_dir = out_dir / "site"
    assets_dst = site_dir / "assets"
    if out_dir.exists():
        shutil.rmtree(out_dir)
    assets_dst.mkdir(parents=True, exist_ok=True)

    # Copy static web files
    for fname in SITE_FILES:
        src = WORD_ADDIN_DIR / fname
        if not src.is_file():
            raise FileNotFoundError(f"Missing required web file: {src}")
        shutil.copy2(src, site_dir / fname)

    # Copy icons
    assets_src = WORD_ADDIN_DIR / "assets"
    for icon_name in REQUIRED_ICONS:
        src = assets_src / icon_name
        if not src.is_file():
            raise FileNotFoundError(f"Missing required icon asset: {src}")
        shutil.copy2(src, assets_dst / icon_name)

    # Render production manifest
    xml_text = TEMPLATE_PATH.read_text(encoding="utf-8")
    xml_text = xml_text.replace("{{BASE_URL}}", clean_base)
    xml_text = xml_text.replace("{{BASE_ORIGIN}}", origin)
    if version:
        if not re.match(r"^\d+\.\d+\.\d+\.\d+$", version):
            raise ValueError(f"--version must be 4-part numeric (e.g. 1.0.0.0), got: {version!r}")
        xml_text = re.sub(
            r"<Version>[^<]+</Version>",
            f"<Version>{version}</Version>",
            xml_text,
            count=1,
        )

    manifest_out = out_dir / "manifest.production.xml"
    manifest_out.write_text(xml_text, encoding="utf-8")
    shutil.copy2(manifest_out, site_dir / "manifest.production.xml")
    return manifest_out, site_dir


def run_preflight_checks(manifest_path: Path, site_dir: Path, base_url: str) -> list[str]:
    """Run local AppSource certification pre-flight checks. Returns list of errors (empty = pass)."""
    errors: list[str] = []
    text = manifest_path.read_text(encoding="utf-8")

    # 1. No unresolved placeholders or localhost/http URLs
    if "{{" in text or "}}" in text:
        errors.append("Manifest still contains unresolved template placeholders ({{...}}).")
    if re.search(r"https?://(?:localhost|127\.0\.0\.1|\[::1\])", text, re.I):
        errors.append("Manifest references localhost/127.0.0.1 (forbidden by Microsoft AppSource).")
    # Check non-namespace http:// URLs in DefaultValue or AppDomain
    for m in re.finditer(r'DefaultValue="(http://[^"]+)"', text, re.I):
        errors.append(f"Insecure http:// URL in manifest: {m.group(1)}")

    # 2. Well-formed XML + string length limits
    try:
        root = ET.fromstring(text)
    except ET.ParseError as exc:
        errors.append(f"XML parse error: {exc}")
        return errors

    ns = {
        "o": "http://schemas.microsoft.com/office/appforoffice/1.1",
        "bt": "http://schemas.microsoft.com/office/officeappbasictypes/1.0",
    }

    prov = root.find("o:ProviderName", ns)
    if prov is None or (prov.text or "").strip() != "IterLit":
        errors.append(
            f"ProviderName must be 'IterLit' (got: {(prov.text if prov is not None else None)!r})."
        )

    disp = root.find("o:DisplayName", ns)
    if disp is not None:
        val = disp.attrib.get("DefaultValue", "")
        if not val or len(val) > 32:
            errors.append(f"DisplayName must be 1..32 chars (got {len(val)}: {val!r}).")
        elif "IterLit Cite" not in val:
            errors.append(f"DisplayName must contain 'IterLit Cite' (got: {val!r}).")
    else:
        errors.append("Missing <DisplayName> element.")

    if re.search(r"litreader", text, re.I):
        errors.append("Production manifest still contains legacy 'LitReader' branding.")

    if not (site_dir / "manifest.production.xml").is_file():
        errors.append("Missing site/manifest.production.xml copy for direct GitHub Pages download.")

    desc = root.find("o:Description", ns)
    if desc is not None:
        val = desc.attrib.get("DefaultValue", "")
        if not val or len(val) > 250:
            errors.append(f"Description must be 1..250 chars (got {len(val)}).")

    supp = root.find("o:SupportUrl", ns)
    if supp is None or not supp.attrib.get("DefaultValue", "").startswith("https://"):
        errors.append("Missing valid HTTPS <SupportUrl>.")
    elif supp.attrib.get("DefaultValue", "").endswith("taskpane.html"):
        errors.append("<SupportUrl> must point to a dedicated support page, not taskpane.html.")

    # 3. Verify every hosted URL under base_url maps to an existing file in site_dir
    clean_base = base_url.strip().rstrip("/")
    referenced_urls = re.findall(r'DefaultValue="(https://[^"]+)"', text)
    for url in referenced_urls:
        if url.startswith(clean_base + "/"):
            rel = url[len(clean_base) + 1 :].split("?", 1)[0]
            if not (site_dir / rel).is_file():
                errors.append(f"Manifest URL points to missing file in bundle: {rel} ({url})")

    # 4. Verify icon pixel dimensions with Pillow (if available)
    try:
        from PIL import Image

        for icon_name, expected_sz in REQUIRED_ICONS.items():
            icon_file = site_dir / "assets" / icon_name
            if not icon_file.is_file():
                errors.append(f"Missing icon file: {icon_file}")
                continue
            with Image.open(icon_file) as im:
                if im.size != expected_sz:
                    errors.append(
                        f"{icon_name} has size {im.size}, expected {expected_sz}."
                    )
    except ImportError:
        pass

    return errors


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Build and validate the Microsoft AppSource static site + manifest bundle."
    )
    parser.add_argument(
        "--base-url",
        required=True,
        help="Public HTTPS URL where `site/` will be hosted (e.g. https://cite.yourdomain.com)",
    )
    parser.add_argument(
        "--out",
        default=str(WORD_ADDIN_DIR / "dist"),
        help="Output directory (default: word_addin/dist)",
    )
    parser.add_argument(
        "--version",
        default=None,
        help="Optional 4-part manifest version override (e.g. 1.0.0.0)",
    )
    args = parser.parse_args()

    out_dir = Path(args.out).resolve()
    manifest_out, site_dir = build_bundle(args.base_url, out_dir, version=args.version)
    errors = run_preflight_checks(manifest_out, site_dir, args.base_url)

    if errors:
        print("[FAIL] AppSource pre-flight validation failed:", file=sys.stderr)
        for e in errors:
            print(f"  - {e}", file=sys.stderr)
        return 1

    print("[OK] Built IterLit Cite AppSource bundle successfully!")
    print(f"     Static site folder : {site_dir}")
    print(f"     Production manifest: {manifest_out}")
    print(f"     Site manifest copy : {site_dir / 'manifest.production.xml'}")
    print("")
    print("Next steps:")
    print("  1. Deploy the `site/` folder to your HTTPS host (GitHub Pages, Cloudflare Pages, Vercel, etc.).")
    print("  2. Run Microsoft's official store validator:")
    print(f'       npx --yes office-addin-manifest validate -p "{manifest_out}"')
    print("  3. Test in Word Online (personal Microsoft account):")
    print("       Home -> Add-ins -> More Add-ins -> My Add-ins -> Upload My Add-in -> select manifest.production.xml")
    print("  4. When ready to publish globally, submit manifest.production.xml to Microsoft Partner Center.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
