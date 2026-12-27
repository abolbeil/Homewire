//! Looks for a newer version on GitHub and installs it when the user agrees.
//!
//! Trust rests on HTTPS to GitHub and on who may publish there. The address
//! is fixed: the desktop app may run with administrator rights, so nothing a
//! normal program can change, like the environment, may redirect it.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use homewire_proto::discover::VERSION;
use serde::Deserialize;

const LATEST: &str = "https://api.github.com/repos/abolbeil/Homewire/releases/latest";
const DOWNLOADS: &str = "https://github.com/abolbeil/Homewire/releases/download/";
const LARGEST: u64 = 150 << 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    url: String,
    size: u64,
    sha256: String,
}

#[derive(Deserialize)]
struct Answer {
    tag_name: String,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
    digest: Option<String>,
    browser_download_url: String,
}

fn numbers(v: &str) -> Option<[u32; 3]> {
    let mut p = v.split('.').map(|x| x.parse().ok());
    let r = [p.next()??, p.next()??, p.next()??];
    p.next().is_none().then_some(r)
}

/// The release in GitHub's answer if it is newer than `have`.
fn newer(json: &[u8], program: &str, have: &str) -> Result<Option<Release>> {
    let a: Answer = serde_json::from_slice(json).context("GitHub's answer makes no sense")?;
    let version = a.tag_name.trim_start_matches('v').to_string();
    let there = numbers(&version).context("the newest release has no proper version")?;
    if Some(there) <= numbers(have) {
        return Ok(None);
    }
    let x = a.assets.into_iter().find(|x| x.name == program).context("the newest release lacks this program")?;
    ensure!(x.browser_download_url.starts_with(DOWNLOADS), "the download is not where it should be");
    ensure!(x.size > 0 && x.size <= LARGEST, "the download has an odd size");
    let sha256 = x.digest.as_deref().and_then(|d| d.strip_prefix("sha256:")).unwrap_or_default().to_lowercase();
    ensure!(sha256.len() == 64, "the release has no checksum");
    Ok(Some(Release { version, url: x.browser_download_url, size: x.size, sha256 }))
}

fn agent(limit: Duration) -> ureq::Agent {
    use ureq::tls::{RootCerts, TlsConfig};
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    ureq::Agent::config_builder()
        .https_only(true)
        .timeout_global(Some(limit))
        .user_agent(format!("Homewire/{VERSION}"))
        // The certificates Windows trusts, as in the browser.
        .tls_config(TlsConfig::builder().root_certs(RootCerts::PlatformVerifier).build())
        .build()
        .new_agent()
}

/// `program` is the file's name in the release. `None`: this is the newest.
pub fn check(program: &str) -> Result<Option<Release>> {
    let r = agent(Duration::from_secs(20)).get(LATEST).header("Accept", "application/vnd.github+json").call();
    let mut r = match r {
        Ok(r) => r,
        // Nothing has been released yet.
        Err(ureq::Error::StatusCode(404)) => return Ok(None),
        Err(e) => return Err(e).context("GitHub cannot be reached"),
    };
    newer(&r.body_mut().with_config().limit(1 << 20).read_to_vec()?, program, VERSION)
}

/// Downloads the release and puts it in the place of this program, which
/// keeps running until it is started anew. Returns where it is.
pub fn install(r: &Release) -> Result<PathBuf> {
    let b = agent(Duration::from_secs(900)).get(&r.url).call().context("the download did not start")?;
    let mut data = Vec::with_capacity(r.size as usize);
    b.into_body().into_reader().take(r.size + 1).read_to_end(&mut data).context("the download broke off")?;
    verify(r, &data)?;
    let exe = std::env::current_exe()?;
    replace(&exe, &data)?;
    Ok(exe)
}

fn verify(r: &Release, data: &[u8]) -> Result<()> {
    ensure!(data.len() as u64 == r.size, "the download is incomplete");
    let sum = homewire_proto::identity::Fingerprint::of(data).0;
    let hex: String = sum.iter().map(|b| format!("{b:02x}")).collect();
    ensure!(hex == r.sha256, "the download is damaged");
    Ok(())
}

fn beside(exe: &Path, what: &str) -> PathBuf {
    exe.with_extension(format!("{what}.exe"))
}

/// Windows lets a running program be renamed, but not overwritten.
fn replace(exe: &Path, data: &[u8]) -> Result<()> {
    let (new, old) = (beside(exe, "new"), beside(exe, "old"));
    std::fs::write(&new, data).context("cannot write to Homewire's folder")?;
    let _ = std::fs::remove_file(&old);
    std::fs::rename(exe, &old).context("cannot move the old version away")?;
    if let Err(e) = std::fs::rename(&new, exe) {
        if std::fs::rename(&old, exe).is_err() {
            bail!("the update went wrong; the program is now called {}", old.display());
        }
        return Err(e).context("cannot put the new version in place");
    }
    Ok(())
}

/// Removes what the last update left behind.
pub fn tidy() {
    if let Ok(exe) = std::env::current_exe() {
        for f in ["old", "new"] {
            let _ = std::fs::remove_file(beside(&exe, f));
        }
    }
}

/// Connects a window to all of this. `allowed` says whether to look by itself.
#[macro_export]
macro_rules! updates {
    ($window:ty, $ui:expr, $program:literal, $allowed:expr) => {{
        use slint::ComponentHandle;
        let ui: &$window = $ui;
        let found = std::sync::Arc::new(parking_lot::Mutex::new(None::<$crate::update::Release>));
        ui.set_version(homewire_proto::discover::VERSION.into());
        let look = {
            let (w, found) = (ui.as_weak(), found.clone());
            move |asked: bool| {
                let r = $crate::update::check($program);
                let note = match &r {
                    Ok(Some(_)) => String::new(),
                    Ok(None) => "You have the newest version.".into(),
                    Err(e) => format!("Could not look for updates: {e:#}."),
                };
                let version = r.as_ref().ok().and_then(|r| r.as_ref()).map(|r| r.version.clone()).unwrap_or_default();
                if let Ok(Some(r)) = r {
                    *found.lock() = Some(r);
                }
                let _ = w.upgrade_in_event_loop(move |ui| {
                    if !version.is_empty() {
                        ui.set_update(version.into());
                    }
                    if asked {
                        ui.set_update_note(note.into());
                        ui.set_update_busy(false);
                    }
                });
            }
        };
        {
            let (look, w) = (look.clone(), ui.as_weak());
            ui.on_update_look(move || {
                if let Some(ui) = w.upgrade() {
                    ui.set_update_busy(true);
                    ui.set_update_note("".into());
                }
                let look = look.clone();
                std::thread::spawn(move || look(true));
            });
        }
        {
            let w = ui.as_weak();
            ui.on_update_install(move || {
                let Some(ui) = w.upgrade() else { return };
                let Some(r) = found.lock().clone() else { return };
                ui.set_update_busy(true);
                ui.set_update_note("".into());
                let w = ui.as_weak();
                std::thread::spawn(move || {
                    let done = $crate::update::install(&r).and_then(|exe| {
                        std::process::Command::new(exe).arg("--updated").spawn()?;
                        Ok(())
                    });
                    let _ = w.upgrade_in_event_loop(move |ui| match done {
                        Ok(()) => {
                            let _ = slint::quit_event_loop();
                        }
                        Err(e) => {
                            ui.set_update_busy(false);
                            ui.set_update_note(format!("The update did not work: {e:#}.").into());
                        }
                    });
                });
            });
        }
        let allowed = $allowed;
        std::thread::spawn(move || loop {
            if allowed() {
                look(false);
            }
            std::thread::sleep(std::time::Duration::from_secs(24 * 3600));
        });
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(tag: &str, url: &str, digest: &str) -> Vec<u8> {
        format!(r#"{{"tag_name":"{tag}","assets":[{{"name":"A.exe","size":5,"digest":"{digest}","browser_download_url":"{url}A.exe"}}]}}"#).into_bytes()
    }

    #[test]
    fn only_a_newer_and_complete_release_counts() {
        let sum = format!("sha256:{}", "a".repeat(64));
        let good = |tag| newer(&answer(tag, DOWNLOADS, &sum), "A.exe", "0.9.2");
        assert_eq!(good("v0.10.0").unwrap().unwrap().version, "0.10.0");
        assert!(good("v0.9.2").unwrap().is_none());
        assert!(good("v0.8.9").unwrap().is_none());
        assert!(good("nightly").is_err());
        assert!(newer(&answer("v1.0.0", "https://example.com/", &sum), "A.exe", "0.9.2").is_err());
        assert!(newer(&answer("v1.0.0", DOWNLOADS, "md5:1"), "A.exe", "0.9.2").is_err());
        assert!(newer(&answer("v1.0.0", DOWNLOADS, &sum), "B.exe", "0.9.2").is_err());
        assert!(newer(b"<html>", "A.exe", "0.9.2").is_err());
    }

    #[test]
    fn a_damaged_download_is_refused() {
        // SHA-256 of "hello".
        let sha256 = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824".to_string();
        let r = Release { version: "1.0.0".into(), url: String::new(), size: 5, sha256 };
        verify(&r, b"hello").unwrap();
        assert!(verify(&r, b"hellp").is_err());
        assert!(verify(&r, b"hell").is_err());
    }

    #[test]
    fn the_old_program_makes_room() {
        let d = std::env::temp_dir().join(format!("homewire-update-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let exe = d.join("A.exe");
        std::fs::write(&exe, "one").unwrap();
        for next in ["two", "three"] {
            replace(&exe, next.as_bytes()).unwrap();
            assert_eq!(std::fs::read_to_string(&exe).unwrap(), next);
        }
        assert_eq!(std::fs::read_to_string(d.join("A.old.exe")).unwrap(), "two");
        assert!(!d.join("A.new.exe").exists());
        std::fs::remove_dir_all(d).unwrap();
    }
}
