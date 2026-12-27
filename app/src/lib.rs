//! What the two apps share.

slint::include_modules!();

pub mod settings;
pub mod system;
pub mod update;

use homewire_proto::net::{lan_interfaces, LinkKind};
use slint::{ModelRc, SharedString, VecModel};

pub fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

pub fn link(k: LinkKind) -> Link {
    match k {
        LinkKind::Ethernet => Link::Cable,
        LinkKind::WiFi => Link::Wifi,
        _ => Link::Unknown,
    }
}

/// Keeps `set` informed of how this computer is on the network, cable first.
pub fn watch_own_link<T: slint::ComponentHandle + 'static>(w: slint::Weak<T>, set: fn(&T, Link)) {
    std::thread::spawn(move || {
        let mut last = None;
        loop {
            let v = lan_interfaces(false);
            let now = v.iter().map(|i| link(i.link.kind)).find(|l| *l != Link::Unknown).unwrap_or(Link::Unknown);
            if last != Some(now) {
                last = Some(now);
                if w.upgrade_in_event_loop(move |ui| set(&ui, now)).is_err() {
                    return;
                }
            }
            std::thread::sleep(std::time::Duration::from_secs(2));
        }
    });
}

/// "482 913" as one entry per character, for the large digits.
pub fn characters(s: &str) -> ModelRc<SharedString> {
    model(s.chars().map(|c| c.to_string().into()).collect())
}

/// "100% 40fps" in words.
pub fn quality_words(tier: &str) -> String {
    let Some((size, fps)) = tier.split_once("% ") else { return String::new() };
    let size = match size {
        "100" => "Full size",
        "75" => "Three quarters",
        _ => "Half size",
    };
    format!("{size}, {}", fps.replace("fps", " fps"))
}

/// Network delay; below half a millisecond "0 ms" would look broken.
pub fn delay_words(ms: f32) -> String {
    if ms < 1.0 { "Under 1 ms".into() } else { format!("{ms:.0} ms") }
}

pub fn encoder_words(e: &str) -> String {
    if e.contains("CPU") { "the processor".into() } else { format!("the graphics card, {e}") }
}

pub fn computer_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "This computer".into())
}

pub fn duration_words(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs} s"),
        60..=3599 => format!("{} min", secs / 60),
        _ => format!("{} h {} min", secs / 3600, secs / 60 % 60),
    }
}

pub fn when_words(unix_ms: u64) -> String {
    if unix_ms == 0 {
        return "Not used yet".into();
    }
    let days = homewire_proto::telemetry::unix_ms().saturating_sub(unix_ms) / 86_400_000;
    match days {
        0 => "Used in the last 24 hours".into(),
        1 => "Used yesterday".into(),
        d => format!("Used {d} days ago"),
    }
}

/// Lets one machine play both parts; for tests only.
pub fn loopback() -> bool {
    std::env::var_os("HOMEWIRE_LOOPBACK").is_some()
}

pub fn folder(role: &str) -> std::path::PathBuf {
    match std::env::var_os("HOMEWIRE_DIR") {
        Some(d) => std::path::PathBuf::from(d).join(role),
        None => homewire_proto::identity::default_dir(role),
    }
}

/// A last resort when not even a window can be opened.
pub fn fail(e: &anyhow::Error) -> ! {
    eprintln!("{e:#}");
    system::message_box("Homewire", &format!("{e:#}"));
    std::process::exit(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn words() {
        assert_eq!(quality_words("100% 40fps"), "Full size, 40 fps");
        assert_eq!(quality_words("75% 24fps"), "Three quarters, 24 fps");
        assert_eq!(quality_words(""), "");
        assert_eq!(duration_words(59), "59 s");
        assert_eq!(duration_words(7260), "2 h 1 min");
        assert_eq!(when_words(0), "Not used yet");
    }
}
