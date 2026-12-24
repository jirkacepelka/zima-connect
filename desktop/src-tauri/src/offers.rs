//! Texts and links other devices sent. They wait here until the user wants them: a link that opens
//! by itself or a clipboard that changes by itself can be abused. Only for the user's own devices,
//! and only when turned on, it happens automatically.

use std::sync::Mutex;

use serde::Serialize;
use tauri::{AppHandle, Emitter};
use tauri_plugin_clipboard_manager::ClipboardExt;

use crate::state::{AppState, SharedState};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Text,
    Link,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Offer {
    pub id: u64,
    pub kind: Kind,
    pub from_name: String,
    pub value: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Handling {
    /// The user does not want these at all.
    Ignore,
    /// Notification with a button.
    Ask,
    Automatic,
}

pub fn handling(receive: bool, automatic: bool, own_device: bool) -> Handling {
    match (receive, automatic && own_device) {
        (false, _) => Handling::Ignore,
        (true, false) => Handling::Ask,
        (true, true) => Handling::Automatic,
    }
}

/// The newest few; older ones make room.
#[derive(Default)]
pub struct Offers(Mutex<(u64, Vec<Offer>)>);

impl Offers {
    const KEEP: usize = 10;

    pub fn add(&self, kind: Kind, from_name: String, value: String) -> Offer {
        let mut g = self.0.lock().unwrap();
        g.0 += 1;
        let o = Offer { id: g.0, kind, from_name, value };
        g.1.insert(0, o.clone());
        g.1.truncate(Self::KEEP);
        o
    }

    pub fn take(&self, id: u64) -> Option<Offer> {
        let mut g = self.0.lock().unwrap();
        let i = g.1.iter().position(|o| o.id == id)?;
        Some(g.1.remove(i))
    }

    pub fn all(&self) -> Vec<Offer> {
        self.0.lock().unwrap().1.clone()
    }
}

/// Something arrived: ignore it, offer it, or use it right away.
pub fn arrived(app: &AppHandle, state: &SharedState, kind: Kind, from: &str, from_name: String, value: String) {
    let own = state.node.contacts().iter().any(|c| c.id == from && c.mine);
    let how = {
        let s = state.settings.lock().unwrap();
        match kind {
            Kind::Text => handling(s.clipboard_in, s.clipboard_auto, own),
            Kind::Link => handling(s.links_in, s.links_auto, own),
        }
    };
    match how {
        Handling::Ignore => {}
        Handling::Automatic => {
            let _ = perform(app, state, kind, &from_name, &value);
        }
        Handling::Ask => {
            let o = state.offers.add(kind, from_name, value);
            let _ = app.emit("offers", ());
            // The text itself may be a password: it is not shown on the lock screen.
            let (title, body, button) = match kind {
                Kind::Text => (format!("Text from {}", o.from_name), format!("{} characters", o.value.chars().count()), "Copy"),
                Kind::Link => (format!("Link from {}", o.from_name), o.value.chars().take(200).collect(), "Open"),
            };
            let (a, s) = (app.clone(), state.clone());
            notify(app, &title, &body, button, move |pressed| {
                if pressed {
                    let _ = accept(&a, &s, o.id);
                } else {
                    crate::show_main(&a);
                }
            });
        }
    }
}

/// The user wants it.
pub fn accept(app: &AppHandle, state: &AppState, id: u64) -> Result<(), String> {
    let o = state.offers.take(id).ok_or("That is no longer here")?;
    let r = perform(app, state, o.kind, &o.from_name, &o.value);
    let _ = app.emit("offers", ());
    r
}

fn perform(app: &AppHandle, state: &AppState, kind: Kind, from: &str, value: &str) -> Result<(), String> {
    match kind {
        Kind::Text => {
            app.clipboard().write_text(value).map_err(|e| e.to_string())?;
            state.log("clipboard", "Text copied", format!("{} characters from {from}", value.chars().count()), true, None);
        }
        Kind::Link => {
            open::that(value).map_err(|e| e.to_string())?;
            state.log("link", "Link opened", format!("from {from}"), true, None);
        }
    }
    Ok(())
}

/// A system notification with a button. `on(true)`: the button, `on(false)`: the notification itself.
/// The notification plugin has no buttons on computers, so this uses the libraries below it.
#[cfg(windows)]
pub fn notify(app: &AppHandle, title: &str, body: &str, button: &str, on: impl Fn(bool) + Send + 'static) {
    use tauri_winrt_notification::Toast;
    // Windows only shows notifications of installed apps; a build started by hand borrows an id.
    let built = std::env::current_exe().is_ok_and(|p| p.parent().is_some_and(|d| d.ends_with("target/debug") || d.ends_with("target/release")));
    let id = if built { Toast::POWERSHELL_APP_ID.to_string() } else { app.config().identifier.clone() };
    let r = Toast::new(&id)
        .title(title)
        .text1(body)
        .add_button(button, "use")
        .on_activated(move |action| {
            on(action.as_deref() == Some("use"));
            Ok(())
        })
        .show();
    if let Err(e) = r {
        eprintln!("no notification: {e}");
    }
}

#[cfg(target_os = "linux")]
pub fn notify(_app: &AppHandle, title: &str, body: &str, button: &str, on: impl Fn(bool) + Send + 'static) {
    let mut n = notify_rust::Notification::new();
    // Some notification areas read the body as markup.
    let body = body.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    n.appname("Zima Connect").summary(title).body(&body).action("default", "Show").action("use", button);
    // Waits until the notification is used or closed.
    std::thread::spawn(move || match n.show() {
        Ok(h) => h.wait_for_action(|a| match a {
            "use" => on(true),
            "default" => on(false),
            _ => {}
        }),
        Err(e) => eprintln!("no notification: {e}"),
    });
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn notify(app: &AppHandle, title: &str, body: &str, _button: &str, _on: impl Fn(bool) + Send + 'static) {
    use tauri_plugin_notification::NotificationExt;
    let _ = app.notification().builder().title(title).body(body).show();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Settings;

    #[test]
    fn nothing_happens_by_itself_unless_turned_on_for_own_devices() {
        let s = Settings::default();
        assert!(!s.links_auto && !s.clipboard_auto);
        assert_eq!(handling(s.links_in, s.links_auto, true), Handling::Ask);
        assert_eq!(handling(true, true, true), Handling::Automatic);
        assert_eq!(handling(true, true, false), Handling::Ask);
        assert_eq!(handling(false, true, true), Handling::Ignore);
    }

    /// Settings saved by an older version do not turn it on either.
    #[test]
    fn older_settings_do_not_turn_it_on() {
        let s: Settings = serde_json::from_str("{\"links_in\":true,\"clipboard_in\":true}").unwrap();
        assert!(!s.links_auto && !s.clipboard_auto);
    }

    #[test]
    fn an_offer_is_used_once_and_old_ones_make_room() {
        let o = Offers::default();
        let first = o.add(Kind::Link, "a".into(), "https://x".into());
        assert_eq!(o.take(first.id), Some(first.clone()));
        assert_eq!(o.take(first.id), None);
        for i in 0..50 {
            o.add(Kind::Text, "a".into(), i.to_string());
        }
        assert_eq!(o.all().len(), Offers::KEEP);
        assert_eq!(o.all()[0].value, "49");
    }
}
