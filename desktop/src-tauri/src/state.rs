use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use zima_connect_net::localsend::LocalSend;
use zima_connect_net::quickshare::QuickShare;
use zima_connect_net::webdav::Location;
use zima_connect_net::Node;

use crate::offers::Offers;
use crate::settings::Settings;

#[derive(Debug, Clone, Serialize)]
pub struct Activity {
    pub id: u64,
    /// Unix time in milliseconds.
    pub ts: u64,
    /// "clipboard" | "file" | "ring" | "pair"
    pub kind: String,
    pub title: String,
    pub detail: String,
    pub ok: bool,
    /// Local path (received files) so the UI can reveal it.
    pub path: Option<String>,
}

pub struct AppState {
    pub node: Node,
    pub localsend: LocalSend,
    pub quickshare: QuickShare,
    /// Where the local WebDAV server shows other devices to the file browser.
    pub dav: Mutex<Option<Location>>,
    pub activities: Mutex<Vec<Activity>>,
    next_id: Mutex<u64>,
    /// "Find my device": who is ringing this computer, since when.
    pub ringing: Mutex<Option<(String, Instant)>>,
    pub data_dir: PathBuf,
    pub settings: Mutex<Settings>,
    /// device id -> (percent, charging) as last reported by that device.
    pub batteries: Mutex<HashMap<String, (u8, bool)>>,
    /// Texts and links waiting for the user.
    pub offers: Offers,
    /// Windows that show a phone's screen; dropping the sender ends it.
    pub watching: Mutex<HashMap<String, tokio::sync::oneshot::Sender<()>>>,
    pub remote: crate::remote::Control,
}

impl AppState {
    /// Be visible to people nearby for this long, with what the settings allow. Zero hides.
    pub fn show_nearby(&self, time: std::time::Duration) {
        let (ls, qs) = {
            let s = self.settings.lock().unwrap();
            (s.localsend, s.quickshare)
        };
        let of = |on: bool| if on { time } else { std::time::Duration::ZERO };
        self.localsend.show_for(of(ls));
        self.quickshare.show_for(of(qs));
    }

    /// Seconds until this computer hides again.
    pub fn nearby_left(&self) -> Option<u64> {
        self.localsend.visible_for().max(self.quickshare.visible_for()).map(|d| d.as_secs())
    }

    pub fn new(node: Node, localsend: LocalSend, quickshare: QuickShare, data_dir: PathBuf, settings: Settings) -> Self {
        Self {
            node,
            remote: crate::remote::Control::new(&data_dir),
            localsend,
            quickshare,
            dav: Mutex::new(None),
            activities: Mutex::new(Vec::new()),
            next_id: Mutex::new(1),
            ringing: Mutex::new(None),
            data_dir,
            settings: Mutex::new(settings),
            batteries: Mutex::new(HashMap::new()),
            offers: Offers::default(),
            watching: Mutex::new(HashMap::new()),
        }
    }

    pub fn log(&self, kind: &str, title: impl Into<String>, detail: impl Into<String>, ok: bool, path: Option<String>) {
        let mut idg = self.next_id.lock().unwrap();
        let id = *idg;
        *idg += 1;
        let ts = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        let mut a = self.activities.lock().unwrap();
        a.insert(0, Activity { id, ts, kind: kind.into(), title: title.into(), detail: detail.into(), ok, path });
        a.truncate(100);
    }
}

pub type SharedState = Arc<AppState>;
