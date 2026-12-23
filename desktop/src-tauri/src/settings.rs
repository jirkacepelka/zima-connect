//! Small per-computer preferences, kept next to the identity.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use zima_connect_net::safefile;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    /// Closing the window keeps Zima Connect running in the tray so that files, clipboard and
    /// "find my device" keep working.
    #[serde(default = "yes")]
    pub background: bool,
    /// Start with the computer (hidden in the tray).
    #[serde(default = "yes")]
    pub autostart: bool,
    /// Other devices may control this computer (touchpad, keys, media) when the policy allows.
    /// Off for a new installation; a file without this line is from a version where it was on.
    #[serde(default = "yes")]
    pub allow_remote: bool,
    /// Show this computer to LocalSend users nearby and accept files they send (after asking).
    #[serde(default = "yes")]
    pub localsend: bool,
    /// Show this computer to Quick Share (Android) users nearby and accept what they send (after asking).
    #[serde(default = "yes")]
    pub quickshare: bool,
    /// Other devices of yours may browse and copy files from this computer (read-only: Desktop, Documents, Downloads, Pictures, Music, Videos).
    #[serde(default)]
    pub share_files: bool,
    // What to receive from other devices.
    #[serde(default = "yes")]
    pub clipboard_in: bool,
    #[serde(default = "yes")]
    pub links_in: bool,
    /// Texts from the user's own devices replace the clipboard without asking.
    #[serde(default)]
    pub clipboard_auto: bool,
    /// Links from the user's own devices open without asking.
    #[serde(default)]
    pub links_auto: bool,
    #[serde(default = "yes")]
    pub ring_in: bool,
    #[serde(default = "yes")]
    pub notifications_in: bool,
    /// Phone calls through a phone: alerts and the dialer.
    #[serde(default = "yes")]
    pub phone_calls: bool,
    /// Text messages of a phone: alerts and the reader.
    #[serde(default = "yes")]
    pub sms: bool,
    // What to show.
    #[serde(default = "yes")]
    pub show_shelf: bool,
    #[serde(default = "yes")]
    pub show_send: bool,
    #[serde(default = "yes")]
    pub show_activity: bool,
}

fn yes() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Self {
        Self { background: true, autostart: true, allow_remote: false, localsend: true, quickshare: true, share_files: false, clipboard_in: true, links_in: true, clipboard_auto: false, links_auto: false, ring_in: true, notifications_in: true, phone_calls: true, sms: true, show_shelf: true, show_send: true, show_activity: true }
    }
}

pub fn path(data_dir: &Path) -> PathBuf {
    data_dir.join("settings.json")
}

/// The saved settings. Damaged ones are kept aside, the defaults are used and the reason is returned.
pub fn load(data_dir: &Path) -> (Settings, Option<String>) {
    let p = path(data_dir);
    match safefile::load_json(&p) {
        Ok(s) => (s.unwrap_or_default(), None),
        Err(e) => {
            let kept = safefile::set_aside(&p).map(|k| format!("; it was kept as {}", k.display())).unwrap_or_default();
            (Settings::default(), Some(format!("{e:#}{kept}")))
        }
    }
}

pub fn save(data_dir: &Path, s: &Settings) -> anyhow::Result<()> {
    safefile::save_json(&path(data_dir), s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("zc-settings-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn settings_survive_a_cut_file() {
        let d = dir("cut");
        save(&d, &Settings { share_files: true, ring_in: false, ..Default::default() }).unwrap();
        std::fs::write(path(&d), "{ \"back").unwrap();
        let (s, problem) = load(&d);
        assert!(s.share_files && !s.ring_in);
        assert_eq!(problem, None);
    }

    #[test]
    fn remote_control_is_off_at_first_but_stays_on_for_those_who_have_it() {
        let d = dir("remote");
        assert!(!load(&d).0.allow_remote);
        std::fs::write(path(&d), "{\"allow_remote\": true}").unwrap();
        assert!(load(&d).0.allow_remote);
        std::fs::write(path(&d), "{\"background\": true}").unwrap();
        assert!(load(&d).0.allow_remote);
    }

    #[test]
    fn lost_settings_are_reported_and_a_failed_save_is_an_error() {
        let d = dir("lost");
        std::fs::write(path(&d), "").unwrap();
        assert!(load(&d).1.unwrap().contains("settings.json"));
        std::fs::create_dir(d.join("settings.json.tmp")).unwrap();
        assert!(save(&d, &Settings::default()).is_err());
    }
}
