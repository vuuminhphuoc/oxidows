//! Who signed a program, asked from Windows (what Properties > Digital Signatures shows). The file
//! is only read, and nothing goes over the network: no revocation lists are fetched, and neither are
//! root certificates, which Windows otherwise downloads when a program first needs one. So an honest
//! signature can come back as "can't confirm" on a PC that hasn't met its root yet.

use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::ptr::null_mut;

use explorer_core::origin::Signature;
use windows_sys::Win32::Foundation::{
    CERT_E_CHAINING, CERT_E_EXPIRED, CERT_E_REVOKED, CERT_E_UNTRUSTEDROOT, HANDLE, TRUST_E_BAD_DIGEST,
    TRUST_E_EXPLICIT_DISTRUST, TRUST_E_NOSIGNATURE, TRUST_E_PROVIDER_UNKNOWN, TRUST_E_SUBJECT_FORM_UNKNOWN,
    TRUST_E_SUBJECT_NOT_TRUSTED,
};
use windows_sys::Win32::Security::Cryptography::Catalog::{
    CATALOG_INFO, CryptCATAdminAcquireContext2, CryptCATAdminCalcHashFromFileHandle2, CryptCATAdminEnumCatalogFromHash,
    CryptCATAdminReleaseCatalogContext, CryptCATAdminReleaseContext, CryptCATCatalogInfoFromContext,
};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_SHA256_ALGORITHM, CERT_NAME_SIMPLE_DISPLAY_TYPE, CertGetNameStringW,
};
use windows_sys::Win32::Security::WinTrust::{
    WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_DATA_0, WINTRUST_FILE_INFO,
    WTD_CACHE_ONLY_URL_RETRIEVAL, WTD_CHOICE_FILE, WTD_REVOCATION_CHECK_NONE, WTD_REVOKE_NONE, WTD_STATEACTION_CLOSE,
    WTD_STATEACTION_VERIFY, WTD_UI_NONE, WTHelperGetProvCertFromChain, WTHelperGetProvSignerFromChain,
    WTHelperProvDataFromStateData, WinVerifyTrust,
};

use crate::windows::wide;

pub fn signature(path: &Path) -> io::Result<Signature> {
    // Opened here with every kind of sharing, so the file can be renamed or deleted meanwhile.
    let file = File::open(path)?;
    match embedded(path.as_os_str(), &file)? {
        // Most of Windows' own programs are signed through a catalog file, not in themselves.
        Signature::None => Ok(match catalog_of(&file) {
            Some(cat) => match embedded(&cat, &File::open(&cat)?)? {
                Signature::None => Signature::None,
                found => found,
            },
            None => Signature::None,
        }),
        found => Ok(found),
    }
}

/// The signature in the file itself.
fn embedded(path: &OsStr, file: &File) -> io::Result<Signature> {
    let name = wide(path);
    let mut info = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: name.as_ptr(),
        hFile: file.as_raw_handle() as HANDLE,
        pgKnownSubject: null_mut(),
    };
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        pPolicyCallbackData: null_mut(),
        pSIPClientData: null_mut(),
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut info },
        dwStateAction: WTD_STATEACTION_VERIFY,
        hWVTStateData: null_mut(),
        pwszURLReference: null_mut(),
        dwProvFlags: WTD_REVOCATION_CHECK_NONE | WTD_CACHE_ONLY_URL_RETRIEVAL,
        dwUIContext: 0,
        pSignatureSettings: null_mut(),
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    // SAFETY: `data` points to `info`, and `info` to `name` and the open file; all outlive both
    // calls. The state made by the first call is read only between the two, and freed by the second.
    let (code, who) = unsafe {
        let code = WinVerifyTrust(null_mut(), &mut action, (&raw mut data).cast());
        let who = signer(data.hWVTStateData);
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        WinVerifyTrust(null_mut(), &mut action, (&raw mut data).cast());
        (code, who)
    };
    Ok(match code {
        0 => Signature::Signed(who),
        TRUST_E_NOSIGNATURE | TRUST_E_SUBJECT_FORM_UNKNOWN | TRUST_E_PROVIDER_UNKNOWN => Signature::None,
        TRUST_E_BAD_DIGEST => Signature::Changed,
        CERT_E_EXPIRED => Signature::Expired(who),
        CERT_E_REVOKED | TRUST_E_EXPLICIT_DISTRUST => Signature::Revoked(who),
        CERT_E_UNTRUSTEDROOT | CERT_E_CHAINING | TRUST_E_SUBJECT_NOT_TRUSTED => Signature::Unconfirmed(who),
        other => return Err(io::Error::from_raw_os_error(other)),
    })
}

/// The name on the signer's certificate; empty when there is none.
///
/// # Safety
/// `state` is null or the state of a `WinVerifyTrust` call that hasn't been closed yet.
unsafe fn signer(state: HANDLE) -> String {
    if state.is_null() {
        return String::new();
    }
    // SAFETY: each pointer comes from the call before it, is checked, and lives as long as `state`.
    unsafe {
        let provider = WTHelperProvDataFromStateData(state);
        if provider.is_null() {
            return String::new();
        }
        let signer = WTHelperGetProvSignerFromChain(provider, 0, 0, 0);
        if signer.is_null() {
            return String::new();
        }
        let cert = WTHelperGetProvCertFromChain(signer, 0);
        if cert.is_null() || (*cert).pCert.is_null() {
            return String::new();
        }
        let mut name = [0u16; 256];
        // The length counts the closing zero.
        let n = CertGetNameStringW(
            (*cert).pCert,
            CERT_NAME_SIMPLE_DISPLAY_TYPE,
            0,
            std::ptr::null(),
            name.as_mut_ptr(),
            name.len() as u32,
        );
        String::from_utf16_lossy(&name[..(n as usize).saturating_sub(1).min(name.len())])
    }
}

/// Frees the catalog database handle.
struct Catalogs(isize);

impl Drop for Catalogs {
    fn drop(&mut self) {
        // SAFETY: a handle from `CryptCATAdminAcquireContext2`, released once.
        unsafe { CryptCATAdminReleaseContext(self.0, 0) };
    }
}

/// The installed catalog that lists this file by its hash.
fn catalog_of(file: &File) -> Option<std::ffi::OsString> {
    use std::os::windows::ffi::OsStringExt;
    let mut admin = 0isize;
    // SAFETY: an out-pointer to a local; no subsystem and no policy.
    if unsafe {
        CryptCATAdminAcquireContext2(&mut admin, std::ptr::null(), BCRYPT_SHA256_ALGORITHM, std::ptr::null(), 0)
    } == 0
    {
        return None;
    }
    let admin = Catalogs(admin);
    let mut hash = [0u8; 64];
    let mut len = hash.len() as u32;
    // SAFETY: `len` says how large `hash` is; the file is open for reading.
    if unsafe {
        CryptCATAdminCalcHashFromFileHandle2(admin.0, file.as_raw_handle() as HANDLE, &mut len, hash.as_mut_ptr(), 0)
    } == 0
    {
        return None;
    }
    // SAFETY: the hash and its length from above; the found catalog is released before `admin`.
    unsafe {
        let found = CryptCATAdminEnumCatalogFromHash(admin.0, hash.as_mut_ptr(), len, 0, null_mut());
        if found == 0 {
            return None;
        }
        let mut info = CATALOG_INFO { cbStruct: size_of::<CATALOG_INFO>() as u32, wszCatalogFile: [0; 260] };
        let ok = CryptCATCatalogInfoFromContext(found, &mut info, 0) != 0;
        CryptCATAdminReleaseCatalogContext(admin.0, found, 0);
        let n = info.wszCatalogFile.iter().position(|&c| c == 0).unwrap_or(info.wszCatalogFile.len());
        ok.then(|| std::ffi::OsString::from_wide(&info.wszCatalogFile[..n]))
    }
}
