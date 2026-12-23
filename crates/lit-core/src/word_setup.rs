//! Pure-Rust one-click setup for the IterLit Cite Microsoft Word Add-in.
//!
//! Zero Python and zero OpenSSL required:
//! 1. Generates a 10-year self-signed ECDSA P-256 X.509 v3 certificate for
//!    `localhost`, `127.0.0.1`, and `::1` directly via `ring`.
//! 2. Trusts the certificate in the user's OS trust store (Windows Current User
//!    Root via `certutil`, macOS Login Keychain via `security` — no admin rights).
//! 3. Registers `word_addin/manifest.xml` with Microsoft Word (`HKCU\...\Wef\Developer`
//!    on Windows; `~/Library/Containers/com.microsoft.Word/Data/Documents/wef/` on macOS).
//! 4. Optionally embeds IterLit Cite into `Normal.dotm` when Word is closed so
//!    every new document shows the add-in automatically.

use crate::word_docx::{
    MANIFEST_ID, NormalTemplateStatus, get_normal_template_status,
    install_litreader_in_normal_template,
};
use anyhow::{Context, Result, bail};
use base64::Engine as _;
use chrono::{Duration, Utc};
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct WordSetupStatus {
    pub cert_exists: bool,
    pub cert_trusted: bool,
    pub manifest_registered: bool,
    pub normal_template: NormalTemplateStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct WordOneClickResult {
    pub status: WordSetupStatus,
    pub cert_generated: bool,
    pub normal_installed_now: bool,
    pub message: String,
}

/* ==================== Minimal RFC 5280 DER Encoder ==================== */

fn der_len(len: usize) -> Vec<u8> {
    if len < 0x80 {
        vec![len as u8]
    } else if len <= 0xFF {
        vec![0x81, len as u8]
    } else if len <= 0xFFFF {
        vec![0x82, (len >> 8) as u8, (len & 0xFF) as u8]
    } else {
        vec![
            0x83,
            (len >> 16) as u8,
            ((len >> 8) & 0xFF) as u8,
            (len & 0xFF) as u8,
        ]
    }
}

fn der_tlv(tag: u8, value: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + 4 + value.len());
    out.push(tag);
    out.extend_from_slice(&der_len(value.len()));
    out.extend_from_slice(value);
    out
}

fn der_seq(parts: &[Vec<u8>]) -> Vec<u8> {
    let body: Vec<u8> = parts.iter().flat_map(|p| p.iter().copied()).collect();
    der_tlv(0x30, &body)
}

fn der_set(parts: &[Vec<u8>]) -> Vec<u8> {
    let body: Vec<u8> = parts.iter().flat_map(|p| p.iter().copied()).collect();
    der_tlv(0x31, &body)
}

fn der_oid(encoded_body: &[u8]) -> Vec<u8> {
    der_tlv(0x06, encoded_body)
}

fn der_int_positive(bytes: &[u8]) -> Vec<u8> {
    let first_nz = bytes.iter().position(|&b| b != 0).unwrap_or(bytes.len() - 1);
    let trimmed = &bytes[first_nz..];
    if trimmed[0] & 0x80 != 0 {
        let mut padded = Vec::with_capacity(trimmed.len() + 1);
        padded.push(0x00);
        padded.extend_from_slice(trimmed);
        der_tlv(0x02, &padded)
    } else {
        der_tlv(0x02, trimmed)
    }
}

fn der_bit_string(bytes: &[u8], unused_bits: u8) -> Vec<u8> {
    let mut val = Vec::with_capacity(bytes.len() + 1);
    val.push(unused_bits);
    val.extend_from_slice(bytes);
    der_tlv(0x03, &val)
}

fn der_utf8(s: &str) -> Vec<u8> {
    der_tlv(0x0C, s.as_bytes())
}

fn der_utctime(s: &str) -> Vec<u8> {
    der_tlv(0x17, s.as_bytes())
}

fn der_bool_true() -> Vec<u8> {
    der_tlv(0x01, &[0xFF])
}

fn encode_pem(label: &str, der: &[u8]) -> String {
    let b64 = base64::engine::general_purpose::STANDARD.encode(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).unwrap_or(""));
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

fn decode_pem_first_der(pem: &str) -> Option<Vec<u8>> {
    let mut b64 = String::new();
    let mut inside = false;
    for line in pem.lines() {
        let t = line.trim();
        if t.starts_with("-----BEGIN ") {
            inside = true;
            continue;
        }
        if t.starts_with("-----END ") {
            break;
        }
        if inside {
            b64.push_str(t);
        }
    }
    if b64.is_empty() {
        return None;
    }
    base64::engine::general_purpose::STANDARD.decode(&b64).ok()
}

/// Extract the lowercase hex serial number from a DER-encoded X.509 certificate.
fn extract_cert_serial_hex(cert_der: &[u8]) -> Option<String> {
    fn read_tlv(data: &[u8]) -> Option<(u8, &[u8], &[u8])> {
        let &tag = data.first()?;
        let &l0 = data.get(1)?;
        let (len, hdr) = if l0 < 0x80 {
            (l0 as usize, 2usize)
        } else {
            let nbytes = (l0 & 0x7F) as usize;
            if nbytes == 0 || nbytes > 4 || data.len() < 2 + nbytes {
                return None;
            }
            let mut len = 0usize;
            for &b in &data[2..2 + nbytes] {
                len = (len << 8) | (b as usize);
            }
            (len, 2 + nbytes)
        };
        if data.len() < hdr + len {
            return None;
        }
        Some((tag, &data[hdr..hdr + len], &data[hdr + len..]))
    }

    let (tag, cert_body, _) = read_tlv(cert_der)?;
    if tag != 0x30 {
        return None;
    }
    let (tbs_tag, mut tbs_body, _) = read_tlv(cert_body)?;
    if tbs_tag != 0x30 {
        return None;
    }
    // Optional [0] version tag
    if tbs_body.first() == Some(&0xA0) {
        let (_, _, rest) = read_tlv(tbs_body)?;
        tbs_body = rest;
    }
    let (ser_tag, ser_val, _) = read_tlv(tbs_body)?;
    if ser_tag != 0x02 || ser_val.is_empty() {
        return None;
    }
    let trimmed = ser_val
        .iter()
        .position(|&b| b != 0)
        .map(|i| &ser_val[i..])
        .unwrap_or(ser_val);
    Some(hex::encode(trimmed))
}

/// Generate a 10-year self-signed ECDSA P-256 localhost TLS certificate and PKCS#8 private key
/// in `certs_dir/localhost.crt` and `certs_dir/localhost.key`.
pub fn generate_localhost_tls_cert(
    certs_dir: &Path,
    force: bool,
) -> Result<(PathBuf, PathBuf, bool)> {
    fs::create_dir_all(certs_dir)
        .with_context(|| format!("Failed to create certs directory: {}", certs_dir.display()))?;
    let cert_file = certs_dir.join("localhost.crt");
    let key_file = certs_dir.join("localhost.key");

    if !force && cert_file.is_file() && key_file.is_file() {
        return Ok((cert_file, key_file, false));
    }

    let rng = SystemRandom::new();
    let pkcs8_doc = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)
        .map_err(|_| anyhow::anyhow!("Failed to generate ECDSA P-256 keypair"))?;
    let key_pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8_doc.as_ref(), &rng)
        .map_err(|_| anyhow::anyhow!("Failed to parse generated PKCS#8 keypair"))?;

    // Random 16-byte positive serial number
    let mut serial = [0u8; 16];
    rng.fill(&mut serial)
        .map_err(|_| anyhow::anyhow!("Failed to generate certificate serial number"))?;
    serial[0] = (serial[0] & 0x7F) | 0x01;

    // OIDs
    let oid_ecdsa_sha256: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x04, 0x03, 0x02];
    let oid_ec_public_key: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x02, 0x01];
    let oid_prime256v1: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07];
    let oid_cn: &[u8] = &[0x55, 0x04, 0x03];
    let oid_org: &[u8] = &[0x55, 0x04, 0x0A];
    let oid_basic_constraints: &[u8] = &[0x55, 0x1D, 0x13];
    let oid_key_usage: &[u8] = &[0x55, 0x1D, 0x0F];
    let oid_san: &[u8] = &[0x55, 0x1D, 0x11];
    let oid_eku: &[u8] = &[0x55, 0x1D, 0x25];
    let oid_server_auth: &[u8] = &[0x2B, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01];

    let sig_alg = der_seq(&[der_oid(oid_ecdsa_sha256)]);

    // Subject & Issuer: CN=localhost, O=IterLit Local
    let rdn_cn = der_set(&[der_seq(&[der_oid(oid_cn), der_utf8("localhost")])]);
    let rdn_org = der_set(&[der_seq(&[der_oid(oid_org), der_utf8("IterLit Local")])]);
    let name = der_seq(&[rdn_cn, rdn_org]);

    // Validity: yesterday -> +10 years (UTCTime YYMMDDHHMMSSZ)
    let now = Utc::now();
    let not_before = (now - Duration::days(1)).format("%y%m%d%H%M%SZ").to_string();
    let not_after = (now + Duration::days(3650)).format("%y%m%d%H%M%SZ").to_string();
    let validity = der_seq(&[der_utctime(&not_before), der_utctime(&not_after)]);

    // SubjectPublicKeyInfo
    let spki_alg = der_seq(&[der_oid(oid_ec_public_key), der_oid(oid_prime256v1)]);
    let spki = der_seq(&[spki_alg, der_bit_string(key_pair.public_key().as_ref(), 0)]);

    // Extensions
    let ext_bc_val = der_seq(&[der_bool_true()]);
    let ext_bc = der_seq(&[
        der_oid(oid_basic_constraints),
        der_bool_true(),
        der_tlv(0x04, &ext_bc_val),
    ]);

    // keyUsage: digitalSignature (bit 0 = 0x80) | keyCertSign (bit 5 = 0x04) => 0x84, 2 unused trailing bits
    let ext_ku_val = der_bit_string(&[0x84], 2);
    let ext_ku = der_seq(&[
        der_oid(oid_key_usage),
        der_bool_true(),
        der_tlv(0x04, &ext_ku_val),
    ]);

    let ext_eku_val = der_seq(&[der_oid(oid_server_auth)]);
    let ext_eku = der_seq(&[der_oid(oid_eku), der_tlv(0x04, &ext_eku_val)]);

    // SAN: DNS:localhost, IP:127.0.0.1, IP:::1
    let ipv6_loopback: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
    let ext_san_val = der_seq(&[
        der_tlv(0x82, b"localhost"),
        der_tlv(0x87, &[127, 0, 0, 1]),
        der_tlv(0x87, &ipv6_loopback),
    ]);
    let ext_san = der_seq(&[der_oid(oid_san), der_tlv(0x04, &ext_san_val)]);

    let extensions = der_tlv(0xA3, &der_seq(&[ext_bc, ext_ku, ext_eku, ext_san]));

    // TBSCertificate
    let version = der_tlv(0xA0, &der_int_positive(&[2]));
    let tbs = der_seq(&[
        version,
        der_int_positive(&serial),
        sig_alg.clone(),
        name.clone(),
        validity,
        name,
        spki,
        extensions,
    ]);

    let sig = key_pair
        .sign(&rng, &tbs)
        .map_err(|_| anyhow::anyhow!("Failed to sign localhost X.509 certificate"))?;

    let cert_der = der_seq(&[tbs, sig_alg, der_bit_string(sig.as_ref(), 0)]);

    let cert_pem = encode_pem("CERTIFICATE", &cert_der);
    let key_pem = encode_pem("PRIVATE KEY", pkcs8_doc.as_ref());

    fs::write(&cert_file, cert_pem.as_bytes())
        .with_context(|| format!("Failed to write {}", cert_file.display()))?;
    fs::write(&key_file, key_pem.as_bytes())
        .with_context(|| format!("Failed to write {}", key_file.display()))?;

    Ok((cert_file, key_file, true))
}

/* ==================== OS Cert Trust & Word Manifest Registration ==================== */

pub fn is_localhost_cert_trusted(cert_file: &Path) -> bool {
    if !cert_file.is_file() {
        return false;
    }
    #[cfg(target_os = "windows")]
    {
        let Ok(pem) = fs::read_to_string(cert_file) else {
            return false;
        };
        let Some(der) = decode_pem_first_der(&pem) else {
            return false;
        };
        let Some(serial_hex) = extract_cert_serial_hex(&der) else {
            return false;
        };
        let mut cmd = Command::new("certutil");
        cmd.args(["-user", "-store", "Root", "localhost"])
            .creation_flags(CREATE_NO_WINDOW);
        if let Ok(out) = cmd.output()
            && out.status.success()
        {
            let text = String::from_utf8_lossy(&out.stdout).to_ascii_lowercase();
            let norm: String = text
                .chars()
                .filter(|c| c.is_ascii_hexdigit())
                .collect();
            return norm.contains(&serial_hex);
        }
        false
    }
    #[cfg(target_os = "macos")]
    {
        let mut cmd = Command::new("security");
        cmd.args(["verify-cert", "-c"])
            .arg(cert_file);
        cmd.output().map(|o| o.status.success()).unwrap_or(false)
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = cert_file;
        false
    }
}

pub fn trust_localhost_cert(cert_file: &Path) -> Result<String> {
    if !cert_file.is_file() {
        bail!("Certificate file not found: {}", cert_file.display());
    }
    if is_localhost_cert_trusted(cert_file) {
        return Ok("Localhost HTTPS certificate is already trusted.".to_string());
    }

    #[cfg(target_os = "windows")]
    {
        // Note: Do NOT suppress UI; Windows displays its standard Current-User Yes/No trust dialog.
        let mut cmd = Command::new("certutil");
        cmd.args(["-user", "-addstore", "Root"])
            .arg(cert_file)
            .creation_flags(CREATE_NO_WINDOW);
        let out = cmd
            .output()
            .context("Failed to launch Windows certutil to trust localhost certificate")?;
        if out.status.success() {
            Ok("Trusted localhost HTTPS certificate for your Windows account.".to_string())
        } else {
            let detail = String::from_utf8_lossy(&out.stdout)
                .trim()
                .to_string();
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            bail!(
                "Could not trust localhost certificate (click Yes on the Windows prompt if shown): {}",
                if !err.is_empty() { err } else { detail }
            );
        }
    }
    #[cfg(target_os = "macos")]
    {
        let home = directories::BaseDirs::new()
            .map(|b| b.home_dir().to_path_buf())
            .unwrap_or_else(|| PathBuf::from("."));
        let keychain = home.join("Library/Keychains/login.keychain-db");
        let out = Command::new("security")
            .args(["add-trusted-cert", "-r", "trustRoot", "-k"])
            .arg(&keychain)
            .arg(cert_file)
            .output()
            .context("Failed to run macOS security command")?;
        if out.status.success() {
            Ok("Trusted localhost HTTPS certificate in macOS Login Keychain.".to_string())
        } else {
            bail!(
                "macOS trust prompt was cancelled or failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        Ok(format!(
            "Certificate created at {}. Trust it in your browser when using Word Online.",
            cert_file.display()
        ))
    }
}

pub fn is_word_manifest_registered(word_addin_dir: &Path) -> bool {
    let manifest = word_addin_dir.join("manifest.xml");
    #[cfg(target_os = "windows")]
    {
        let mut cmd = Command::new("reg");
        cmd.args([
            "query",
            r"HKCU\Software\Microsoft\Office\16.0\Wef\Developer",
            "/v",
            MANIFEST_ID,
        ])
        .creation_flags(CREATE_NO_WINDOW);
        if let Ok(out) = cmd.output()
            && out.status.success()
        {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let want = manifest.to_string_lossy().to_ascii_lowercase();
            return stdout.to_ascii_lowercase().contains(&want)
                || stdout.to_ascii_lowercase().contains("manifest.xml");
        }
        false
    }
    #[cfg(target_os = "macos")]
    {
        let _ = manifest;
        let Some(base) = directories::BaseDirs::new() else {
            return false;
        };
        let wef = base
            .home_dir()
            .join("Library/Containers/com.microsoft.Word/Data/Documents/wef");
        wef.join("iterlit-manifest.xml").is_file() || wef.join("litreader-manifest.xml").is_file()
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        manifest.is_file()
    }
}

pub fn register_word_manifest(word_addin_dir: &Path) -> Result<String> {
    let manifest = word_addin_dir.join("manifest.xml");
    if !manifest.is_file() {
        bail!("Word Add-in manifest not found: {}", manifest.display());
    }
    let abs_manifest = fs::canonicalize(&manifest).unwrap_or(manifest);
    // Strip Windows verbatim `\\?\` prefix so Microsoft Word reads the path cleanly
    let clean_path = {
        let s = abs_manifest.to_string_lossy();
        s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
    };

    #[cfg(target_os = "windows")]
    {
        let mut cmd = Command::new("reg");
        cmd.args([
            "add",
            r"HKCU\Software\Microsoft\Office\16.0\Wef\Developer",
            "/v",
            MANIFEST_ID,
            "/t",
            "REG_SZ",
            "/d",
            &clean_path,
            "/f",
        ])
        .creation_flags(CREATE_NO_WINDOW);
        let out = cmd
            .output()
            .context("Failed to run reg.exe to register Word Add-in manifest")?;
        if out.status.success() {
            Ok("Registered IterLit Cite manifest with Microsoft Word.".to_string())
        } else {
            bail!(
                "Failed to register Word manifest: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
    }
    #[cfg(target_os = "macos")]
    {
        let base = directories::BaseDirs::new()
            .context("Could not determine home directory")?;
        let wef = base
            .home_dir()
            .join("Library/Containers/com.microsoft.Word/Data/Documents/wef");
        fs::create_dir_all(&wef)?;
        // Remove legacy manifest filename if present
        let _ = fs::remove_file(wef.join("litreader-manifest.xml"));
        let dest = wef.join("iterlit-manifest.xml");
        fs::copy(&abs_manifest, &dest)?;
        let _ = clean_path;
        Ok(format!("Installed IterLit Cite manifest to {}.", dest.display()))
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        Ok(format!(
            "For Word Online, upload {} under Add-ins -> My Add-ins -> Upload My Add-in.",
            clean_path
        ))
    }
}

pub fn get_word_setup_status(certs_dir: &Path, word_addin_dir: &Path) -> WordSetupStatus {
    let cert_file = certs_dir.join("localhost.crt");
    let key_file = certs_dir.join("localhost.key");
    let cert_exists = cert_file.is_file() && key_file.is_file();
    let cert_trusted = cert_exists && is_localhost_cert_trusted(&cert_file);
    let manifest_registered = is_word_manifest_registered(word_addin_dir);
    let normal_template = get_normal_template_status();
    WordSetupStatus {
        cert_exists,
        cert_trusted,
        manifest_registered,
        normal_template,
    }
}

/// Clear Microsoft Word's local Office Add-in Wef cache (safe when Word is closed)
/// so updated add-in display names and ribbon icons (e.g. "IterLit Cite") appear immediately.
pub fn clear_word_wef_cache() -> bool {
    #[cfg(target_os = "windows")]
    {
        if let Some(base) = directories::BaseDirs::new() {
            let wef_dir = base
                .data_local_dir()
                .join("Microsoft")
                .join("Office")
                .join("16.0")
                .join("Wef");
            if wef_dir.is_dir() {
                return fs::remove_dir_all(&wef_dir).is_ok();
            }
        }
        false
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(base) = directories::BaseDirs::new() {
            let wef_cache = base
                .home_dir()
                .join("Library/Containers/com.microsoft.Word/Data/Library/Caches/Microsoft/uls");
            let mut cleared = false;
            if wef_cache.is_dir() {
                cleared |= fs::remove_dir_all(&wef_cache).is_ok();
            }
            return cleared;
        }
        false
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        false
    }
}

/// Complete native Word Add-in setup in a single click (no Python, no OpenSSL, no Admin):
/// generates & trusts localhost TLS cert, registers Word manifest, clears stale Office Wef
/// ribbon cache when Word is closed, and embeds into `Normal.dotm` automatically.
pub fn run_one_click_word_setup(
    certs_dir: &Path,
    word_addin_dir: &Path,
) -> Result<WordOneClickResult> {
    let (cert_file, _key_file, cert_generated) = generate_localhost_tls_cert(certs_dir, false)?;
    let _trust_msg = trust_localhost_cert(&cert_file)?;
    let _reg_msg = register_word_manifest(word_addin_dir)?;

    let mut normal_installed_now = false;
    let mut notes: Vec<String> = Vec::new();
    let cur_normal = get_normal_template_status();
    if !cur_normal.word_running {
        let _ = clear_word_wef_cache();
    }
    if cur_normal.normal_template_installed {
        if cur_normal.word_running {
            notes.push(
                "Manifest updated! Close and reopen Microsoft Word so the ribbon refreshes to 'IterLit Cite'."
                    .to_string(),
            );
        } else {
            notes.push(
                "Already active in Normal.dotm and Word's ribbon cache was refreshed — open Word to see 'IterLit Cite'."
                    .to_string(),
            );
        }
    } else if cur_normal.word_running {
        notes.push(
            "HTTPS & Word registration are ready! Close Microsoft Word, then click 'Install in Normal.dotm' so every new document loads IterLit Cite automatically."
                .to_string(),
        );
    } else if cur_normal.normal_template_exists {
        match install_litreader_in_normal_template(false) {
            Ok(st) => {
                normal_installed_now = st.normal_template_installed;
                notes.push(
                    "Installed natively into Word's Normal.dotm — open Word to see IterLit Cite on the References & Home tabs!"
                        .to_string(),
                );
            }
            Err(err) => {
                notes.push(format!(
                    "Word manifest registered, but Normal.dotm could not be updated automatically: {err}"
                ));
            }
        }
    } else {
        notes.push(
            "Word manifest registered! Open Microsoft Word once to create Normal.dotm, or use 'Open Starter .docx'."
                .to_string(),
        );
    }

    let status = get_word_setup_status(certs_dir, word_addin_dir);
    Ok(WordOneClickResult {
        status,
        cert_generated,
        normal_installed_now,
        message: notes.join(" "),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_valid_self_signed_localhost_cert_and_extracts_serial() {
        let tmp = tempfile::tempdir().unwrap();
        let (crt, key, created) = generate_localhost_tls_cert(tmp.path(), false).unwrap();
        assert!(created);
        assert!(crt.is_file());
        assert!(key.is_file());

        let pem = fs::read_to_string(&crt).unwrap();
        assert!(pem.contains("-----BEGIN CERTIFICATE-----"));
        assert!(pem.contains("-----END CERTIFICATE-----"));
        let der = decode_pem_first_der(&pem).expect("decode cert DER");
        let serial = extract_cert_serial_hex(&der).expect("extract serial");
        assert!(!serial.is_empty());

        let key_pem = fs::read_to_string(&key).unwrap();
        assert!(key_pem.contains("-----BEGIN PRIVATE KEY-----"));
        // Verify PKCS#8 key round-trips cleanly with ring
        let key_der = decode_pem_first_der(&key_pem).expect("decode key DER");
        let rng = SystemRandom::new();
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &key_der, &rng)
            .expect("valid PKCS#8 ECDSA P-256 key");

        // Second call without force reuses existing cert
        let (_, _, created_again) = generate_localhost_tls_cert(tmp.path(), false).unwrap();
        assert!(!created_again);
    }
}
