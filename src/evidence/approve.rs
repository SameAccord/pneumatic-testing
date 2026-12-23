//! Signed approvals of an evidence package.
//!
//! An approval record says who (name, role) did what (`meaning`: reviewed, approved, rejected
//! ...) to which package (its id and the SHA-256 of its `manifest.json`), when, with an optional
//! comment, and carries an Ed25519 signature over all of that made with the approver's own key.
//! Records are appended to `approvals.jsonl` in the package folder; [`check`] verifies each one.
//!
//! Keys: [`generate`] makes an Ed25519 key pair and [`KeyFile::save`] writes it. On Windows the
//! private key is encrypted with DPAPI for the signed-in Windows account, so the file is useless
//! to another account or on another machine (and a password reset by an administrator loses it:
//! make a new key then). Elsewhere it is written unencrypted with owner-only permissions. The
//! public key goes into a trusted-keys file kept under change control, which `verify` checks
//! approvals against: without one, a valid signature only shows the record was not changed since
//! signing, not who signed it.
//!
//! This is not by itself a 21 CFR Part 11 electronic-signature system; see
//! docs/validation-evidence.md for what an organisation still has to provide.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use base64::Engine as _;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};

use super::package::{self, APPROVALS, MANIFEST};
use super::{Operator, TOOL_VERSION, hex, now, sha256_hex, unhex};

pub const KEY_FORMAT: &str = "pneumatic-signing-key/1";
pub const APPROVAL_FORMAT: &str = "pneumatic-approval/1";

/// A signing key on disk.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeyFile {
    pub format: String,
    pub algorithm: String,
    /// The approver's name, as it will appear on approvals.
    pub name: String,
    /// First 16 hex digits of the SHA-256 of the public key.
    pub key_id: String,
    pub public_key: String,
    /// `dpapi-user` (Windows, bound to the account that made it) or `none`.
    pub protection: String,
    /// The 32-byte private seed, base64, encrypted as `protection` says.
    pub secret: String,
    pub created_at: String,
    /// The account that made the key (`DOMAIN\user`).
    pub created_by: String,
}

fn key_id(public: &[u8]) -> String {
    sha256_hex(public)[..16].to_string()
}

/// A new key pair for `name`. Call [`KeyFile::save`] to write it.
pub fn generate(name: &str) -> Result<(KeyFile, SigningKey)> {
    let name = name.trim();
    if name.is_empty() {
        bail!("the key needs the approver's name");
    }
    let seed: [u8; 32] = os_random(32)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("random source returned the wrong length"))?;
    let sk = SigningKey::from_bytes(&seed);
    let public = sk.verifying_key().to_bytes();
    Ok((
        KeyFile {
            format: KEY_FORMAT.into(),
            algorithm: "ed25519".into(),
            name: name.into(),
            key_id: key_id(&public),
            public_key: hex(&public),
            protection: String::new(),
            secret: String::new(),
            created_at: now(),
            created_by: Operator::current().account(),
        },
        sk,
    ))
}

impl KeyFile {
    /// Write the key. `protect`: encrypt the private key with DPAPI for the current Windows
    /// account (Windows only; elsewhere it fails, pass `false`). Refuses to overwrite a file.
    pub fn save(&self, sk: &SigningKey, path: &Path, protect: bool) -> Result<()> {
        let mut k = self.clone();
        let seed = sk.to_bytes();
        let b64 = base64::engine::general_purpose::STANDARD;
        if protect {
            k.protection = "dpapi-user".into();
            k.secret = b64.encode(dpapi::protect(&seed)?);
        } else {
            k.protection = "none".into();
            k.secret = b64.encode(seed);
        }
        let json = serde_json::to_vec_pretty(&k)?;
        if let Some(d) = path.parent()
            && !d.as_os_str().is_empty()
        {
            std::fs::create_dir_all(d)?;
        }
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        let mut f = o
            .open(path)
            .with_context(|| format!("creating {} (it must not exist yet)", path.display()))?;
        std::io::Write::write_all(&mut f, &json)?;
        Ok(())
    }

    /// Read a key file and unlock its private key.
    pub fn load(path: &Path) -> Result<(KeyFile, SigningKey)> {
        let k: KeyFile = serde_json::from_slice(
            &std::fs::read(path).with_context(|| format!("reading key {}", path.display()))?,
        )
        .with_context(|| format!("{} is not a signing key file", path.display()))?;
        if k.format != KEY_FORMAT || k.algorithm != "ed25519" {
            bail!("{}: unsupported key format", path.display());
        }
        let raw = base64::engine::general_purpose::STANDARD
            .decode(k.secret.trim())
            .context("key secret is not base64")?;
        let seed = match k.protection.as_str() {
            "dpapi-user" => dpapi::unprotect(&raw).context(
                "the key is encrypted for another Windows account or machine (DPAPI): sign in as the account that made it",
            )?,
            "none" => raw,
            p => bail!("unknown key protection {p}"),
        };
        let seed: [u8; 32] = seed
            .try_into()
            .map_err(|_| anyhow::anyhow!("key secret has the wrong length"))?;
        let sk = SigningKey::from_bytes(&seed);
        if hex(&sk.verifying_key().to_bytes()) != k.public_key {
            bail!("{}: private and public key do not match", path.display());
        }
        Ok((k, sk))
    }

    /// The line to add to a trusted-keys file.
    pub fn trusted_line(&self) -> String {
        format!("{} {}", self.public_key, self.name)
    }
}

/// Public keys allowed to approve, with the name each belongs to. File format, one per line:
/// `<64 hex digits of the public key> <name>`; `#` starts a comment. Keep it under change
/// control: whoever can edit it decides whose signatures count.
#[derive(Debug, Clone, Default)]
pub struct TrustedKeys {
    pub keys: Vec<(String, String)>,
}

impl TrustedKeys {
    pub fn parse(text: &str) -> Result<Self> {
        let mut keys = Vec::new();
        for (i, line) in text.lines().enumerate() {
            let line = line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let (k, name) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
            let kb = unhex(k).with_context(|| format!("trusted keys line {}", i + 1))?;
            if kb.len() != 32 {
                bail!("trusted keys line {}: a public key is 64 hex digits", i + 1);
            }
            keys.push((k.to_ascii_lowercase(), name.trim().to_string()));
        }
        Ok(Self { keys })
    }
    pub fn load(path: &Path) -> Result<Self> {
        Self::parse(
            &std::fs::read_to_string(path)
                .with_context(|| format!("reading trusted keys {}", path.display()))?,
        )
    }
    fn name_of(&self, public: &str) -> Option<&str> {
        self.keys
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(public))
            .map(|(_, n)| n.as_str())
    }
}

/// One approval record (a line of `approvals.jsonl`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approval {
    pub format: String,
    pub package_id: String,
    pub manifest_sha256: String,
    pub name: String,
    pub role: String,
    /// What the signature means: `reviewed`, `approved`, `rejected`, ...
    pub meaning: String,
    pub timestamp: String,
    #[serde(default)]
    pub comment: String,
    /// The operating-system account signed in when signing, and the machine.
    pub signed_in_as: String,
    pub machine: String,
    pub tool_version: String,
    pub key_id: String,
    pub public_key: String,
    /// Ed25519 signature (hex) over [`Approval::signed_bytes`].
    pub signature: String,
}

impl Approval {
    /// The exact bytes signed: every field but the signature, one `key=value` per line in a
    /// fixed order, with `\` and line breaks escaped.
    pub fn signed_bytes(&self) -> Vec<u8> {
        let esc = |s: &str| {
            s.replace('\\', "\\\\")
                .replace('\n', "\\n")
                .replace('\r', "\\r")
        };
        let fields = [
            ("format", &self.format),
            ("package_id", &self.package_id),
            ("manifest_sha256", &self.manifest_sha256),
            ("name", &self.name),
            ("role", &self.role),
            ("meaning", &self.meaning),
            ("timestamp", &self.timestamp),
            ("comment", &self.comment),
            ("signed_in_as", &self.signed_in_as),
            ("machine", &self.machine),
            ("tool_version", &self.tool_version),
            ("key_id", &self.key_id),
            ("public_key", &self.public_key),
        ];
        let mut s = String::new();
        for (k, v) in fields {
            s.push_str(k);
            s.push('=');
            s.push_str(&esc(v));
            s.push('\n');
        }
        s.into_bytes()
    }
}

/// What to sign.
#[derive(Debug, Clone, Default)]
pub struct ApproveOptions {
    pub key: PathBuf,
    pub role: String,
    pub meaning: String,
    pub comment: String,
    /// When given, must equal the name in the key file.
    pub name: Option<String>,
}

/// Verify the package folder, then append a signed approval to its `approvals.jsonl` (and
/// rebuild `<id>.zip` next to the folder when there is one). Refuses a package that does not
/// verify.
pub fn approve(package_dir: &Path, opts: &ApproveOptions) -> Result<Approval> {
    let meaning = opts.meaning.trim().to_ascii_lowercase();
    if meaning.is_empty() {
        bail!("say what the signature means: --meaning reviewed|approved|rejected|...");
    }
    if opts.role.trim().is_empty() {
        bail!("--role is required (for example \"QA reviewer\")");
    }
    let (key, sk) = KeyFile::load(&opts.key)?;
    if let Some(n) = &opts.name
        && n.trim() != key.name
    {
        bail!(
            "--name {n} differs from the name in the key file ({}): approvals carry the key's name",
            key.name
        );
    }
    let manifest_path = package_dir.join(MANIFEST);
    if !manifest_path.is_file() {
        bail!(
            "{} is not an evidence package folder (no {MANIFEST})",
            package_dir.display()
        );
    }
    let report = package::verify(package_dir, &package::VerifyOptions::default())?;
    if !report.ok() {
        let lines: Vec<String> = report.findings.iter().map(|f| f.to_string()).collect();
        bail!(
            "the package does not verify, so it cannot be approved:\n{}",
            lines.join("\n")
        );
    }
    let bytes = std::fs::read(&manifest_path)?;
    let man: package::Manifest = serde_json::from_slice(&bytes)?;
    let op = Operator::current();
    let public = sk.verifying_key().to_bytes();
    let mut a = Approval {
        format: APPROVAL_FORMAT.into(),
        package_id: man.package_id.clone(),
        manifest_sha256: sha256_hex(&bytes),
        name: key.name.clone(),
        role: opts.role.trim().into(),
        meaning,
        timestamp: now(),
        comment: super::mask(opts.comment.trim()),
        signed_in_as: op.account(),
        machine: op.machine,
        tool_version: TOOL_VERSION.into(),
        key_id: key_id(&public),
        public_key: hex(&public),
        signature: String::new(),
    };
    a.signature = hex(&sk.sign(&a.signed_bytes()).to_bytes());
    let mut line = serde_json::to_string(&a)?;
    line.push('\n');
    let path = package_dir.join(APPROVALS);
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    std::io::Write::write_all(&mut f, line.as_bytes())?;
    drop(f);
    if let Some(parent) = package_dir.parent() {
        let zip = parent.join(format!("{}.zip", man.package_id));
        if zip.is_file() {
            package::write_package_zip(package_dir, &man.package_id, &zip)?;
        }
    }
    Ok(a)
}

/// The result of checking one approval.
#[derive(Debug, Clone, Serialize)]
pub struct ApprovalCheck {
    pub name: String,
    pub role: String,
    pub meaning: String,
    pub timestamp: String,
    pub key_id: String,
    pub signature_valid: bool,
    /// `Some(true)` when the key is in the trusted-keys file under the same name; `None` when
    /// no trusted-keys file was given.
    pub trusted: Option<bool>,
    pub problems: Vec<String>,
    pub warnings: Vec<String>,
}

/// Check an approval's signature, that it is bound to this package's manifest, and (with
/// `trusted`) that its key belongs to the named person.
pub fn check(
    a: &Approval,
    package_id: &str,
    manifest_sha256: &str,
    trusted: Option<&TrustedKeys>,
) -> ApprovalCheck {
    let mut problems = Vec::new();
    let mut warnings = Vec::new();
    let valid = (|| -> Result<()> {
        let pk: [u8; 32] = unhex(&a.public_key)?
            .try_into()
            .map_err(|_| anyhow::anyhow!("public key has the wrong length"))?;
        let sig: [u8; 64] = unhex(&a.signature)?
            .try_into()
            .map_err(|_| anyhow::anyhow!("signature has the wrong length"))?;
        let vk = VerifyingKey::from_bytes(&pk).map_err(|e| anyhow::anyhow!("{e}"))?;
        vk.verify_strict(&a.signed_bytes(), &Signature::from_bytes(&sig))
            .map_err(|_| anyhow::anyhow!("signature does not match the record"))?;
        if key_id(&pk) != a.key_id {
            bail!("key id does not match the public key");
        }
        Ok(())
    })();
    let signature_valid = valid.is_ok();
    if let Err(e) = valid {
        problems.push(format!(
            "approval by {} ({}): {e:#}: the record was changed after signing",
            a.name, a.meaning
        ));
    }
    if a.format != APPROVAL_FORMAT {
        warnings.push(format!("approval format {}", a.format));
    }
    if a.package_id != package_id {
        problems.push(format!(
            "approval by {} is for package {}, not {package_id}",
            a.name, a.package_id
        ));
    }
    if !a.manifest_sha256.eq_ignore_ascii_case(manifest_sha256) {
        problems.push(format!(
            "approval by {} was given for manifest {}, but the manifest is now {manifest_sha256}: the package changed after approval",
            a.name, a.manifest_sha256
        ));
    }
    let trusted_ok = trusted.map(|t| match t.name_of(&a.public_key) {
        Some(n) if n == a.name => true,
        Some(n) => {
            problems.push(format!(
                "approval signed with the key of {n}, but names {}",
                a.name
            ));
            false
        }
        None => {
            problems.push(format!(
                "approval by {}: key {} is not in the trusted keys",
                a.name, a.key_id
            ));
            false
        }
    });
    if trusted.is_none() {
        warnings.push(format!(
            "approval by {} ({}): signature checked, but not who signed it (pass --trusted-keys)",
            a.name, a.meaning
        ));
    }
    ApprovalCheck {
        name: a.name.clone(),
        role: a.role.clone(),
        meaning: a.meaning.clone(),
        timestamp: a.timestamp.clone(),
        key_id: a.key_id.clone(),
        signature_valid,
        trusted: trusted_ok,
        problems,
        warnings,
    }
}

/// Bytes from the operating system's random source.
fn os_random(n: usize) -> Result<Vec<u8>> {
    #[cfg(windows)]
    {
        use std::ptr::null_mut;
        use windows_sys::Win32::Security::Cryptography::{
            BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
        };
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
    #[cfg(not(windows))]
    {
        use std::io::Read;
        let mut b = vec![0u8; n];
        std::fs::File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut b))
            .context("reading /dev/urandom")?;
        Ok(b)
    }
}

#[cfg(windows)]
mod dpapi {
    use std::ptr::{null, null_mut};

    use anyhow::{Result, bail};
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };

    const ENTROPY: &[u8] = b"pneumatic-evidence signing key";

    fn crypt(data: &[u8], protect: bool) -> Result<Vec<u8>> {
        let input = CRYPT_INTEGER_BLOB {
            cbData: data.len() as u32,
            pbData: data.as_ptr() as *mut u8,
        };
        let entropy = CRYPT_INTEGER_BLOB {
            cbData: ENTROPY.len() as u32,
            pbData: ENTROPY.as_ptr() as *mut u8,
        };
        let mut out = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: null_mut(),
        };
        // SAFETY: `input` and `entropy` point at live slices that DPAPI only reads; `out` is
        // allocated by Windows and freed with LocalFree after copying.
        unsafe {
            let ok = if protect {
                CryptProtectData(
                    &input,
                    null(),
                    &entropy,
                    null(),
                    null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut out,
                )
            } else {
                CryptUnprotectData(
                    &input,
                    null_mut(),
                    &entropy,
                    null(),
                    null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut out,
                )
            };
            if ok == 0 {
                bail!(
                    "DPAPI {} failed: {}",
                    if protect { "encryption" } else { "decryption" },
                    std::io::Error::last_os_error()
                );
            }
            let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
            LocalFree(out.pbData as _);
            Ok(v)
        }
    }

    pub fn protect(data: &[u8]) -> Result<Vec<u8>> {
        crypt(data, true)
    }
    pub fn unprotect(data: &[u8]) -> Result<Vec<u8>> {
        crypt(data, false)
    }
}

#[cfg(not(windows))]
mod dpapi {
    use anyhow::{Result, bail};
    pub fn protect(_: &[u8]) -> Result<Vec<u8>> {
        bail!("DPAPI key protection needs Windows: use --no-protect and keep the file private")
    }
    pub fn unprotect(_: &[u8]) -> Result<Vec<u8>> {
        bail!(
            "this key is DPAPI-encrypted and can only be used on the Windows account that made it"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evidence::package::tests::{opts, sample_results, scratch};
    use crate::evidence::package::{VerifyOptions, create, verify};

    #[test]
    fn approve_verify_and_tamper() {
        let dir = scratch("approve");
        let rd = sample_results(&dir);
        let o = opts(&dir, &rd);
        let p1 = create(&o).unwrap();

        let (kf, sk) = generate("Dana Reviewer").unwrap();
        let key = dir.join("keys/dana.json");
        let protect = cfg!(windows);
        kf.save(&sk, &key, protect).unwrap();
        assert!(kf.save(&sk, &key, protect).is_err(), "must not overwrite");
        let saved = std::fs::read_to_string(&key).unwrap();
        if protect {
            // the raw seed is not in the file
            let raw = base64::engine::general_purpose::STANDARD.encode(sk.to_bytes());
            assert!(!saved.contains(&raw));
        }
        let (loaded, sk2) = KeyFile::load(&key).unwrap();
        assert_eq!(sk2.to_bytes(), sk.to_bytes());
        let trusted = TrustedKeys::parse(&format!("# QA\n{}\n", loaded.trusted_line())).unwrap();

        let a = approve(
            &p1.dir,
            &ApproveOptions {
                key: key.clone(),
                role: "QA lead".into(),
                meaning: "Approved".into(),
                comment: "OQ run 4 reviewed; SSN 123-45-6789 is test data".into(),
                name: None,
            },
        )
        .unwrap();
        assert_eq!(a.meaning, "approved");
        assert_eq!(a.manifest_sha256, p1.manifest_sha256);
        assert!(!a.comment.contains("123-45-6789"));
        let wrong_name = approve(
            &p1.dir,
            &ApproveOptions {
                key: key.clone(),
                role: "QA".into(),
                meaning: "reviewed".into(),
                name: Some("Somebody Else".into()),
                ..Default::default()
            },
        );
        assert!(wrong_name.is_err());

        let ev = dir.join("evidence");
        let vo = VerifyOptions {
            trusted: Some(trusted.clone()),
            ..Default::default()
        };
        let r = verify(&ev, &vo).unwrap();
        assert!(r.ok(), "{:#?}", r.findings);
        assert_eq!(r.packages[0].approvals.len(), 1);
        assert_eq!(r.packages[0].approvals[0].trusted, Some(true));
        // the zip was rebuilt with the approval and still matches
        assert!(
            !r.findings
                .iter()
                .any(|f| f.what.contains("differs from the folder's approvals"))
        );
        // without a trusted-keys file: valid, with a warning
        let r = verify(&ev, &VerifyOptions::default()).unwrap();
        assert!(r.ok());
        assert!(
            r.findings
                .iter()
                .any(|f| f.what.contains("not who signed it"))
        );
        // an untrusted key
        let (other, osk) = generate("Mallory").unwrap();
        let okey = dir.join("keys/m.json");
        other.save(&osk, &okey, false).unwrap();
        approve(
            &p1.dir,
            &ApproveOptions {
                key: okey,
                role: "QA".into(),
                meaning: "approved".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let r = verify(&ev, &vo).unwrap();
        assert!(
            r.findings
                .iter()
                .any(|f| f.what.contains("not in the trusted keys")),
            "{:#?}",
            r.findings
        );

        // edit the first approval's meaning: signature fails
        let path = p1.dir.join(APPROVALS);
        let text = std::fs::read_to_string(&path).unwrap();
        let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
        lines[0] = lines[0].replace("\"approved\"", "\"rejected\"");
        std::fs::write(&path, lines.join("\n") + "\n").unwrap();
        let r = verify(&p1.dir, &vo).unwrap();
        assert!(
            r.findings
                .iter()
                .any(|f| f.what.contains("changed after signing")),
            "{:#?}",
            r.findings
        );
        // remove approvals once a later package recorded them: the chain notices
        std::fs::write(&path, &text).unwrap();
        let _p2 = create(&o).unwrap();
        std::fs::write(&path, "").unwrap();
        let r = verify(&ev, &vo).unwrap();
        assert!(
            r.findings
                .iter()
                .any(|f| f.what.contains("were removed or edited")),
            "{:#?}",
            r.findings
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn approval_bound_to_manifest() {
        let (kf, sk) = generate("A").unwrap();
        let mut a = Approval {
            format: APPROVAL_FORMAT.into(),
            package_id: "0001-x".into(),
            manifest_sha256: "ab".repeat(32),
            name: "A".into(),
            role: "r".into(),
            meaning: "approved".into(),
            timestamp: "t".into(),
            comment: "multi\nline".into(),
            signed_in_as: "u".into(),
            machine: "m".into(),
            tool_version: "0".into(),
            key_id: kf.key_id.clone(),
            public_key: kf.public_key.clone(),
            signature: String::new(),
        };
        a.signature = hex(&sk.sign(&a.signed_bytes()).to_bytes());
        let c = check(&a, "0001-x", &"ab".repeat(32), None);
        assert!(c.signature_valid && c.problems.is_empty());
        let c = check(&a, "0001-x", &"cd".repeat(32), None);
        assert!(c.problems[0].contains("the package changed after approval"));
        assert!(TrustedKeys::parse("zz name").is_err());
        assert!(TrustedKeys::parse("abcd name").is_err());
    }
}
