//! Windows security plumbing for pneumatic-monitor: Windows Credential Manager (read, write,
//! delete generic credentials of the account that runs), machine-scope DPAPI, account SIDs,
//! the dedicated local service account and its logon rights, and reading a secret from the
//! console without echo.
//!
//! On other systems every function returns an error that says it needs Windows.

use anyhow::Result;

/// A generic credential from Credential Manager.
#[derive(Clone)]
pub struct Credential {
    pub user: String,
    pub secret: String,
}

impl std::fmt::Debug for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credential")
            .field("user", &self.user)
            .field("secret", &"***")
            .finish()
    }
}

/// Decode a credential blob. Windows tools (cmdkey, the Credential Manager control panel,
/// PowerShell's CredentialManager module, pneumatic-monitor itself) store the secret as UTF-16LE;
/// some others (Git Credential Manager) store UTF-8. UTF-16 text of Latin characters always
/// has zero bytes and UTF-8 text never does, which tells them apart.
pub fn decode_blob(b: &[u8]) -> String {
    if !b.contains(&0)
        && let Ok(s) = std::str::from_utf8(b)
    {
        return s.to_string();
    }
    if b.len().is_multiple_of(2) {
        let wide: Vec<u16> = b
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        if let Ok(s) = String::from_utf16(&wide)
            && !s.contains('\0')
        {
            return s;
        }
    }
    String::from_utf8_lossy(b).into_owned()
}

#[cfg(not(windows))]
mod imp {
    use super::Credential;
    use anyhow::{Result, bail};

    const NEED: &str = "Windows Credential Manager is only on Windows; use ${env:..} or ${file:..}";

    pub fn cred_read(_target: &str) -> Result<Option<Credential>> {
        bail!(NEED)
    }
    pub fn cred_write(_target: &str, _user: &str, _secret: &str) -> Result<()> {
        bail!(NEED)
    }
    pub fn cred_delete(_target: &str) -> Result<bool> {
        bail!(NEED)
    }
    pub fn protect_machine(_data: &[u8]) -> Result<Vec<u8>> {
        bail!("needs Windows")
    }
    pub fn unprotect(_data: &[u8]) -> Result<Vec<u8>> {
        bail!("needs Windows")
    }
    pub fn current_sid() -> Result<String> {
        bail!("needs Windows")
    }
    pub fn account_sid(_account: &str) -> Result<String> {
        bail!("needs Windows")
    }
    pub fn random_bytes(n: usize) -> Result<Vec<u8>> {
        use std::io::Read;
        let mut b = vec![0u8; n];
        std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
        Ok(b)
    }
    pub fn local_user_exists(_name: &str) -> Result<bool> {
        bail!("needs Windows")
    }
    pub fn create_local_user(_name: &str, _password: &str, _comment: &str) -> Result<()> {
        bail!("needs Windows")
    }
    pub fn delete_local_user(_name: &str) -> Result<bool> {
        bail!("needs Windows")
    }
    pub fn add_rights(_sid: &str, _rights: &[&str]) -> Result<()> {
        bail!("needs Windows")
    }
    pub fn read_secret(prompt: &str) -> Result<String> {
        eprint!("{prompt}");
        let mut s = String::new();
        std::io::stdin().read_line(&mut s)?;
        Ok(s.trim_end_matches(['\r', '\n']).to_string())
    }
}

#[cfg(windows)]
mod imp {
    use super::{Credential, decode_blob};
    use anyhow::{Result, anyhow, bail};
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_NOT_FOUND, GetLastError, HANDLE, LocalFree,
    };
    use windows_sys::Win32::NetworkManagement::NetManagement::{
        NERR_UserNotFound, NetApiBufferFree, NetUserAdd, NetUserDel, NetUserGetInfo,
        UF_DONT_EXPIRE_PASSWD, UF_PASSWD_CANT_CHANGE, UF_SCRIPT, USER_INFO_1, USER_PRIV_USER,
    };
    use windows_sys::Win32::Security::Authentication::Identity::{
        LSA_OBJECT_ATTRIBUTES, LSA_UNICODE_STRING, LsaAddAccountRights, LsaClose,
        LsaNtStatusToWinError, LsaOpenPolicy, POLICY_CREATE_ACCOUNT, POLICY_LOOKUP_NAMES,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSidToSidW,
    };
    use windows_sys::Win32::Security::Credentials::{
        CRED_MAX_CREDENTIAL_BLOB_SIZE, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW,
        CredDeleteW, CredFree, CredReadW, CredWriteW,
    };
    use windows_sys::Win32::Security::Cryptography::{
        BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom, CRYPT_INTEGER_BLOB,
        CRYPTPROTECT_LOCAL_MACHINE, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData,
        CryptUnprotectData,
    };
    use windows_sys::Win32::Security::{
        GetTokenInformation, LookupAccountNameW, PSID, SID_NAME_USE, TOKEN_QUERY, TOKEN_USER,
        TokenUser,
    };
    use windows_sys::Win32::System::Console::{
        ENABLE_ECHO_INPUT, GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE, SetConsoleMode,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Read a NUL-terminated UTF-16 string.
    unsafe fn from_wide(p: *const u16) -> String {
        if p.is_null() {
            return String::new();
        }
        let mut n = 0;
        // SAFETY: the caller passes a NUL-terminated string from Windows.
        unsafe {
            while *p.add(n) != 0 {
                n += 1;
            }
            String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
        }
    }

    fn last_error(what: &str) -> anyhow::Error {
        anyhow!("{what}: {}", std::io::Error::last_os_error())
    }

    pub fn cred_read(target: &str) -> Result<Option<Credential>> {
        let t = wide(target);
        let mut p: *mut CREDENTIALW = null_mut();
        // SAFETY: valid NUL-terminated target; `p` receives a buffer freed with CredFree.
        unsafe {
            if CredReadW(t.as_ptr(), CRED_TYPE_GENERIC, 0, &mut p) == 0 {
                if GetLastError() == ERROR_NOT_FOUND {
                    return Ok(None);
                }
                return Err(last_error(&format!("reading credential {target}")));
            }
            let c = &*p;
            let blob = if c.CredentialBlob.is_null() {
                &[][..]
            } else {
                std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize)
            };
            let out = Credential {
                user: from_wide(c.UserName),
                secret: decode_blob(blob),
            };
            CredFree(p as *const _);
            Ok(Some(out))
        }
    }

    pub fn cred_write(target: &str, user: &str, secret: &str) -> Result<()> {
        let mut blob: Vec<u8> = secret.encode_utf16().flat_map(u16::to_le_bytes).collect();
        if blob.len() > CRED_MAX_CREDENTIAL_BLOB_SIZE as usize {
            bail!(
                "the secret is too long for Credential Manager ({} characters at most)",
                CRED_MAX_CREDENTIAL_BLOB_SIZE / 2
            );
        }
        let mut t = wide(target);
        let mut u = wide(user);
        let mut comment = wide("pneumatic-monitor");
        let c = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: t.as_mut_ptr(),
            Comment: comment.as_mut_ptr(),
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: blob.as_mut_ptr(),
            // this account on this computer only; not roamed to other computers
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            UserName: if user.is_empty() {
                null_mut()
            } else {
                u.as_mut_ptr()
            },
            ..Default::default()
        };
        // SAFETY: every pointer in `c` points into buffers that outlive the call.
        let ok = unsafe { CredWriteW(&c, 0) } != 0;
        blob.iter_mut().for_each(|b| *b = 0);
        if !ok {
            return Err(last_error(&format!("writing credential {target}")));
        }
        Ok(())
    }

    pub fn cred_delete(target: &str) -> Result<bool> {
        let t = wide(target);
        // SAFETY: valid NUL-terminated target.
        unsafe {
            if CredDeleteW(t.as_ptr(), CRED_TYPE_GENERIC, 0) == 0 {
                if GetLastError() == ERROR_NOT_FOUND {
                    return Ok(false);
                }
                return Err(last_error(&format!("deleting credential {target}")));
            }
        }
        Ok(true)
    }

    fn crypt(data: &[u8], protect: bool) -> Result<Vec<u8>> {
        let input = CRYPT_INTEGER_BLOB {
            cbData: data.len() as u32,
            pbData: data.as_ptr() as *mut u8,
        };
        let mut out = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: null_mut(),
        };
        // SAFETY: input points at `data`; `out` is allocated by Windows and freed with LocalFree.
        unsafe {
            let ok = if protect {
                CryptProtectData(
                    &input,
                    null(),
                    null(),
                    null(),
                    null(),
                    CRYPTPROTECT_LOCAL_MACHINE | CRYPTPROTECT_UI_FORBIDDEN,
                    &mut out,
                )
            } else {
                CryptUnprotectData(
                    &input,
                    null_mut(),
                    null(),
                    null(),
                    null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut out,
                )
            };
            if ok == 0 {
                return Err(last_error(if protect {
                    "encrypting with DPAPI"
                } else {
                    "decrypting with DPAPI"
                }));
            }
            let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
            LocalFree(out.pbData as _);
            Ok(v)
        }
    }

    pub fn protect_machine(data: &[u8]) -> Result<Vec<u8>> {
        crypt(data, true)
    }

    pub fn unprotect(data: &[u8]) -> Result<Vec<u8>> {
        crypt(data, false)
    }

    fn sid_to_string(sid: PSID) -> Result<String> {
        let mut s: *mut u16 = null_mut();
        // SAFETY: `sid` is a valid SID; `s` is freed with LocalFree.
        unsafe {
            if ConvertSidToStringSidW(sid, &mut s) == 0 {
                return Err(last_error("converting a SID"));
            }
            let out = from_wide(s);
            LocalFree(s as _);
            Ok(out)
        }
    }

    pub fn current_sid() -> Result<String> {
        // SAFETY: standard token query with a buffer sized by the first call.
        unsafe {
            let mut token: HANDLE = null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return Err(last_error("opening the process token"));
            }
            let mut len = 0u32;
            GetTokenInformation(token, TokenUser, null_mut(), 0, &mut len);
            let mut buf = vec![0u64; (len as usize).div_ceil(8)];
            let ok = GetTokenInformation(token, TokenUser, buf.as_mut_ptr() as _, len, &mut len);
            CloseHandle(token);
            if ok == 0 {
                return Err(last_error("reading the process token"));
            }
            let tu = &*(buf.as_ptr() as *const TOKEN_USER);
            sid_to_string(tu.User.Sid)
        }
    }

    pub fn account_sid(account: &str) -> Result<String> {
        let name = wide(account);
        let (mut sid_len, mut dom_len) = (0u32, 0u32);
        let mut use_: SID_NAME_USE = 0;
        // SAFETY: two-call pattern; buffers are sized by the first call.
        unsafe {
            LookupAccountNameW(
                null(),
                name.as_ptr(),
                null_mut(),
                &mut sid_len,
                null_mut(),
                &mut dom_len,
                &mut use_,
            );
            if sid_len == 0 {
                bail!(
                    "no account named {account:?} on this computer or its domain ({})",
                    std::io::Error::last_os_error()
                );
            }
            let mut sid = vec![0u64; (sid_len as usize).div_ceil(8)];
            let mut dom = vec![0u16; dom_len.max(1) as usize];
            if LookupAccountNameW(
                null(),
                name.as_ptr(),
                sid.as_mut_ptr() as PSID,
                &mut sid_len,
                dom.as_mut_ptr(),
                &mut dom_len,
                &mut use_,
            ) == 0
            {
                return Err(last_error(&format!("looking up account {account:?}")));
            }
            sid_to_string(sid.as_mut_ptr() as PSID)
        }
    }

    pub fn random_bytes(n: usize) -> Result<Vec<u8>> {
        let mut b = vec![0u8; n];
        // SAFETY: writes exactly `n` bytes into `b`.
        let st = unsafe {
            BCryptGenRandom(
                null_mut(),
                b.as_mut_ptr(),
                n as u32,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        if st != 0 {
            bail!("BCryptGenRandom failed (NTSTATUS {st:#x})");
        }
        Ok(b)
    }

    pub fn local_user_exists(name: &str) -> Result<bool> {
        let n = wide(name);
        let mut buf: *mut u8 = null_mut();
        // SAFETY: level 0 query; the buffer is freed with NetApiBufferFree.
        let rc = unsafe { NetUserGetInfo(null(), n.as_ptr(), 0, &mut buf) };
        if !buf.is_null() {
            unsafe { NetApiBufferFree(buf as _) };
        }
        match rc {
            0 => Ok(true),
            e if e == NERR_UserNotFound => Ok(false),
            e => bail!(
                "looking up local user {name}: {}",
                std::io::Error::from_raw_os_error(e as i32)
            ),
        }
    }

    pub fn create_local_user(name: &str, password: &str, comment: &str) -> Result<()> {
        let mut n = wide(name);
        let mut p = wide(password);
        let mut c = wide(comment);
        let info = USER_INFO_1 {
            usri1_name: n.as_mut_ptr(),
            usri1_password: p.as_mut_ptr(),
            usri1_password_age: 0,
            usri1_priv: USER_PRIV_USER,
            usri1_home_dir: null_mut(),
            usri1_comment: c.as_mut_ptr(),
            usri1_flags: UF_SCRIPT | UF_DONT_EXPIRE_PASSWD | UF_PASSWD_CANT_CHANGE,
            usri1_script_path: null_mut(),
        };
        let mut parm = 0u32;
        // SAFETY: level 1 structure whose strings outlive the call.
        let rc = unsafe { NetUserAdd(null(), 1, &info as *const _ as *const u8, &mut parm) };
        p.iter_mut().for_each(|x| *x = 0);
        if rc != 0 {
            bail!(
                "creating local user {name}: {} (NetUserAdd {rc}, field {parm}){}",
                std::io::Error::from_raw_os_error(rc as i32),
                if rc == 2245 {
                    "; the password policy refused the generated password"
                } else {
                    ""
                }
            );
        }
        Ok(())
    }

    pub fn delete_local_user(name: &str) -> Result<bool> {
        let n = wide(name);
        // SAFETY: valid NUL-terminated name.
        match unsafe { NetUserDel(null(), n.as_ptr()) } {
            0 => Ok(true),
            e if e == NERR_UserNotFound => Ok(false),
            e => bail!(
                "deleting local user {name}: {}",
                std::io::Error::from_raw_os_error(e as i32)
            ),
        }
    }

    /// Grant user rights such as `SeBatchLogonRight` to a SID.
    pub fn add_rights(sid: &str, rights: &[&str]) -> Result<()> {
        let s = wide(sid);
        let mut psid: PSID = null_mut();
        // SAFETY: standard LSA policy calls; the SID is freed with LocalFree.
        unsafe {
            if ConvertStringSidToSidW(s.as_ptr(), &mut psid) == 0 {
                return Err(last_error("parsing a SID"));
            }
            let attrs = LSA_OBJECT_ATTRIBUTES {
                Length: std::mem::size_of::<LSA_OBJECT_ATTRIBUTES>() as u32,
                RootDirectory: null_mut(),
                ObjectName: null_mut(),
                Attributes: 0,
                SecurityDescriptor: null_mut(),
                SecurityQualityOfService: null_mut(),
            };
            let mut policy = 0isize;
            let st = LsaOpenPolicy(
                null(),
                &attrs,
                (POLICY_CREATE_ACCOUNT | POLICY_LOOKUP_NAMES) as u32,
                &mut policy,
            );
            if st != 0 {
                LocalFree(psid as _);
                bail!(
                    "opening the local security policy: {}",
                    std::io::Error::from_raw_os_error(LsaNtStatusToWinError(st) as i32)
                );
            }
            let mut bufs: Vec<Vec<u16>> =
                rights.iter().map(|r| r.encode_utf16().collect()).collect();
            let strs: Vec<LSA_UNICODE_STRING> = bufs
                .iter_mut()
                .map(|b| LSA_UNICODE_STRING {
                    Length: (b.len() * 2) as u16,
                    MaximumLength: (b.len() * 2) as u16,
                    Buffer: b.as_mut_ptr(),
                })
                .collect();
            let st = LsaAddAccountRights(policy, psid, strs.as_ptr(), strs.len() as u32);
            LsaClose(policy);
            LocalFree(psid as _);
            if st != 0 {
                bail!(
                    "granting {}: {}",
                    rights.join(", "),
                    std::io::Error::from_raw_os_error(LsaNtStatusToWinError(st) as i32)
                );
            }
        }
        Ok(())
    }

    /// Read one line from the console without echoing it (or from stdin when redirected).
    pub fn read_secret(prompt: &str) -> Result<String> {
        eprint!("{prompt}");
        // SAFETY: console mode calls on the process's own stdin handle.
        let restore = unsafe {
            let h = GetStdHandle(STD_INPUT_HANDLE);
            let mut mode = 0u32;
            if GetConsoleMode(h, &mut mode) != 0 {
                SetConsoleMode(h, mode & !ENABLE_ECHO_INPUT);
                Some((h, mode))
            } else {
                None
            }
        };
        let mut s = String::new();
        let r = std::io::stdin().read_line(&mut s);
        if let Some((h, mode)) = restore {
            // SAFETY: puts back the mode read above.
            unsafe { SetConsoleMode(h, mode) };
            eprintln!();
        }
        r?;
        Ok(s.trim_end_matches(['\r', '\n']).to_string())
    }
}

pub use imp::*;

/// A random password for the dedicated local account: 32 characters from every class, so it
/// meets any complexity policy. Never shown or stored; the task scheduler keeps it.
pub fn random_password() -> Result<String> {
    const SETS: [&[u8]; 4] = [
        b"ABCDEFGHJKLMNPQRSTUVWXYZ",
        b"abcdefghijkmnopqrstuvwxyz",
        b"23456789",
        b"!#%+-=?@^_~",
    ];
    let all: Vec<u8> = SETS.concat();
    let r = random_bytes(64)?;
    let mut p: Vec<u8> = (0..4)
        .map(|i| SETS[i][r[i] as usize % SETS[i].len()])
        .collect();
    p.extend(r[4..32].iter().map(|b| all[*b as usize % all.len()]));
    // shuffle so the class characters are not always first
    for i in (1..p.len()).rev() {
        let j = r[32 + (i % 32)] as usize % (i + 1);
        p.swap(i, j);
    }
    Ok(String::from_utf8(p).expect("ascii"))
}

/// Read a credential, with a message naming the account when it is missing.
pub fn read_required(target: &str) -> Result<Credential> {
    match cred_read(target)? {
        Some(c) => Ok(c),
        None => anyhow::bail!(
            "no credential {target:?} in Windows Credential Manager for this account \
             (store it with: pneumatic-monitor credential set {target}{})",
            if cfg!(windows) { " --for-task" } else { "" }
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blobs_decode() {
        let utf16: Vec<u8> = "pässwörd"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(decode_blob(&utf16), "pässwörd");
        assert_eq!(decode_blob(b"abc"), "abc");
        assert_eq!(decode_blob(b"abcd"), "abcd");
        assert_eq!(decode_blob("héllo".as_bytes()), "héllo");
        let utf16: Vec<u8> = "abcd".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(decode_blob(&utf16), "abcd");
    }

    #[test]
    fn passwords_are_strong() {
        let p = random_password().unwrap();
        assert_eq!(p.len(), 32);
        assert!(p.bytes().any(|c| c.is_ascii_uppercase()));
        assert!(p.bytes().any(|c| c.is_ascii_lowercase()));
        assert!(p.bytes().any(|c| c.is_ascii_digit()));
        assert!(p.bytes().any(|c| !c.is_ascii_alphanumeric()));
        assert_ne!(p, random_password().unwrap());
    }

    #[cfg(windows)]
    #[test]
    fn credential_round_trip() {
        let target = format!("pneumatic-monitor-test/{}", std::process::id());
        cred_write(&target, "svc-reader", "s3cret-ä").unwrap();
        let c = cred_read(&target).unwrap().unwrap();
        assert_eq!(
            (c.user.as_str(), c.secret.as_str()),
            ("svc-reader", "s3cret-ä")
        );
        assert!(format!("{c:?}").contains("***"));
        assert!(cred_delete(&target).unwrap());
        assert!(cred_read(&target).unwrap().is_none());
        assert!(!cred_delete(&target).unwrap());
    }

    #[cfg(windows)]
    #[test]
    fn dpapi_and_sids() {
        let enc = protect_machine(b"secret").unwrap();
        assert_ne!(enc, b"secret");
        assert_eq!(unprotect(&enc).unwrap(), b"secret");
        assert!(current_sid().unwrap().starts_with("S-1-5-"));
        assert_eq!(account_sid("NT AUTHORITY\\SYSTEM").unwrap(), "S-1-5-18");
        assert_eq!(
            account_sid("NT AUTHORITY\\NETWORK SERVICE").unwrap(),
            "S-1-5-20"
        );
    }
}
