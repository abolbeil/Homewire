//! Locally generated identities, fingerprints, the allowlist and pairing codes.

use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::{bail, Context, Result};
use data_encoding::{BASE32_NOPAD, HEXLOWER};
use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

pub const PAIR_SECRET_LEN: usize = 16;
const PAIR_PREFIX: &str = "HW1-";

/// SHA-256 of a DER certificate.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Fingerprint(pub [u8; 32]);

impl Fingerprint {
    pub fn of(cert: &[u8]) -> Self {
        let d = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, cert);
        let mut out = [0u8; 32];
        out.copy_from_slice(d.as_ref());
        Self(out)
    }
    pub fn short(&self) -> String {
        HEXLOWER.encode(&self.0[..6])
    }
}
impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&HEXLOWER.encode(&self.0))
    }
}
impl fmt::Debug for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.short())
    }
}
impl FromStr for Fingerprint {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        let clean: String = s
            .chars()
            .filter(|c| !matches!(c, ':' | ' ' | '-'))
            .collect::<String>()
            .to_lowercase();
        let v = HEXLOWER
            .decode(clean.as_bytes())
            .context("fingerprint is not hexadecimal")?;
        match <[u8; 32]>::try_from(v) {
            Ok(a) => Ok(Self(a)),
            Err(_) => bail!("a fingerprint is 64 hexadecimal digits"),
        }
    }
}

pub fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    SystemRandom::new()
        .fill(&mut b)
        .expect("the operating system random generator failed");
    b
}

/// Compare without leaking the position of the first difference.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// A self-signed certificate and its private key.
pub struct Identity {
    pub cert: CertificateDer<'static>,
    key: Vec<u8>,
}

impl Clone for Identity {
    fn clone(&self) -> Self {
        Self {
            cert: self.cert.clone(),
            key: self.key.clone(),
        }
    }
}

impl Identity {
    pub fn generate(name: &str) -> Result<Self> {
        let key = rcgen::KeyPair::generate()?;
        let mut params = rcgen::CertificateParams::new(vec!["homewire.local".to_string()])?;
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, name);
        // Trust comes from the pinned fingerprint, not from dates or a CA.
        params.not_before = rcgen::date_time_ymd(2020, 1, 1);
        params.not_after = rcgen::date_time_ymd(2099, 1, 1);
        let cert = params.self_signed(&key)?;
        Ok(Self {
            cert: cert.der().clone(),
            key: key.serialize_der(),
        })
    }

    pub fn fingerprint(&self) -> Fingerprint {
        Fingerprint::of(&self.cert)
    }

    pub fn private_key(&self) -> PrivateKeyDer<'static> {
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.key.clone()))
    }

    pub fn load(dir: &Path) -> Result<Self> {
        let cert = fs::read(dir.join("identity.crt"))
            .with_context(|| format!("no identity in {} (run `init` first)", dir.display()))?;
        let key = fs::read(dir.join("identity.key")).context("cannot read identity.key")?;
        Ok(Self {
            cert: CertificateDer::from(cert),
            key,
        })
    }

    pub fn save(&self, dir: &Path) -> Result<()> {
        fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
        write_private(&dir.join("identity.key"), &self.key)?;
        fs::write(dir.join("identity.crt"), &self.cert)?;
        Ok(())
    }

    /// Returns the identity and whether it was newly created.
    pub fn load_or_create(dir: &Path, name: &str) -> Result<(Self, bool)> {
        if dir.join("identity.crt").exists() || dir.join("identity.key").exists() {
            return Ok((Self::load(dir)?, false));
        }
        let id = Self::generate(name)?;
        id.save(dir)?;
        Ok((id, true))
    }
}

fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    let mut o = fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    // On Windows the file inherits the ACL of the per-user AppData folder.
    let mut f = o
        .open(path)
        .with_context(|| format!("cannot write {}", path.display()))?;
    f.write_all(data)?;
    f.sync_all()?;
    Ok(())
}

/// Per-user configuration directory for one role ("host" or "client").
pub fn default_dir(role: &str) -> PathBuf {
    let base = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
    };
    base.unwrap_or_else(|| PathBuf::from("."))
        .join("homewire")
        .join(role)
}

/// Allowlist file: one `fingerprint name` per line. It is re-read on use, so
/// removing a line revokes a peer without restarting anything.
#[derive(Clone, Debug)]
pub struct TrustStore {
    path: PathBuf,
}

impl TrustStore {
    pub fn new(dir: &Path) -> Self {
        Self {
            path: dir.join("trusted_peers.txt"),
        }
    }

    pub fn list(&self) -> Vec<(Fingerprint, String)> {
        let Ok(text) = fs::read_to_string(&self.path) else {
            return Vec::new();
        };
        text.lines()
            .filter_map(|l| {
                let l = l.trim();
                if l.is_empty() || l.starts_with('#') {
                    return None;
                }
                let (fp, name) = l.split_once(char::is_whitespace).unwrap_or((l, ""));
                Some((fp.parse().ok()?, name.trim().to_string()))
            })
            .collect()
    }

    pub fn contains(&self, fp: &Fingerprint) -> bool {
        self.list().iter().any(|(f, _)| ct_eq(&f.0, &fp.0))
    }

    pub fn add(&self, fp: Fingerprint, name: &str) -> Result<()> {
        let mut l = self.list();
        l.retain(|(f, _)| *f != fp);
        let name: String = name.chars().filter(|c| !c.is_control()).take(64).collect();
        l.push((fp, name));
        self.write(&l)
    }

    pub fn remove(&self, fp: &Fingerprint) -> Result<bool> {
        let mut l = self.list();
        let n = l.len();
        l.retain(|(f, _)| f != fp);
        let removed = l.len() != n;
        self.write(&l)?;
        Ok(removed)
    }

    fn write(&self, l: &[(Fingerprint, String)]) -> Result<()> {
        if let Some(p) = self.path.parent() {
            fs::create_dir_all(p)?;
        }
        let mut s = String::from("# fingerprint name\n");
        for (f, n) in l {
            s.push_str(&format!("{f} {n}\n"));
        }
        let tmp = self.path.with_extension("tmp");
        write_private(&tmp, s.as_bytes())?;
        fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}

/// What the host shows once and the laptop types: the host fingerprint (so the
/// laptop cannot be fooled by an impostor) plus a one-time secret (so the host
/// cannot be fooled by a stranger).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PairCode {
    pub host: Fingerprint,
    pub secret: [u8; PAIR_SECRET_LEN],
}

impl fmt::Display for PairCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut b = self.host.0.to_vec();
        b.extend_from_slice(&self.secret);
        // Two check bytes catch typing mistakes before the network is involved.
        let sum = Fingerprint::of(&b);
        b.extend_from_slice(&sum.0[..2]);
        f.write_str(PAIR_PREFIX)?;
        let s = BASE32_NOPAD.encode(&b);
        for (i, c) in s.chars().enumerate() {
            if i > 0 && i % 8 == 0 {
                f.write_str("-")?;
            }
            write!(f, "{c}")?;
        }
        Ok(())
    }
}

impl FromStr for PairCode {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        let up = s.trim().to_uppercase();
        let body = up
            .strip_prefix(PAIR_PREFIX)
            .context("a pairing code starts with HW1-")?;
        let body: String = body.chars().filter(|c| c.is_alphanumeric()).collect();
        let b = BASE32_NOPAD
            .decode(body.as_bytes())
            .context("the pairing code has a typing error")?;
        if b.len() != 32 + PAIR_SECRET_LEN + 2 {
            bail!("the pairing code has the wrong length");
        }
        let (data, sum) = b.split_at(32 + PAIR_SECRET_LEN);
        if Fingerprint::of(data).0[..2] != *sum {
            bail!("the pairing code has a typing error");
        }
        let mut host = [0u8; 32];
        host.copy_from_slice(&data[..32]);
        let mut secret = [0u8; PAIR_SECRET_LEN];
        secret.copy_from_slice(&data[32..]);
        Ok(Self {
            host: Fingerprint(host),
            secret,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "hw-{name}-{}",
            HEXLOWER.encode(&random::<6>())
        ));
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn identity_round_trip() {
        let d = tmp("id");
        let (a, new) = Identity::load_or_create(&d, "x").unwrap();
        assert!(new);
        let (b, new) = Identity::load_or_create(&d, "x").unwrap();
        assert!(!new);
        assert_eq!(a.fingerprint(), b.fingerprint());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let m = fs::metadata(d.join("identity.key")).unwrap().permissions();
            assert_eq!(m.mode() & 0o777, 0o600);
        }
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_missing_key_is_not_silently_replaced() {
        let d = tmp("half");
        Identity::load_or_create(&d, "x").unwrap();
        fs::remove_file(d.join("identity.key")).unwrap();
        assert!(Identity::load_or_create(&d, "x").is_err());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn trust_add_remove() {
        let d = tmp("trust");
        let t = TrustStore::new(&d);
        let fp = Fingerprint([7; 32]);
        assert!(!t.contains(&fp));
        t.add(fp, "lap\ntop").unwrap();
        t.add(fp, "laptop").unwrap();
        assert_eq!(t.list(), vec![(fp, "laptop".to_string())]);
        assert!(t.remove(&fp).unwrap());
        assert!(!t.contains(&fp));
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn pair_code_round_trip_and_typo() {
        let c = PairCode {
            host: Fingerprint(random()),
            secret: random(),
        };
        let s = c.to_string();
        assert_eq!(s.parse::<PairCode>().unwrap(), c);
        assert_eq!(s.to_lowercase().replace('-', "").replacen("hw1", "hw1-", 1).parse::<PairCode>().unwrap(), c);
        let mut bad = s.into_bytes();
        bad[10] = if bad[10] == b'A' { b'B' } else { b'A' };
        assert!(String::from_utf8(bad).unwrap().parse::<PairCode>().is_err());
    }

    #[test]
    fn fingerprint_parsing() {
        let f = Fingerprint([0xab; 32]);
        assert_eq!(f.to_string().parse::<Fingerprint>().unwrap(), f);
        assert!("abcd".parse::<Fingerprint>().is_err());
        assert!("zz".parse::<Fingerprint>().is_err());
    }
}
