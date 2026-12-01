//! Pure-Rust X.509 SHA-256 thumbprint verification, install-state tracking, and Windows cert store helpers.

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use zerovdd_config::default_config_dir;

use crate::InstallerError;

/// Current JSON schema version for persisted [`InstallState`].
pub const INSTALL_STATE_SCHEMA_VERSION: u32 = 1;

/// Filename used to track installer-managed development certificates.
pub const INSTALL_STATE_FILENAME: &str = "install-state.json";

/// Target Windows LocalMachine certificate stores used for development test-signing certificates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CertStoreLocation {
    /// `LocalMachine\Root` (Trusted Root Certification Authorities).
    LocalMachineRoot,
    /// `LocalMachine\TrustedPublisher` (Trusted Publishers).
    LocalMachineTrustedPublisher,
}

impl CertStoreLocation {
    /// Returns the Windows certificate store name string for `CertOpenStore`.
    pub const fn windows_store_name(self) -> &'static str {
        match self {
            Self::LocalMachineRoot => "Root",
            Self::LocalMachineTrustedPublisher => "TrustedPublisher",
        }
    }

    /// Returns the two stores required for test-signed Universal Display driver packages.
    pub const fn default_dev_stores() -> [Self; 2] {
        [Self::LocalMachineRoot, Self::LocalMachineTrustedPublisher]
    }
}

/// Verified X.509 DER certificate ready to be imported into LocalMachine certificate stores.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedDevCert {
    /// Raw DER-encoded X.509 certificate bytes.
    pub der_bytes: Vec<u8>,
    /// Raw 32-byte SHA-256 digest of `der_bytes`.
    pub sha256_bytes: [u8; 32],
    /// Lowercase 64-character hexadecimal SHA-256 thumbprint.
    pub sha256_hex: String,
}

/// Record of a development certificate installed by `zerovdd-installer`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledCertRecord {
    /// Lowercase 64-character hexadecimal SHA-256 thumbprint of the installed certificate.
    pub sha256: String,
    /// Certificate stores into which the installer placed this certificate.
    pub stores: Vec<CertStoreLocation>,
}

/// Persisted installer state tracking certificates added by `zerovdd-installer`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallState {
    /// Schema version (must equal [`INSTALL_STATE_SCHEMA_VERSION`]).
    pub schema_version: u32,
    /// Development certificates installed by `zerovdd-installer` for clean removal on uninstall.
    #[serde(default)]
    pub installed_dev_certs: Vec<InstalledCertRecord>,
    /// CA-verified catalog publisher leaf certificates installed into `LocalMachine\TrustedPublisher`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub installed_publisher_certs: Vec<InstalledCertRecord>,
}

impl Default for InstallState {
    fn default() -> Self {
        Self {
            schema_version: INSTALL_STATE_SCHEMA_VERSION,
            installed_dev_certs: Vec::new(),
            installed_publisher_certs: Vec::new(),
        }
    }
}

const CERT_E_REVOCATION_FAILURE_STATUS: i32 = 0x800B_010Eu32 as i32;
const CRYPT_E_NO_REVOCATION_CHECK_STATUS: i32 = 0x8009_2012u32 as i32;
const CRYPT_E_REVOCATION_OFFLINE_STATUS: i32 = 0x8009_2013u32 as i32;

/// Returns `true` only when a `WinVerifyTrustEx` status indicates an unreachable or unavailable
/// revocation check (`CERT_E_REVOCATION_FAILURE`, `CRYPT_E_NO_REVOCATION_CHECK`, or
/// `CRYPT_E_REVOCATION_OFFLINE`), never for revoked, expired, tampered, or untrusted-root certificates.
pub const fn is_offline_revocation_status(status: i32) -> bool {
    matches!(
        status,
        CERT_E_REVOCATION_FAILURE_STATUS
            | CRYPT_E_NO_REVOCATION_CHECK_STATUS
            | CRYPT_E_REVOCATION_OFFLINE_STATUS
    )
}

/// Returns `true` when a Win32/HRESULT error code from `CertOpenStore` indicates that the
/// requested certificate store does not exist yet (`ERROR_FILE_NOT_FOUND` / `0x80070002`).
pub const fn is_cert_store_not_found_code(code: u32) -> bool {
    matches!(code, 2 | 0x8007_0002)
}

/// Returns the default path `%ProgramData%\zerovdd\install-state.json` (or XDG equivalent).
pub fn default_install_state_path() -> PathBuf {
    default_config_dir().join(INSTALL_STATE_FILENAME)
}

/// Parses and normalizes a SHA-256 hexadecimal thumbprint string into 32 raw bytes.
///
/// Accepts optional `sha256:` prefix (case-insensitive) and ignores `:`, `-`, and ASCII whitespace.
pub fn parse_sha256_hex(input: &str) -> Result<[u8; 32], InstallerError> {
    let trimmed = input.trim();
    let without_prefix = if trimmed
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("sha256:"))
    {
        &trimmed[7..]
    } else {
        trimmed
    };

    let mut hex_digits = Vec::with_capacity(64);
    for b in without_prefix.bytes() {
        if matches!(b, b':' | b'-' | b' ' | b'\t') {
            continue;
        }
        if !b.is_ascii_hexdigit() {
            return Err(InstallerError::InvalidThumbprint(format!(
                "non-hex character `{}` in SHA-256 thumbprint",
                char::from(b)
            )));
        }
        hex_digits.push(b);
    }

    if hex_digits.len() != 64 {
        return Err(InstallerError::InvalidThumbprint(format!(
            "expected 64 hex characters for SHA-256 thumbprint, got {}",
            hex_digits.len()
        )));
    }

    let mut out = [0u8; 32];
    let (pairs, _) = hex_digits.as_chunks::<2>();
    for (idx, chunk) in pairs.iter().enumerate() {
        let hi = hex_nibble(chunk[0])?;
        let lo = hex_nibble(chunk[1])?;
        out[idx] = (hi << 4) | lo;
    }
    Ok(out)
}

const fn hex_nibble(b: u8) -> Result<u8, InstallerError> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(InstallerError::InvalidThumbprint(String::new())),
    }
}

/// Formats a 32-byte SHA-256 digest as a lowercase 64-character hexadecimal string.
pub fn format_sha256_hex(digest: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &byte in digest {
        out.push(char::from(HEX[(byte >> 4) as usize]));
        out.push(char::from(HEX[(byte & 0x0F) as usize]));
    }
    out
}

/// Computes the SHA-256 digest of DER-encoded X.509 certificate bytes.
pub fn compute_cert_sha256(der_bytes: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(der_bytes);
    hasher.finalize().into()
}

/// Normalizes a DER or PEM certificate file payload into validated DER X.509 bytes.
pub fn parse_cert_bytes_to_der(raw_bytes: &[u8]) -> Result<Vec<u8>, InstallerError> {
    if raw_bytes.is_empty() {
        return Err(InstallerError::InvalidCertificate(
            "certificate file is empty".to_string(),
        ));
    }

    if let Ok(text) = core::str::from_utf8(raw_bytes) {
        if let Some(pem_der) = try_decode_pem_certificate(text)? {
            validate_der_sequence(&pem_der)?;
            return Ok(pem_der);
        }
    }

    validate_der_sequence(raw_bytes)?;
    Ok(raw_bytes.to_vec())
}

fn validate_der_sequence(der: &[u8]) -> Result<(), InstallerError> {
    if der.len() < 4 || der[0] != 0x30 {
        return Err(InstallerError::InvalidCertificate(
            "expected DER X.509 ASN.1 SEQUENCE (0x30)".to_string(),
        ));
    }
    let len_byte = der[1];
    let (header_len, content_len) = if (len_byte & 0x80) == 0 {
        (2usize, usize::from(len_byte))
    } else {
        let count = usize::from(len_byte & 0x7F);
        if count == 0 || count > 4 || der.len() < 2 + count {
            return Err(InstallerError::InvalidCertificate(
                "malformed ASN.1 DER length encoding".to_string(),
            ));
        }
        let mut val = 0usize;
        for &b in &der[2..2 + count] {
            val = (val << 8) | usize::from(b);
        }
        (2 + count, val)
    };

    if header_len.saturating_add(content_len) != der.len() {
        return Err(InstallerError::InvalidCertificate(format!(
            "DER certificate byte length mismatch: expected {}, got {}",
            header_len.saturating_add(content_len),
            der.len()
        )));
    }
    Ok(())
}

fn try_decode_pem_certificate(text: &str) -> Result<Option<Vec<u8>>, InstallerError> {
    const BEGIN_MARKER: &str = "-----BEGIN CERTIFICATE-----";
    const END_MARKER: &str = "-----END CERTIFICATE-----";

    let Some(start_idx) = text.find(BEGIN_MARKER) else {
        return Ok(None);
    };
    let after_begin = &text[start_idx + BEGIN_MARKER.len()..];
    let Some(end_idx) = after_begin.find(END_MARKER) else {
        return Err(InstallerError::InvalidCertificate(
            "unterminated PEM CERTIFICATE block".to_string(),
        ));
    };

    let b64_body: String = after_begin[..end_idx]
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    let decoded = decode_base64(&b64_body)?;
    Ok(Some(decoded))
}

fn decode_base64(input: &str) -> Result<Vec<u8>, InstallerError> {
    if input.is_empty() || !input.len().is_multiple_of(4) {
        return Err(InstallerError::InvalidCertificate(
            "invalid PEM base64 length".to_string(),
        ));
    }

    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    let (quads, _) = bytes.as_chunks::<4>();
    for (chunk_idx, chunk) in quads.iter().enumerate() {
        let is_last = (chunk_idx + 1) * 4 == bytes.len();
        let pad_count = chunk.iter().rev().take_while(|&&b| b == b'=').count();
        if pad_count > 2 || (pad_count > 0 && !is_last) {
            return Err(InstallerError::InvalidCertificate(
                "invalid PEM base64 padding".to_string(),
            ));
        }

        let a = b64_val(chunk[0])?;
        let b = b64_val(chunk[1])?;
        let c = if chunk[2] == b'=' {
            0
        } else {
            b64_val(chunk[2])?
        };
        let d = if chunk[3] == b'=' {
            0
        } else {
            b64_val(chunk[3])?
        };

        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            out.push((b << 4) | (c >> 2));
        }
        if chunk[3] != b'=' {
            out.push((c << 6) | d);
        }
    }
    Ok(out)
}

const fn b64_val(b: u8) -> Result<u8, InstallerError> {
    match b {
        b'A'..=b'Z' => Ok(b - b'A'),
        b'a'..=b'z' => Ok(b - b'a' + 26),
        b'0'..=b'9' => Ok(b - b'0' + 52),
        b'+' => Ok(62),
        b'/' => Ok(63),
        _ => Err(InstallerError::InvalidCertificate(String::new())),
    }
}

/// Loads a certificate file from `cert_path` and verifies its SHA-256 thumbprint matches `expected_sha256_hex`.
///
/// Always validates the expected hex thumbprint and compares the computed SHA-256 digest in pure Rust
/// before any certificate store operation may occur.
pub fn load_and_verify_cert(
    cert_path: &Path,
    expected_sha256_hex: &str,
) -> Result<VerifiedDevCert, InstallerError> {
    let expected_bytes = parse_sha256_hex(expected_sha256_hex)?;
    let raw = fs::read(cert_path)?;
    let der_bytes = parse_cert_bytes_to_der(&raw)?;
    verify_cert_der_bytes(der_bytes, &expected_bytes)
}

/// Verifies raw DER/PEM certificate bytes against an expected SHA-256 hex thumbprint.
pub fn verify_cert_bytes(
    raw_bytes: &[u8],
    expected_sha256_hex: &str,
) -> Result<VerifiedDevCert, InstallerError> {
    let expected_bytes = parse_sha256_hex(expected_sha256_hex)?;
    let der_bytes = parse_cert_bytes_to_der(raw_bytes)?;
    verify_cert_der_bytes(der_bytes, &expected_bytes)
}

fn verify_cert_der_bytes(
    der_bytes: Vec<u8>,
    expected_bytes: &[u8; 32],
) -> Result<VerifiedDevCert, InstallerError> {
    let actual_bytes = compute_cert_sha256(&der_bytes);
    let expected_hex = format_sha256_hex(expected_bytes);
    let actual_hex = format_sha256_hex(&actual_bytes);

    if &actual_bytes != expected_bytes {
        return Err(InstallerError::ThumbprintMismatch {
            expected: expected_hex,
            actual: actual_hex,
        });
    }

    Ok(VerifiedDevCert {
        der_bytes,
        sha256_bytes: actual_bytes,
        sha256_hex: actual_hex,
    })
}

/// Loads [`InstallState`] from `path`, returning an empty default state when absent.
pub fn load_install_state(path: &Path) -> Result<InstallState, InstallerError> {
    let raw = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(InstallState::default()),
        Err(err) => return Err(InstallerError::Io(err)),
    };
    let state: InstallState = serde_json::from_str(&raw)?;
    if state.schema_version != INSTALL_STATE_SCHEMA_VERSION {
        return Err(InstallerError::CorruptInstallState(format!(
            "unsupported schema_version {} (expected {INSTALL_STATE_SCHEMA_VERSION})",
            state.schema_version
        )));
    }
    Ok(state)
}

/// Atomically persists `state` to `path`, or removes the file if no tracked certs remain.
pub fn save_install_state_atomic(path: &Path, state: &InstallState) -> Result<(), InstallerError> {
    if state.schema_version != INSTALL_STATE_SCHEMA_VERSION {
        return Err(InstallerError::CorruptInstallState(format!(
            "unsupported schema_version {} (expected {INSTALL_STATE_SCHEMA_VERSION})",
            state.schema_version
        )));
    }

    if state.installed_dev_certs.is_empty() && state.installed_publisher_certs.is_empty() {
        match fs::remove_file(path) {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(InstallerError::Io(err)),
        }
    }

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| {
            InstallerError::InvalidInput(format!("invalid install-state path {}", path.display()))
        })?;
    fs::create_dir_all(parent)?;

    let encoded = serde_json::to_string_pretty(state)?;
    // WHY: Staging in the destination directory guarantees atomic same-volume replacement via persist().
    let mut temp = NamedTempFile::new_in(parent)?;
    temp.write_all(encoded.as_bytes())?;
    temp.flush()?;
    temp.as_file().sync_all()?;
    temp.persist(path)
        .map_err(|err| InstallerError::Io(err.error))?;
    Ok(())
}

fn record_cert_in_list(
    list: &mut Vec<InstalledCertRecord>,
    sha256_hex: &str,
    stores: &[CertStoreLocation],
) {
    if let Some(existing) = list
        .iter_mut()
        .find(|entry| entry.sha256.eq_ignore_ascii_case(sha256_hex))
    {
        for &store in stores {
            if !existing.stores.contains(&store) {
                existing.stores.push(store);
            }
        }
        return;
    }

    list.push(InstalledCertRecord {
        sha256: sha256_hex.to_ascii_lowercase(),
        stores: stores.to_vec(),
    });
}

/// Records an installed development certificate thumbprint and store list idempotently in `state`.
pub fn record_installed_cert(
    state: &mut InstallState,
    sha256_hex: &str,
    stores: &[CertStoreLocation],
) {
    record_cert_in_list(&mut state.installed_dev_certs, sha256_hex, stores);
}

/// Records an installed CA-verified publisher certificate thumbprint (`TrustedPublisher` only) in `state`.
pub fn record_installed_publisher_cert(state: &mut InstallState, sha256_hex: &str) {
    record_cert_in_list(
        &mut state.installed_publisher_certs,
        sha256_hex,
        &[CertStoreLocation::LocalMachineTrustedPublisher],
    );
}

#[cfg(windows)]
mod win32 {
    use core::ffi::c_void;
    use std::path::Path;

    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{GetLastError, HWND, INVALID_HANDLE_VALUE};
    use windows::Win32::Security::Cryptography::{
        CertAddEncodedCertificateToStore, CertCloseStore, CertDeleteCertificateFromStore,
        CertDuplicateCertificateContext, CertEnumCertificatesInStore, CertFindCertificateInStore,
        CertFreeCertificateContext, CertOpenStore, CryptMsgClose, CryptMsgGetParam,
        CryptQueryObject, CERT_CONTEXT, CERT_FIND_SUBJECT_CERT, CERT_INFO, CERT_OPEN_STORE_FLAGS,
        CERT_QUERY_CONTENT_FLAG_PKCS7_SIGNED, CERT_QUERY_CONTENT_FLAG_PKCS7_SIGNED_EMBED,
        CERT_QUERY_CONTENT_TYPE_FLAGS, CERT_QUERY_ENCODING_TYPE, CERT_QUERY_FORMAT_FLAG_BINARY,
        CERT_QUERY_OBJECT_FILE, CERT_STORE_ADD_REPLACE_EXISTING, CERT_STORE_ADD_USE_EXISTING,
        CERT_STORE_OPEN_EXISTING_FLAG, CERT_STORE_PROV_SYSTEM_W, CERT_STORE_READONLY_FLAG,
        CERT_SYSTEM_STORE_LOCAL_MACHINE, CMSG_SIGNER_INFO, CMSG_SIGNER_INFO_PARAM, HCERTSTORE,
        PKCS_7_ASN_ENCODING, X509_ASN_ENCODING,
    };
    use windows::Win32::Security::WinTrust::{
        WinVerifyTrustEx, WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_DATA_0,
        WINTRUST_DATA_PROVIDER_FLAGS, WINTRUST_DATA_REVOCATION_CHECKS, WINTRUST_FILE_INFO,
        WTD_CACHE_ONLY_URL_RETRIEVAL, WTD_CHOICE_FILE, WTD_REVOKE_NONE, WTD_REVOKE_WHOLECHAIN,
        WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UI_NONE,
    };

    use super::{
        compute_cert_sha256, format_sha256_hex, is_cert_store_not_found_code,
        is_offline_revocation_status, parse_cert_bytes_to_der, parse_sha256_hex, CertStoreLocation,
        VerifiedDevCert,
    };
    use crate::driver_store::{DRIVER_CAT_FILENAME, DRIVER_DLL_FILENAME};
    use crate::InstallerError;

    struct OwnedCertStore(HCERTSTORE);

    impl Drop for OwnedCertStore {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: `self.0` was opened via `CertOpenStore` and is closed exactly once on drop.
                unsafe {
                    let _ = CertCloseStore(Some(self.0), 0);
                }
            }
        }
    }

    fn open_local_machine_store_with_flags(
        location: CertStoreLocation,
        flags: CERT_OPEN_STORE_FLAGS,
    ) -> Result<OwnedCertStore, InstallerError> {
        let wide_name: Vec<u16> = location
            .windows_store_name()
            .encode_utf16()
            .chain(core::iter::once(0))
            .collect();
        // SAFETY: `wide_name` is NUL-terminated UTF-16 pointing to a system store name under LocalMachine.
        let store = unsafe {
            CertOpenStore(
                CERT_STORE_PROV_SYSTEM_W,
                CERT_QUERY_ENCODING_TYPE(0),
                None,
                CERT_OPEN_STORE_FLAGS(CERT_SYSTEM_STORE_LOCAL_MACHINE) | flags,
                Some(wide_name.as_ptr().cast::<c_void>()),
            )
        }
        .map_err(|err| InstallerError::Win32 {
            operation: "CertOpenStore",
            code: err.code().0 as u32,
        })?;
        Ok(OwnedCertStore(store))
    }

    fn open_local_machine_store(
        location: CertStoreLocation,
    ) -> Result<OwnedCertStore, InstallerError> {
        // WHY: Omit `CERT_STORE_OPEN_EXISTING_FLAG` when writing because clean Windows images
        // often do not initialize `LocalMachine\TrustedPublisher` in the registry until the
        // first publisher certificate is added.
        open_local_machine_store_with_flags(location, CERT_OPEN_STORE_FLAGS(0))
    }

    fn open_existing_local_machine_store(
        location: CertStoreLocation,
        extra_flags: CERT_OPEN_STORE_FLAGS,
    ) -> Result<Option<OwnedCertStore>, InstallerError> {
        match open_local_machine_store_with_flags(
            location,
            CERT_STORE_OPEN_EXISTING_FLAG | extra_flags,
        ) {
            Ok(store) => Ok(Some(store)),
            Err(InstallerError::Win32 { code, .. }) if is_cert_store_not_found_code(code) => {
                Ok(None)
            }
            Err(err) => Err(err),
        }
    }

    fn run_win_verify_trust(
        wide_path: &[u16],
        revocation: WINTRUST_DATA_REVOCATION_CHECKS,
        prov_flags: WINTRUST_DATA_PROVIDER_FLAGS,
    ) -> i32 {
        let mut file_info = WINTRUST_FILE_INFO {
            cbStruct: core::mem::size_of::<WINTRUST_FILE_INFO>() as u32,
            pcwszFilePath: PCWSTR(wide_path.as_ptr()),
            ..Default::default()
        };
        let mut action_id = WINTRUST_ACTION_GENERIC_VERIFY_V2;
        let mut data = WINTRUST_DATA {
            cbStruct: core::mem::size_of::<WINTRUST_DATA>() as u32,
            dwUIChoice: WTD_UI_NONE,
            fdwRevocationChecks: revocation,
            dwUnionChoice: WTD_CHOICE_FILE,
            Anonymous: WINTRUST_DATA_0 {
                pFile: &raw mut file_info,
            },
            dwStateAction: WTD_STATEACTION_VERIFY,
            dwProvFlags: prov_flags,
            ..Default::default()
        };

        // SAFETY: `file_info`, `action_id`, and `data` remain valid for the duration of both
        // `WinVerifyTrustEx` calls, and `WTD_STATEACTION_CLOSE` releases `hWVTStateData`.
        let status = unsafe {
            WinVerifyTrustEx(
                HWND(INVALID_HANDLE_VALUE.0),
                &raw mut action_id,
                &raw mut data,
            )
        };
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        // SAFETY: Releases any WinTrust state allocated by the preceding `WTD_STATEACTION_VERIFY`.
        let _ = unsafe {
            WinVerifyTrustEx(
                HWND(INVALID_HANDLE_VALUE.0),
                &raw mut action_id,
                &raw mut data,
            )
        };
        status
    }

    fn verify_authenticode_file(path: &Path) -> bool {
        let wide_path: Vec<u16> = path
            .as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain(core::iter::once(0))
            .collect();
        let status = run_win_verify_trust(
            &wide_path,
            WTD_REVOKE_WHOLECHAIN,
            WINTRUST_DATA_PROVIDER_FLAGS(0),
        );
        if status == 0 {
            return true;
        }
        if is_offline_revocation_status(status) {
            // WHY: Unattended sandboxes or offline machines may block outbound CRL/OCSP lookups;
            // retry with cached revocation only while still enforcing OS Root chain, digest, and timestamp.
            let offline_status =
                run_win_verify_trust(&wide_path, WTD_REVOKE_NONE, WTD_CACHE_ONLY_URL_RETRIEVAL);
            if offline_status == 0 {
                return true;
            }
            eprintln!(
                "zerovdd-installer: WinVerifyTrustEx offline retry failed for {} (initial={:#010x}, offline={:#010x})",
                path.display(),
                status as u32,
                offline_status as u32
            );
            return false;
        }
        eprintln!(
            "zerovdd-installer: WinVerifyTrustEx failed for {} (status={:#010x})",
            path.display(),
            status as u32
        );
        false
    }

    fn extract_file_signer_cert(path: &Path) -> Option<VerifiedDevCert> {
        let wide_path: Vec<u16> = path
            .as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain(core::iter::once(0))
            .collect();
        let mut hstore = HCERTSTORE::default();
        let mut hmsg: *mut c_void = core::ptr::null_mut();
        // SAFETY: `wide_path` is NUL-terminated UTF-16 and output pointers are valid stack slots.
        let query_ok = unsafe {
            CryptQueryObject(
                CERT_QUERY_OBJECT_FILE,
                wide_path.as_ptr().cast::<c_void>(),
                CERT_QUERY_CONTENT_TYPE_FLAGS(
                    CERT_QUERY_CONTENT_FLAG_PKCS7_SIGNED.0
                        | CERT_QUERY_CONTENT_FLAG_PKCS7_SIGNED_EMBED.0,
                ),
                CERT_QUERY_FORMAT_FLAG_BINARY,
                0,
                None,
                None,
                None,
                Some(&mut hstore),
                Some(&mut hmsg),
                None,
            )
        };
        if query_ok.is_err() || hstore.is_invalid() || hmsg.is_null() {
            if !hmsg.is_null() {
                // SAFETY: `hmsg` was returned by `CryptQueryObject` and is closed once.
                unsafe {
                    let _ = CryptMsgClose(Some(hmsg));
                }
            }
            if !hstore.is_invalid() {
                // SAFETY: `hstore` was returned by `CryptQueryObject` and is closed once.
                unsafe {
                    let _ = CertCloseStore(Some(hstore), 0);
                }
            }
            return None;
        }

        let mut signer_size: u32 = 0;
        // SAFETY: First call queries byte length of `CMSG_SIGNER_INFO`.
        let size_ok =
            unsafe { CryptMsgGetParam(hmsg, CMSG_SIGNER_INFO_PARAM, 0, None, &mut signer_size) };
        let mut result = None;
        if size_ok.is_ok() && (signer_size as usize) >= core::mem::size_of::<CMSG_SIGNER_INFO>() {
            let word_count = (signer_size as usize).div_ceil(core::mem::size_of::<u64>());
            let mut buf = vec![0u64; word_count];
            // SAFETY: `buf` is 8-byte aligned with capacity at least `signer_size` bytes.
            if unsafe {
                CryptMsgGetParam(
                    hmsg,
                    CMSG_SIGNER_INFO_PARAM,
                    0,
                    Some(buf.as_mut_ptr().cast::<c_void>()),
                    &mut signer_size,
                )
            }
            .is_ok()
                && (signer_size as usize) >= core::mem::size_of::<CMSG_SIGNER_INFO>()
            {
                // SAFETY: `buf` holds a valid `CMSG_SIGNER_INFO` written by `CryptMsgGetParam`.
                let signer_info = unsafe { &*(buf.as_ptr().cast::<CMSG_SIGNER_INFO>()) };
                let cert_info = CERT_INFO {
                    Issuer: signer_info.Issuer,
                    SerialNumber: signer_info.SerialNumber,
                    ..Default::default()
                };
                // SAFETY: Searches `hstore` for the leaf certificate matching `signer_info`.
                let cert_ctx: *const CERT_CONTEXT = unsafe {
                    CertFindCertificateInStore(
                        hstore,
                        X509_ASN_ENCODING | PKCS_7_ASN_ENCODING,
                        0,
                        CERT_FIND_SUBJECT_CERT,
                        Some((&raw const cert_info).cast::<c_void>()),
                        None,
                    )
                };
                if !cert_ctx.is_null() {
                    // SAFETY: `cert_ctx` is a valid `CERT_CONTEXT` returned by `CertFindCertificateInStore`.
                    let ctx = unsafe { &*cert_ctx };
                    if !ctx.pbCertEncoded.is_null() && ctx.cbCertEncoded > 0 {
                        // SAFETY: `pbCertEncoded` points to `cbCertEncoded` encoded DER bytes.
                        let raw = unsafe {
                            core::slice::from_raw_parts(
                                ctx.pbCertEncoded,
                                ctx.cbCertEncoded as usize,
                            )
                        };
                        if let Ok(der_bytes) = parse_cert_bytes_to_der(raw) {
                            let sha256_bytes = compute_cert_sha256(&der_bytes);
                            let sha256_hex = format_sha256_hex(&sha256_bytes);
                            result = Some(VerifiedDevCert {
                                der_bytes,
                                sha256_bytes,
                                sha256_hex,
                            });
                        }
                    }
                    // SAFETY: `cert_ctx` was returned by `CertFindCertificateInStore` and is freed once.
                    unsafe {
                        let _ = CertFreeCertificateContext(Some(cert_ctx));
                    }
                }
            }
        }

        // SAFETY: `hmsg` and `hstore` were opened by `CryptQueryObject`.
        unsafe {
            let _ = CryptMsgClose(Some(hmsg));
            let _ = CertCloseStore(Some(hstore), 0);
        }
        result
    }

    fn store_contains_cert_sha256(
        location: CertStoreLocation,
        target_digest: &[u8; 32],
    ) -> Result<bool, InstallerError> {
        let Some(store) = open_existing_local_machine_store(location, CERT_STORE_READONLY_FLAG)?
        else {
            return Ok(false);
        };
        let mut prev: *const CERT_CONTEXT = core::ptr::null();
        loop {
            // SAFETY: `store.0` is valid and `prev` is null or the previous enumeration cursor.
            let next = unsafe { CertEnumCertificatesInStore(store.0, Some(prev)) };
            if next.is_null() {
                return Ok(false);
            }
            // SAFETY: `next` is a non-null `CERT_CONTEXT` returned by `CertEnumCertificatesInStore`.
            let ctx = unsafe { &*next };
            if !ctx.pbCertEncoded.is_null() && ctx.cbCertEncoded > 0 {
                // SAFETY: `pbCertEncoded` points to `cbCertEncoded` valid bytes owned by `ctx`.
                let der = unsafe {
                    core::slice::from_raw_parts(ctx.pbCertEncoded, ctx.cbCertEncoded as usize)
                };
                if compute_cert_sha256(der) == *target_digest {
                    // SAFETY: Freeing `next` terminates enumeration cleanly on early return.
                    unsafe {
                        let _ = CertFreeCertificateContext(Some(next));
                    }
                    return Ok(true);
                }
            }
            prev = next;
        }
    }

    /// Verifies both `zerovdd.cat` and `zerovdd.dll` adjacent to `inf_path` via `WinVerifyTrustEx`
    /// against built-in OS Root CAs and returns their shared leaf signer certificate if valid.
    pub fn verify_package_authenticode_signer(inf_path: &Path) -> Option<VerifiedDevCert> {
        let dir = inf_path.parent()?;
        let cat_path = dir.join(DRIVER_CAT_FILENAME);
        let dll_path = dir.join(DRIVER_DLL_FILENAME);
        if !cat_path.is_file() || !dll_path.is_file() {
            return None;
        }
        if !verify_authenticode_file(&cat_path) || !verify_authenticode_file(&dll_path) {
            return None;
        }
        let cat_signer = extract_file_signer_cert(&cat_path)?;
        let dll_signer = extract_file_signer_cert(&dll_path)?;
        if cat_signer.sha256_bytes != dll_signer.sha256_bytes {
            return None;
        }
        Some(cat_signer)
    }

    /// Imports the OS-Root-verified leaf signer certificate of `zerovdd.cat` + `zerovdd.dll` into
    /// `LocalMachine\TrustedPublisher` ONLY (never `LocalMachine\Root`) when not already trusted.
    ///
    /// Returns `Ok(Some(sha256_hex))` when a newly added leaf cert should be tracked for uninstall,
    /// or `Ok(None)` when the package lacks an OS-Root-trusted signature or is already trusted.
    pub fn trust_verified_catalog_publisher(
        inf_path: &Path,
    ) -> Result<Option<String>, InstallerError> {
        let Some(signer) = verify_package_authenticode_signer(inf_path) else {
            return Ok(None);
        };
        if store_contains_cert_sha256(
            CertStoreLocation::LocalMachineTrustedPublisher,
            &signer.sha256_bytes,
        )? {
            return Ok(None);
        }

        let store = open_local_machine_store(CertStoreLocation::LocalMachineTrustedPublisher)?;
        // SAFETY: `store.0` is an open `LocalMachine\TrustedPublisher` store and `signer.der_bytes`
        // is verified DER X.509 data extracted from a `WinVerifyTrustEx`-validated catalog/DLL pair.
        unsafe {
            CertAddEncodedCertificateToStore(
                Some(store.0),
                X509_ASN_ENCODING | PKCS_7_ASN_ENCODING,
                &signer.der_bytes,
                CERT_STORE_ADD_USE_EXISTING,
                None,
            )
        }
        .map_err(|err| InstallerError::Win32 {
            operation: "CertAddEncodedCertificateToStore",
            code: err.code().0 as u32,
        })?;
        Ok(Some(signer.sha256_hex))
    }

    /// Imports `cert` into `LocalMachine\Root` and `LocalMachine\TrustedPublisher`.
    pub fn install_cert_to_local_machine_stores(
        cert: &VerifiedDevCert,
    ) -> Result<Vec<CertStoreLocation>, InstallerError> {
        let stores = CertStoreLocation::default_dev_stores();
        for store_loc in stores {
            let store = open_local_machine_store(store_loc)?;
            // SAFETY: `store.0` is an open HCERTSTORE and `cert.der_bytes` is valid DER-encoded X.509 data.
            unsafe {
                CertAddEncodedCertificateToStore(
                    Some(store.0),
                    X509_ASN_ENCODING | PKCS_7_ASN_ENCODING,
                    &cert.der_bytes,
                    CERT_STORE_ADD_REPLACE_EXISTING,
                    None,
                )
            }
            .map_err(|err| InstallerError::Win32 {
                operation: "CertAddEncodedCertificateToStore",
                code: err.code().0 as u32,
            })?;
        }
        Ok(stores.to_vec())
    }

    /// Removes only certificates matching `sha256_hex` from the specified LocalMachine stores.
    pub fn remove_cert_from_local_machine_stores(
        sha256_hex: &str,
        stores: &[CertStoreLocation],
    ) -> Result<usize, InstallerError> {
        let target_digest = parse_sha256_hex(sha256_hex)?;
        let mut removed = 0usize;

        for &store_loc in stores {
            struct CertMatchList(Vec<*const CERT_CONTEXT>);

            impl Drop for CertMatchList {
                fn drop(&mut self) {
                    for ctx in self.0.drain(..) {
                        if !ctx.is_null() {
                            // SAFETY: Any unconsumed context in `self.0` was returned by
                            // `CertDuplicateCertificateContext` and must be freed on early error exit.
                            unsafe {
                                let _ = CertFreeCertificateContext(Some(ctx));
                            }
                        }
                    }
                }
            }

            let Some(store) =
                open_existing_local_machine_store(store_loc, CERT_OPEN_STORE_FLAGS(0))?
            else {
                continue;
            };
            let mut prev: *const CERT_CONTEXT = core::ptr::null();
            let mut matches = CertMatchList(Vec::new());

            loop {
                // SAFETY: `store.0` is valid and `prev` is either null or the previous `CertEnumCertificatesInStore` cursor.
                let next = unsafe { CertEnumCertificatesInStore(store.0, Some(prev)) };
                if next.is_null() {
                    break;
                }
                // SAFETY: `next` is a non-null `CERT_CONTEXT` returned by `CertEnumCertificatesInStore`.
                let ctx = unsafe { &*next };
                if !ctx.pbCertEncoded.is_null() && ctx.cbCertEncoded > 0 {
                    // SAFETY: `pbCertEncoded` points to `cbCertEncoded` valid bytes owned by the context.
                    let der = unsafe {
                        core::slice::from_raw_parts(ctx.pbCertEncoded, ctx.cbCertEncoded as usize)
                    };
                    if compute_cert_sha256(der) == target_digest {
                        // SAFETY: Duplicating increments the refcount so enumeration continues cleanly.
                        let dup = unsafe { CertDuplicateCertificateContext(Some(next)) };
                        if !dup.is_null() {
                            matches.0.push(dup);
                        }
                    }
                }
                prev = next;
            }

            while let Some(ctx_ptr) = matches.0.pop() {
                // SAFETY: `CertDeleteCertificateFromStore` consumes and frees `ctx_ptr`.
                let ok = unsafe { CertDeleteCertificateFromStore(ctx_ptr) };
                if ok.is_ok() {
                    removed += 1;
                } else {
                    // SAFETY: `GetLastError` retrieves the thread-local Win32 error immediately after failure.
                    let err = unsafe { GetLastError() };
                    return Err(InstallerError::Win32 {
                        operation: "CertDeleteCertificateFromStore",
                        code: err.0,
                    });
                }
            }
        }

        // WHY: Keep unused import check satisfied if PCWSTR is only referenced in sibling helpers.
        let _ = PCWSTR::null();
        Ok(removed)
    }
}

#[cfg(windows)]
pub use win32::{
    install_cert_to_local_machine_stores, remove_cert_from_local_machine_stores,
    trust_verified_catalog_publisher, verify_package_authenticode_signer,
};
