//! Trust only the public certificate embedded by the application builder.
use windows_sys::Win32::{Security::Cryptography::*, System::Registry::*};
const CERT: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/integration.cer"));
const RECORD: &str = r"Software\Ars\IntegrationTrust";
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
pub fn available() -> bool {
    !CERT.is_empty()
}
pub fn change(enable: bool) -> Result<(), String> {
    if !available() {
        return if enable {
            Err("This build has no development certificate. Use a signed setup build.".into())
        } else {
            Ok(())
        };
    }
    unsafe {
        let cert_len = u32::try_from(CERT.len())
            .map_err(|_| "Embedded integration certificate is too large.".to_owned())?;
        let cert = CertCreateCertificateContext(
            X509_ASN_ENCODING | PKCS_7_ASN_ENCODING,
            CERT.as_ptr(),
            cert_len,
        );
        if cert.is_null() {
            return Err("Invalid embedded integration certificate.".into());
        }
        let result = change_inner(cert, enable);
        CertFreeCertificateContext(cert);
        result
    }
}
pub(crate) fn sha256(data: &[u8]) -> [u8; 32] {
    let mut hash = crate::sha256::Sha256::new();
    hash.update(data);
    hash.finalize()
}
/// The caller has to free what it gets.
pub(crate) unsafe fn find_cert_by_sha256(
    store: HCERTSTORE,
    expected: &[u8; 32],
) -> *const CERT_CONTEXT {
    let mut prev: *const CERT_CONTEXT = std::ptr::null();
    loop {
        let cur = unsafe { CertEnumCertificatesInStore(store, prev) };
        if cur.is_null() {
            return std::ptr::null();
        }
        let is_empty = unsafe { (*cur).pbCertEncoded.is_null() || (*cur).cbCertEncoded == 0 };
        if is_empty {
            prev = cur;
            continue;
        }
        let encoded = unsafe {
            std::slice::from_raw_parts((*cur).pbCertEncoded, (*cur).cbCertEncoded as usize)
        };
        if sha256(encoded) == *expected {
            let dup = unsafe { CertDuplicateCertificateContext(cur) };
            unsafe { CertFreeCertificateContext(cur) };
            return dup;
        }
        prev = cur;
    }
}
fn hex_upper(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}
unsafe fn cert_fingerprints(
    cert: *const CERT_CONTEXT,
) -> Result<([u8; 32], String, String), String> {
    if unsafe { (*cert).pbCertEncoded.is_null() || (*cert).cbCertEncoded == 0 } {
        return Err("Invalid integration certificate encoding.".into());
    }
    let encoded = unsafe {
        std::slice::from_raw_parts((*cert).pbCertEncoded, (*cert).cbCertEncoded as usize)
    };
    let sha256_bytes = sha256(encoded);
    let sha256_hex = hex_upper(&sha256_bytes);
    let mut hash = [0u8; 20];
    let mut size = 20;
    if unsafe {
        CertGetCertificateContextProperty(
            cert,
            CERT_SHA1_HASH_PROP_ID,
            hash.as_mut_ptr().cast(),
            &mut size,
        )
    } == 0
    {
        return Err("Cannot identify integration certificate.".into());
    }
    let sha1_hex = hex_upper(&hash);
    Ok((sha256_bytes, sha256_hex, sha1_hex))
}
unsafe fn change_inner(cert: *const CERT_CONTEXT, enable: bool) -> Result<(), String> {
    unsafe {
        let (sha256_bytes, fingerprint, legacy_sha1) = cert_fingerprints(cert)?;
        let mut owned = [0u16; 128];
        let mut len = (owned.len() * 2) as u32;
        let status = RegGetValueW(
            HKEY_LOCAL_MACHINE,
            wide(RECORD).as_ptr(),
            wide("Thumbprint").as_ptr(),
            RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY,
            std::ptr::null_mut(),
            owned.as_mut_ptr().cast(),
            &mut len,
        );
        let recorded = (status == 0 && len >= 2).then(|| {
            let units = (len as usize / 2).min(owned.len()).saturating_sub(1);
            String::from_utf16_lossy(&owned[..units])
        });
        let ours = recorded
            .as_deref()
            .is_some_and(|v| v == fingerprint || v == legacy_sha1);
        if enable && status == 0 && !ours {
            return Err("A different Ars signing identity is already registered. Remove it with its original uninstaller first.".into());
        }
        let store = CertOpenStore(
            CERT_STORE_PROV_SYSTEM_W,
            0,
            0,
            CERT_SYSTEM_STORE_LOCAL_MACHINE
                | if enable {
                    0
                } else {
                    CERT_STORE_OPEN_EXISTING_FLAG
                },
            wide("TrustedPeople").as_ptr().cast(),
        );
        if store.is_null() {
            return Err("Cannot open the computer Trusted People store. Administrator approval is required.".into());
        }
        let found = find_cert_by_sha256(store, &sha256_bytes);
        let result = if enable && found.is_null() {
            let mut key = std::ptr::null_mut();
            let code = RegCreateKeyExW(
                HKEY_LOCAL_MACHINE,
                wide(RECORD).as_ptr(),
                0,
                std::ptr::null(),
                0,
                KEY_SET_VALUE | KEY_WOW64_64KEY,
                std::ptr::null(),
                &mut key,
                std::ptr::null_mut(),
            );
            if code != 0 {
                Err("Cannot record Ars's certificate ownership.".into())
            } else {
                let text = wide(&fingerprint);
                let code = RegSetValueExW(
                    key,
                    wide("Thumbprint").as_ptr(),
                    0,
                    REG_SZ,
                    text.as_ptr().cast(),
                    (text.len() * 2) as u32,
                );
                RegCloseKey(key);
                if code != 0 {
                    Err("Cannot save certificate ownership.".into())
                } else if CertAddCertificateContextToStore(
                    store,
                    cert,
                    CERT_STORE_ADD_NEW,
                    std::ptr::null_mut(),
                ) == 0
                {
                    RegDeleteKeyExW(
                        HKEY_LOCAL_MACHINE,
                        wide(RECORD).as_ptr(),
                        KEY_WOW64_64KEY,
                        0,
                    );
                    Err("Windows could not trust Ars's certificate.".into())
                } else {
                    Ok(())
                }
            }
        } else if !enable && ours {
            if !found.is_null() && CertDeleteCertificateFromStore(found) == 0 {
                CertCloseStore(store, 0);
                return Err("Cannot remove Ars's integration certificate.".into());
            }
            RegDeleteKeyExW(
                HKEY_LOCAL_MACHINE,
                wide(RECORD).as_ptr(),
                KEY_WOW64_64KEY,
                0,
            );
            Ok(())
        } else {
            Ok(())
        };
        if !found.is_null() && (enable || !ours) {
            CertFreeCertificateContext(found);
        }
        CertCloseStore(store, 0);
        result
    }
}
pub fn owned() -> bool {
    // A read-only probe lets ordinary uninstall avoid an unnecessary administrator prompt.
    unsafe {
        if !available() {
            return false;
        }
        let Ok(cert_len) = u32::try_from(CERT.len()) else {
            return false;
        };
        let cert = CertCreateCertificateContext(
            X509_ASN_ENCODING | PKCS_7_ASN_ENCODING,
            CERT.as_ptr(),
            cert_len,
        );
        if cert.is_null() {
            return false;
        }
        let fingerprints = cert_fingerprints(cert);
        CertFreeCertificateContext(cert);
        let Ok((_, expected_sha256, legacy_sha1)) = fingerprints else {
            return false;
        };
        let mut value = [0u16; 128];
        let mut bytes = (value.len() * 2) as u32;
        let code = RegGetValueW(
            HKEY_LOCAL_MACHINE,
            wide(RECORD).as_ptr(),
            wide("Thumbprint").as_ptr(),
            RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY,
            std::ptr::null_mut(),
            value.as_mut_ptr().cast(),
            &mut bytes,
        );
        if code != 0 || bytes < 2 {
            return false;
        }
        let units = (bytes as usize / 2).min(value.len()).saturating_sub(1);
        let recorded = String::from_utf16_lossy(&value[..units]);
        recorded == expected_sha256 || recorded == legacy_sha1
    }
}
