//! Moving the pointer and typing on Wayland, through the desktop's own portal. The desktop asks
//! the user once; the permission is remembered until they take it back.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ashpd::desktop::remote_desktop::{Axis, DeviceType, KeyState, RemoteDesktop, SelectDevicesOptions};
use ashpd::desktop::{PersistMode, Session};
use futures_util::StreamExt;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use zima_connect_net::{safefile, RemoteInput};

#[derive(Debug, Clone, Copy, PartialEq)]
enum Step {
    Move(f64, f64),
    /// Press and release; codes of the Linux kernel.
    Button(i32),
    Scroll(i32),
    /// Press and release; X11 key symbols, which the portal uses too.
    Key(i32),
}

fn symbol(c: char) -> i32 {
    match c {
        '\n' => 0xff0d,
        '\t' => 0xff09,
        ' '..='~' | '\u{a0}'..='\u{ff}' => c as i32,
        _ => 0x0100_0000 | c as i32,
    }
}

fn steps(input: &RemoteInput) -> Vec<Step> {
    match input {
        RemoteInput::Move { dx, dy } => vec![Step::Move((*dx).clamp(-2000, 2000).into(), (*dy).clamp(-2000, 2000).into())],
        RemoteInput::Click { button } => match button.as_str() {
            "right" => vec![Step::Button(0x111)],
            "middle" => vec![Step::Button(0x112)],
            "double" => vec![Step::Button(0x110); 2],
            _ => vec![Step::Button(0x110)],
        },
        RemoteInput::Scroll { dy } => vec![Step::Scroll((*dy).clamp(-50, 50))],
        RemoteInput::Text { text } => text.chars().take(500).filter(|c| !c.is_control() || "\n\t".contains(*c)).map(|c| Step::Key(symbol(c))).collect(),
        RemoteInput::Key { key } => {
            let k = match key.as_str() {
                "enter" => 0xff0d,
                "backspace" => 0xff08,
                "esc" => 0xff1b,
                "tab" => 0xff09,
                "space" => 0x20,
                "left" => 0xff51,
                "up" => 0xff52,
                "right" => 0xff53,
                "down" => 0xff54,
                "home" => 0xff50,
                "end" => 0xff57,
                "pageup" => 0xff55,
                "pagedown" => 0xff56,
                "delete" => 0xffff,
                _ => return vec![],
            };
            vec![Step::Key(k)]
        }
        RemoteInput::Media { action } => {
            let k = match action.as_str() {
                "play_pause" => 0x1008_ff14,
                "next" => 0x1008_ff17,
                "prev" => 0x1008_ff16,
                "vol_up" => 0x1008_ff13,
                "vol_down" => 0x1008_ff11,
                "mute" => 0x1008_ff12,
                _ => return vec![],
            };
            vec![Step::Key(k)]
        }
    }
}

enum Permission {
    NotAsked,
    /// The question is on the screen. What comes meanwhile is dropped, so that nothing old is
    /// clicked or typed after the answer.
    Asking,
    Granted(UnboundedSender<RemoteInput>),
    /// Or stopped later from the desktop's panel. Not asked again until the user wants it.
    Refused,
    /// This desktop has no such portal.
    Missing,
}

pub struct Portal {
    permission: Mutex<Permission>,
    /// Lets the desktop remember the permission. Each one works once.
    token: PathBuf,
}

impl Portal {
    pub fn new(token: PathBuf) -> Arc<Self> {
        Arc::new(Self { permission: Mutex::new(Permission::NotAsked), token })
    }

    /// `false`: there is no portal, use the way of X11.
    pub fn apply(self: &Arc<Self>, input: &RemoteInput) -> bool {
        let mut p = self.permission.lock().unwrap();
        match &*p {
            Permission::NotAsked => {
                *p = Permission::Asking;
                self.start();
            }
            Permission::Granted(to) => {
                let _ = to.send(input.clone());
            }
            Permission::Asking | Permission::Refused => {}
            Permission::Missing => return false,
        }
        true
    }

    /// The user has just allowed remote control in the settings: a good moment for the question.
    pub fn ask(self: &Arc<Self>) {
        let mut p = self.permission.lock().unwrap();
        if matches!(&*p, Permission::NotAsked | Permission::Refused) {
            *p = Permission::Asking;
            self.start();
        }
    }

    /// Remote control was turned off: give the permission back for now.
    pub fn stop(&self) {
        let mut p = self.permission.lock().unwrap();
        if matches!(&*p, Permission::Granted(_)) {
            *p = Permission::NotAsked;
        }
    }

    fn start(self: &Arc<Self>) {
        let me = self.clone();
        tauri::async_runtime::spawn(async move {
            // In a task of its own: whatever happens there, the state below is set.
            let run = me.clone();
            let end = tauri::async_runtime::spawn(async move { run.run().await }).await;
            let next = match end {
                Ok(Ok(())) | Ok(Err(ashpd::Error::Response(_))) => Permission::Refused,
                Ok(Err(e)) => {
                    eprintln!("remote control through the desktop portal is not possible: {e}");
                    Permission::Missing
                }
                Err(e) => {
                    eprintln!("remote control through the desktop portal failed: {e}");
                    Permission::Missing
                }
            };
            *me.permission.lock().unwrap() = next;
        });
    }

    /// Ask, then carry out what comes until the desktop ends it.
    async fn run(&self) -> ashpd::Result<()> {
        let desktop = RemoteDesktop::new().await?;
        let session = desktop.create_session(Default::default()).await?;
        let token = std::fs::read_to_string(&self.token).ok();
        let options = SelectDevicesOptions::default()
            .set_devices(DeviceType::KEYBOARD | DeviceType::POINTER)
            .set_persist_mode(PersistMode::ExplicitlyRevoked)
            .set_restore_token(token.as_deref());
        desktop.select_devices(&session, options).await?.response()?;
        let mut closed = Box::pin(session.receive_closed().await?);
        let given = desktop.start(&session, None, Default::default()).await?.response()?;
        if let Some(t) = given.restore_token() {
            if let Err(e) = safefile::write_private(&self.token, t.as_bytes()) {
                eprintln!("the permission for remote control will be asked for again: {e:#}");
            }
        }
        let (to, mut inputs) = unbounded_channel();
        *self.permission.lock().unwrap() = Permission::Granted(to);
        tokio::select! {
            _ = closed.next() => {}
            // The user turned remote control off.
            _ = perform(&desktop, &session, &mut inputs) => session.close().await?,
        }
        Ok(())
    }
}

async fn perform(desktop: &RemoteDesktop, session: &Session<RemoteDesktop>, inputs: &mut UnboundedReceiver<RemoteInput>) {
    while let Some(input) = inputs.recv().await {
        for step in steps(&input) {
            // One refused key (not on this keyboard, say) is no reason to stop.
            let r = async {
                match step {
                    Step::Move(x, y) => desktop.notify_pointer_motion(session, x, y, Default::default()).await,
                    Step::Scroll(n) => desktop.notify_pointer_axis_discrete(session, Axis::Vertical, n, Default::default()).await,
                    Step::Button(b) => {
                        desktop.notify_pointer_button(session, b, KeyState::Pressed, Default::default()).await?;
                        desktop.notify_pointer_button(session, b, KeyState::Released, Default::default()).await
                    }
                    Step::Key(k) => {
                        desktop.notify_keyboard_keysym(session, k, KeyState::Pressed, Default::default()).await?;
                        desktop.notify_keyboard_keysym(session, k, KeyState::Released, Default::default()).await
                    }
                }
            };
            if let Err(e) = r.await {
                eprintln!("remote control: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::{fdo, interface, object_server::SignalEmitter};
    use zbus::{ObjectPath, OwnedObjectPath, OwnedVariant, Variant};
    use std::collections::HashMap;
    use std::time::Duration;

    #[test]
    fn what_is_pressed() {
        let key = |k: &str| steps(&RemoteInput::Key { key: k.into() });
        assert_eq!(key("enter"), [Step::Key(0xff0d)]);
        assert_eq!(key("nonsense"), []);
        let text = steps(&RemoteInput::Text { text: "aé€\n\u{1b}".into() });
        assert_eq!(text, [0x61, 0xe9, 0x100_20ac, 0xff0d].map(Step::Key));
        let double = steps(&RemoteInput::Click { button: "double".into() });
        assert_eq!(double, [Step::Button(0x110); 2]);
        assert_eq!(steps(&RemoteInput::Move { dx: 9999, dy: -3 }), [Step::Move(2000.0, -3.0)]);
    }

    type Dict = HashMap<String, OwnedVariant>;

    /// A stand-in for the desktop.
    #[derive(Clone, Default)]
    struct Desktop {
        log: Arc<Mutex<Vec<String>>>,
        refuse: Arc<Mutex<bool>>,
    }

    struct Req;
    #[interface(name = "org.freedesktop.portal.Request")]
    impl Req {
        #[zbus(signal)]
        async fn response(e: &SignalEmitter<'_>, code: u32, results: HashMap<&str, Variant<'_>>) -> zbus::Result<()>;
    }

    struct Ses(Desktop);
    #[interface(name = "org.freedesktop.portal.Session")]
    impl Ses {
        fn close(&self) {
            self.0.log.lock().unwrap().push("close".into());
        }
        #[zbus(signal)]
        async fn closed(e: &SignalEmitter<'_>, details: HashMap<&str, Variant<'_>>) -> zbus::Result<()>;
    }

    impl Desktop {
        fn note(&self, s: String) {
            self.log.lock().unwrap().push(s);
        }
        async fn reply(c: &zbus::Connection, sender: &str, options: &Dict, code: u32, results: HashMap<&'static str, Variant<'static>>) -> OwnedObjectPath {
            let token: String = options["handle_token"].try_clone().unwrap().try_into().unwrap();
            let path = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");
            let path = ObjectPath::try_from(path).unwrap();
            c.object_server().at(&path, Req).await.unwrap();
            Req::response(&SignalEmitter::new(c, &path).unwrap(), code, results).await.unwrap();
            path.into()
        }
    }

    fn who(h: &zbus::message::Header<'_>) -> String {
        h.sender().unwrap().trim_start_matches(':').replace('.', "_")
    }

    #[interface(name = "org.freedesktop.portal.RemoteDesktop")]
    impl Desktop {
        async fn create_session(&self, options: Dict, #[zbus(connection)] c: &zbus::Connection, #[zbus(header)] h: zbus::message::Header<'_>) -> fdo::Result<OwnedObjectPath> {
            let token: String = options["session_handle_token"].try_clone().unwrap().try_into().unwrap();
            let path = format!("/org/freedesktop/portal/desktop/session/{}/{token}", who(&h));
            c.object_server().at(ObjectPath::try_from(path.clone()).unwrap(), Ses(self.clone())).await.unwrap();
            Ok(Self::reply(c, &who(&h), &options, 0, HashMap::from([("session_handle", Variant::from(path))])).await)
        }
        async fn select_devices(&self, _s: OwnedObjectPath, options: Dict, #[zbus(connection)] c: &zbus::Connection, #[zbus(header)] h: zbus::message::Header<'_>) -> fdo::Result<OwnedObjectPath> {
            let token = options.get("restore_token").map(|t| String::try_from(t.try_clone().unwrap()).unwrap());
            self.note(format!("devices {:?} token {token:?}", u32::try_from(&options["types"]).unwrap()));
            Ok(Self::reply(c, &who(&h), &options, 0, HashMap::new()).await)
        }
        async fn start(&self, _s: OwnedObjectPath, _parent: String, options: Dict, #[zbus(connection)] c: &zbus::Connection, #[zbus(header)] h: zbus::message::Header<'_>) -> fdo::Result<OwnedObjectPath> {
            let no = *self.refuse.lock().unwrap();
            let results = HashMap::from([("devices", Variant::from(3u32)), ("restore_token", Variant::from("next"))]);
            Ok(Self::reply(c, &who(&h), &options, no as u32, if no { HashMap::new() } else { results }).await)
        }
        fn notify_pointer_motion(&self, _s: OwnedObjectPath, _o: Dict, dx: f64, dy: f64) {
            self.note(format!("move {dx} {dy}"));
        }
        fn notify_pointer_button(&self, _s: OwnedObjectPath, _o: Dict, button: i32, state: u32) {
            self.note(format!("button {button} {state}"));
        }
        fn notify_pointer_axis_discrete(&self, _s: OwnedObjectPath, _o: Dict, axis: u32, steps: i32) {
            self.note(format!("scroll {axis} {steps}"));
        }
        fn notify_keyboard_keysym(&self, _s: OwnedObjectPath, _o: Dict, key: i32, state: u32) {
            self.note(format!("key {key} {state}"));
        }
        #[zbus(property)]
        fn available_device_types(&self) -> u32 {
            3
        }
        #[zbus(property, name = "version")]
        fn version(&self) -> u32 {
            2
        }
    }

    async fn until(p: &Arc<Portal>, ok: fn(&Permission) -> bool) {
        for _ in 0..100 {
            if ok(&p.permission.lock().unwrap()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the permission did not change");
    }

    /// Needs a message bus of its own: `dbus-run-session -- cargo test portal -- --ignored`.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn a_whole_session() {
        let desktop = Desktop::default();
        let _c = zbus::connection::Builder::session()
            .name("org.freedesktop.portal.Desktop")
            .serve_at("/org/freedesktop/portal/desktop", desktop.clone())
            .build()
            .await
            .unwrap();
        let file = std::env::temp_dir().join(format!("zc-portal-{}", std::process::id()));
        let _ = std::fs::remove_file(&file);
        let take = || std::mem::take(&mut *desktop.log.lock().unwrap());

        // The first input only brings up the question.
        let p = Portal::new(file.clone());
        let click = RemoteInput::Click { button: "left".into() };
        assert!(p.apply(&click));
        until(&p, |p| matches!(p, Permission::Granted(_))).await;
        assert_eq!(take(), ["devices 3 token None"]);
        assert_eq!(std::fs::read(&file).unwrap(), b"next");

        for i in [RemoteInput::Move { dx: 5, dy: -2 }, click.clone(), RemoteInput::Scroll { dy: 1 }, RemoteInput::Text { text: "a".into() }] {
            assert!(p.apply(&i));
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(take(), ["move 5 -2", "button 272 1", "button 272 0", "scroll 0 1", "key 97 1", "key 97 0"]);

        p.stop();
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(take(), ["close"]);

        // Next time the desktop gets what it gave us; and a refusal is not asked about again.
        *desktop.refuse.lock().unwrap() = true;
        let p = Portal::new(file);
        p.ask();
        until(&p, |p| matches!(p, Permission::Refused)).await;
        assert!(p.apply(&click), "not around the refusal through X11");
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(take(), ["devices 3 token Some(\"next\")"]);
    }
}
