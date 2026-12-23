#!/usr/bin/env python3
"""
One-Click Local Setup for the IterLit Microsoft Word Add-in ("IterLit Cite").

What this script does (NO administrator rights required):
  1. Generates a local self-signed HTTPS certificate (`data/certs/localhost.crt` &
     `data/certs/localhost.key`) valid for `localhost`, `127.0.0.1`, and `::1`.
     (Microsoft Word strictly requires HTTPS for Office.js add-ins.)
  2. Trusts that certificate in your Current User Trusted Root store so Word's
     embedded browser connects to `https://localhost:8443` with zero TLS errors.
  3. Registers `word_addin/manifest.xml` with Microsoft Word:
       - Windows: HKCU\\Software\\Microsoft\\Office\\16.0\\Wef\\Developer
       - macOS:   ~/Library/Containers/com.microsoft.Word/Data/Documents/wef/
  4. Notifies any running IterLit instance (`http://127.0.0.1:8000/api/word/start-https`)
     to start the HTTPS listener immediately.

Note: You can also run this setup in one click directly inside the IterLit
desktop app under Settings -> Microsoft Word Add-in (no Python required).

Usage:
  python word_addin/setup_word_addin.py            # Full setup
  python word_addin/setup_word_addin.py --uninstall  # Unregister from Word
"""

from __future__ import annotations

import argparse
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tempfile
import urllib.request

ROOT_DIR = Path(__file__).resolve().parent.parent
WORD_ADDIN_DIR = Path(__file__).resolve().parent
DATA_DIR = Path(
    os.environ.get("ITERLIT_DATA_DIR")
    or os.environ.get("LITREADER_DATA_DIR")
    or (ROOT_DIR / "data")
)
MANIFEST_PATH = WORD_ADDIN_DIR / "manifest.xml"
MANIFEST_ID = "e7b4c2d1-9a68-4f13-b52e-84c9a1f73d06"


def _find_openssl_candidates() -> list[str]:
    out: list[str] = []
    if platform.system() == "Windows":
        # Prefer native Win64 MinGW/OpenSSL binaries over MSYS2 usr\bin\openssl.exe
        candidates = [
            Path(r"C:\Program Files\Git\mingw64\bin\openssl.exe"),
            Path(r"C:\Program Files\OpenSSL-Win64\bin\openssl.exe"),
            Path(r"C:\Program Files\Git\usr\bin\openssl.exe"),
            Path(r"C:\Program Files (x86)\Git\usr\bin\openssl.exe"),
        ]
        for c in candidates:
            if c.is_file():
                out.append(str(c))
    found = shutil.which("openssl")
    if found and found not in out:
        out.append(found)
    return out


def generate_localhost_cert(cert_dir: Path, force: bool = False) -> tuple[Path, Path]:
    cert_dir.mkdir(parents=True, exist_ok=True)
    cert_file = cert_dir / "localhost.crt"
    key_file = cert_dir / "localhost.key"

    if cert_file.is_file() and key_file.is_file() and not force:
        print(f"[OK] Reusing existing localhost HTTPS certificate: {cert_file}")
        return cert_file, key_file

    openssl_errors: list[str] = []
    for openssl in _find_openssl_candidates():
        print(f"[1/3] Generating localhost HTTPS certificate via OpenSSL ({openssl})...")
        cfg_text = "\n".join(
            [
                "[req]",
                "default_bits = 2048",
                "prompt = no",
                "default_md = sha256",
                "distinguished_name = dn",
                "x509_extensions = v3_req",
                "",
                "[dn]",
                "CN = localhost",
                "O = IterLit Local",
                "",
                "[v3_req]",
                "basicConstraints = CA:TRUE",
                "keyUsage = digitalSignature, keyEncipherment, keyCertSign",
                "extendedKeyUsage = serverAuth",
                "subjectAltName = @alt_names",
                "",
                "[alt_names]",
                "DNS.1 = localhost",
                "IP.1 = 127.0.0.1",
                "IP.2 = ::1",
                "",
            ]
        )
        with tempfile.TemporaryDirectory() as td:
            cfg_path = Path(td) / "openssl_localhost.cnf"
            cfg_path.write_text(cfg_text, encoding="utf-8")
            cmd = [
                openssl,
                "req",
                "-x509",
                "-nodes",
                "-newkey",
                "rsa:2048",
                "-days",
                "3650",
                "-keyout",
                str(key_file),
                "-out",
                str(cert_file),
                "-config",
                str(cfg_path),
                "-extensions",
                "v3_req",
            ]
            res = subprocess.run(cmd, capture_output=True, text=True)
            if res.returncode == 0 and cert_file.is_file() and key_file.is_file():
                print(f"[OK] Created certificate: {cert_file}")
                return cert_file, key_file
            openssl_errors.append(f"{openssl}: {(res.stderr or res.stdout).strip()}")

    # Fallback: Python cryptography library if installed
    try:
        from datetime import datetime, timedelta, timezone
        import ipaddress
        from cryptography import x509
        from cryptography.hazmat.primitives import hashes, serialization
        from cryptography.hazmat.primitives.asymmetric import rsa
        from cryptography.x509.oid import ExtendedKeyUsageOID, NameOID

        print("[1/3] Generating localhost HTTPS certificate via Python cryptography...")
        key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
        subject = issuer = x509.Name(
            [
                x509.NameAttribute(NameOID.COMMON_NAME, "localhost"),
                x509.NameAttribute(NameOID.ORGANIZATION_NAME, "IterLit Local"),
            ]
        )
        now = datetime.now(timezone.utc)
        cert = (
            x509.CertificateBuilder()
            .subject_name(subject)
            .issuer_name(issuer)
            .public_key(key.public_key())
            .serial_number(x509.random_serial_number())
            .not_valid_before(now - timedelta(days=1))
            .not_valid_after(now + timedelta(days=3650))
            .add_extension(x509.BasicConstraints(ca=True, path_length=None), critical=True)
            .add_extension(
                x509.SubjectAlternativeName(
                    [
                        x509.DNSName("localhost"),
                        x509.IPAddress(ipaddress.IPv4Address("127.0.0.1")),
                        x509.IPAddress(ipaddress.IPv6Address("::1")),
                    ]
                ),
                critical=False,
            )
            .add_extension(
                x509.ExtendedKeyUsage([ExtendedKeyUsageOID.SERVER_AUTH]), critical=False
            )
            .sign(key, hashes.SHA256())
        )
        key_file.write_bytes(
            key.private_bytes(
                encoding=serialization.Encoding.PEM,
                format=serialization.PrivateFormat.TraditionalOpenSSL,
                encryption_algorithm=serialization.NoEncryption(),
            )
        )
        cert_file.write_bytes(cert.public_bytes(serialization.Encoding.PEM))
        print(f"[OK] Created certificate: {cert_file}")
        return cert_file, key_file
    except ImportError:
        pass

    raise RuntimeError(
        "Neither `openssl` (e.g. Git for Windows) nor Python `cryptography` was found.\n"
        "Install Git for Windows or run `pip install cryptography`, then re-run this setup "
        "(or use the One-Click Setup inside IterLit Settings -> Microsoft Word Add-in)."
    )


def _is_cert_already_trusted_windows(cert_file: Path) -> bool:
    import hashlib
    import re
    import ssl

    try:
        der = ssl.PEM_cert_to_DER_cert(cert_file.read_text(encoding="utf-8"))
        sha1_hex = hashlib.sha1(der).hexdigest().lower()
        res = subprocess.run(
            ["certutil", "-user", "-store", "Root", "localhost"],
            capture_output=True,
            text=True,
            timeout=5,
        )
        out_norm = re.sub(r"[^0-9a-f]", "", (res.stdout or "").lower())
        return sha1_hex in out_norm
    except Exception:
        return False


def trust_cert_for_current_user(cert_file: Path) -> None:
    system = platform.system()
    if system == "Windows":
        if _is_cert_already_trusted_windows(cert_file):
            print("[OK] Localhost certificate is already trusted for your Windows user account.")
            return
        print("[2/3] Trusting localhost certificate in your Windows Current User Root store...")
        print("      (If Windows asks 'Do you want to install this certificate?', click YES.)")
        res = subprocess.run(
            ["certutil", "-user", "-addstore", "Root", str(cert_file)],
            capture_output=True,
            text=True,
        )
        if res.returncode == 0:
            print("[OK] Certificate trusted for your Windows user account.")
        else:
            print("[WARN] certutil returned non-zero status:")
            print(res.stdout.strip() or res.stderr.strip())
            print(f"       You can also double-click {cert_file} -> Install Certificate -> Current User -> Trusted Root Certification Authorities.")
    elif system == "Darwin":
        print("[2/3] Trusting localhost certificate in your macOS Login Keychain...")
        keychain = Path.home() / "Library" / "Keychains" / "login.keychain-db"
        res = subprocess.run(
            [
                "security",
                "add-trusted-cert",
                "-r",
                "trustRoot",
                "-k",
                str(keychain),
                str(cert_file),
            ],
            capture_output=True,
            text=True,
        )
        if res.returncode == 0:
            print("[OK] Certificate trusted in macOS Login Keychain.")
        else:
            print("[WARN] macOS security command failed:", res.stderr.strip())
    else:
        print(f"[2/3] Linux detected: trust {cert_file} in your browser if using Word Online.")


def register_word_manifest() -> None:
    if not MANIFEST_PATH.is_file():
        raise FileNotFoundError(f"Manifest not found: {MANIFEST_PATH}")

    system = platform.system()
    if system == "Windows":
        import winreg

        reg_path = r"Software\Microsoft\Office\16.0\Wef\Developer"
        print(f"[3/3] Registering IterLit Cite manifest in HKCU\\{reg_path}...")
        with winreg.CreateKeyEx(winreg.HKEY_CURRENT_USER, reg_path, 0, winreg.KEY_SET_VALUE) as key:
            winreg.SetValueEx(key, MANIFEST_ID, 0, winreg.REG_SZ, str(MANIFEST_PATH))
        print(f"[OK] Registered {MANIFEST_PATH} with Microsoft Word.")
    elif system == "Darwin":
        wef_dir = (
            Path.home()
            / "Library"
            / "Containers"
            / "com.microsoft.Word"
            / "Data"
            / "Documents"
            / "wef"
        )
        wef_dir.mkdir(parents=True, exist_ok=True)
        legacy_dest = wef_dir / "litreader-manifest.xml"
        if legacy_dest.exists():
            legacy_dest.unlink()
            print(f"[OK] Removed legacy manifest {legacy_dest}")
        dest = wef_dir / "iterlit-manifest.xml"
        shutil.copy2(MANIFEST_PATH, dest)
        print(f"[3/3] Copied Word manifest to {dest}")
    else:
        print(
            "[3/3] For Word Online, upload this file under Add-ins -> My Add-ins -> Upload My Add-in:\n"
            f"      {MANIFEST_PATH}"
        )


def unregister_word_manifest() -> None:
    system = platform.system()
    if system == "Windows":
        import winreg

        reg_path = r"Software\Microsoft\Office\16.0\Wef\Developer"
        try:
            with winreg.OpenKey(winreg.HKEY_CURRENT_USER, reg_path, 0, winreg.KEY_SET_VALUE) as key:
                winreg.DeleteValue(key, MANIFEST_ID)
            print("[OK] Unregistered IterLit Cite from Microsoft Word.")
        except FileNotFoundError:
            print("[OK] IterLit Cite was not registered in Windows Word.")
    elif system == "Darwin":
        wef_dir = (
            Path.home()
            / "Library"
            / "Containers"
            / "com.microsoft.Word"
            / "Data"
            / "Documents"
            / "wef"
        )
        removed_any = False
        for fname in ("iterlit-manifest.xml", "litreader-manifest.xml"):
            dest = wef_dir / fname
            if dest.exists():
                dest.unlink()
                print(f"[OK] Removed {dest}")
                removed_any = True
        if not removed_any:
            print("[OK] IterLit Cite manifest was not present in Word wef folder.")


def notify_running_iterlit() -> None:
    try:
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        req = urllib.request.Request(
            "http://127.0.0.1:8000/api/word/start-https",
            data=b"{}",
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        with opener.open(req, timeout=2.5) as resp:
            if resp.status == 200:
                print("[OK] IterLit is running — HTTPS listener started on https://localhost:8443")
    except Exception:
        print("[INFO] IterLit will automatically start HTTPS on https://localhost:8443 next time you launch it.")


def clear_word_wef_cache() -> None:
    """Clear Microsoft Word's local Office Add-in Wef cache so updated display names/icons appear."""
    system = platform.system()
    if system == "Windows":
        local_app = os.environ.get("LOCALAPPDATA")
        if local_app:
            wef_cache = Path(local_app) / "Microsoft" / "Office" / "16.0" / "Wef"
            if wef_cache.is_dir():
                try:
                    shutil.rmtree(wef_cache)
                    print(f"[OK] Cleared Word ribbon cache: {wef_cache}")
                except Exception:
                    print("[INFO] Close Microsoft Word and re-run setup to refresh the ribbon name/icon cache.")


def main() -> int:
    parser = argparse.ArgumentParser(description="Setup IterLit Microsoft Word Add-in")
    parser.add_argument("--uninstall", action="store_true", help="Remove IterLit Cite registration from Word")
    parser.add_argument("--force-cert", action="store_true", help="Regenerate localhost HTTPS certificate")
    parser.add_argument("--cert-only", action="store_true", help="Only generate certificate (skip trust & Word registration)")
    parser.add_argument("--cert-dir", type=str, default="", help="Custom certificate output directory")
    args = parser.parse_args()

    if args.uninstall:
        unregister_word_manifest()
        clear_word_wef_cache()
        return 0

    cert_dir = Path(args.cert_dir) if args.cert_dir else (DATA_DIR / "certs")
    cert_file, _ = generate_localhost_cert(cert_dir, force=args.force_cert)
    if args.cert_only:
        return 0

    trust_cert_for_current_user(cert_file)
    register_word_manifest()
    clear_word_wef_cache()
    notify_running_iterlit()

    print("\n============================================================")
    print("  IterLit Cite for Microsoft Word is ready!")
    print("============================================================")
    print("  1. Make sure IterLit is open on your computer.")
    print("  2. Open Microsoft Word (close and reopen Word if it was open).")
    print("  3. Go to Home -> Add-ins -> More Add-ins -> Developer Add-ins")
    print("     (or Shared Folder) and click 'IterLit Cite'.")
    print("  4. Once added, an 'IterLit Cite' button appears right on")
    print("     Word's References tab and Home tab!")
    print("============================================================\n")
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except Exception as exc:
        print(f"\n[ERROR] {exc}", file=sys.stderr)
        raise SystemExit(1)
