//! Settings files. Unknown or damaged content falls back to defaults.

use std::fs;
use std::path::Path;

use homewire_client::router::SwitchKey;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Appearance {
    /// 0 system, 1 light, 2 dark
    pub theme: i32,
    pub calm: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HostSettings {
    pub appearance: Appearance,
    pub monitor: usize,
    /// Index into HEIGHTS.
    pub resolution: usize,
    /// Index into MBITS.
    pub bandwidth: usize,
    pub control: bool,
    pub clipboard: bool,
    /// Look for a newer version once a day.
    pub updates: bool,
}
pub const HEIGHTS: [u32; 4] = [720, 1080, 1440, 2160];
pub const MBITS: [u32; 3] = [10, 30, 60];

impl Default for HostSettings {
    fn default() -> Self {
        Self { appearance: Appearance::default(), monitor: 0, resolution: 1, bandwidth: 1, control: true, clipboard: false, updates: true }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientSettings {
    pub appearance: Appearance,
    pub fullscreen: bool,
    pub overlay: bool,
    /// The small line with frame rate and delay.
    pub speed: bool,
    /// Capture the mouse whenever a game does.
    pub auto_mouse: bool,
    pub clipboard: bool,
    pub log: bool,
    /// Alt+Tab, the Windows key and similar go to the desktop.
    pub shortcuts: bool,
    pub switch: SwitchKey,
    /// Look for a newer version once a day.
    pub updates: bool,
    pub desktops: Vec<SavedDesktop>,
}

impl Default for ClientSettings {
    fn default() -> Self {
        Self {
            appearance: Appearance::default(),
            fullscreen: false,
            overlay: false,
            speed: false,
            auto_mouse: true,
            clipboard: false,
            log: false,
            updates: true,
            shortcuts: true,
            switch: SwitchKey::default(),
            desktops: Vec::new(),
        }
    }
}

/// Where a paired desktop was last reached. Trust itself lives in the allowlist.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedDesktop {
    pub fingerprint: String,
    pub address: String,
    pub used_unix_ms: u64,
    /// Addresses of the network cards that wake it.
    pub macs: Vec<String>,
}

pub fn load<T: DeserializeOwned + Default>(dir: &Path) -> T {
    fs::read_to_string(dir.join("app.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

pub fn save<T: Serialize>(dir: &Path, v: &T) {
    let Ok(j) = serde_json::to_string_pretty(v) else { return };
    let tmp = dir.join("app.json.tmp");
    // Losing a preference is not worth interrupting anyone for.
    let _ = fs::create_dir_all(dir)
        .and_then(|()| fs::write(&tmp, j))
        .and_then(|()| fs::rename(&tmp, dir.join("app.json")));
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn round_trip_and_damage() {
        let d = std::env::temp_dir().join(format!("hw-set-{}", std::process::id()));
        let s = HostSettings { clipboard: true, bandwidth: 2, ..Default::default() };
        save(&d, &s);
        assert_eq!(load::<HostSettings>(&d), s);
        fs::write(d.join("app.json"), "{\"control\":false,\"new\":1}").unwrap();
        let l = load::<HostSettings>(&d);
        assert!(!l.control && l.resolution == 1);
        fs::write(d.join("app.json"), "{oops").unwrap();
        assert_eq!(load::<HostSettings>(&d), HostSettings::default());
        // Files from before a setting existed get its default, not "off".
        fs::write(d.join("app.json"), "{\"overlay\":true}").unwrap();
        let l = load::<ClientSettings>(&d);
        assert!(l.overlay && l.shortcuts && l.auto_mouse);
        fs::remove_dir_all(d).unwrap();
    }
}
