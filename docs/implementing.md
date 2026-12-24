# Building on Zima Connect

For people who package Zima Connect for a distribution, write an app for another system, or want
one part of it (LocalSend, Quick Share, transfers between devices) inside their own program.

Everything that does not touch the screen or the system is in one Rust library,
[`core/zima-connect-net`](../core/zima-connect-net). The app around it does what only a native app
can do well: windows, notifications, the clipboard, input, permissions.

## Pick your way

| You want | Use |
|---|---|
| Zima Connect in a distribution | the desktop app, see [Packaging](#packaging-for-linux) |
| a native app (GTK, Qt, SwiftUI, WinUI, …) | the library, see [Your own app](#your-own-app) |
| the same from Kotlin, Swift, C#, Python … | the library behind two functions, see [Other languages](#other-languages) |
| only LocalSend or Quick Share | [these modules alone](#localsend-and-quick-share) |
| no Rust at all | the [protocol](protocol.md), over [iroh](https://www.iroh.computer/) |

What exists today:

| System | State |
|---|---|
| Windows, Linux | app, released |
| Android | app, released |
| macOS | the library should build, the app has never been built or tried there |
| iOS | nothing yet, see [the limits](#ios) |
| Server (Linux x86-64, Docker) | released |

The library is not on crates.io and its Rust interface may still change between versions. Pin a
tag:

```toml
zima-connect-net = { git = "https://github.com/jirkacepelka/zima-connect", tag = "v0.6.0" }
```

What travels between devices is stable: newer versions keep talking to older ones, see
[Versions](protocol.md#versions).

## Your own app

Two complete small programs are the best start; they are built with every test run:

- [`examples/device.rs`](../core/zima-connect-net/examples/device.rs): pair, send, receive
- [`examples/localsend.rs`](../core/zima-connect-net/examples/localsend.rs): LocalSend alone

```bash
cd core
cargo run -p zima-connect-net --example device -- ./a listen
cargo run -p zima-connect-net --example device -- ./b pair zc1-…   # the code the first one shows
cargo run -p zima-connect-net --example device -- ./b text "hello"
```

The shape is always the same:

1. `Node::start(NodeConfig { … })` once, inside a Tokio runtime. One node per `data_dir`: it holds
   the key that *is* the device. Never copy it to another device and keep it out of cloud backups.
2. `node.subscribe()` and read with `next_event`. After `Next::Missed` load the state again with
   `contacts()` and `household_info()`; do not treat it as the end.
3. Connect devices: `pairing_ticket()` on one and `pair(code)` on the other, or `join(code)` for a
   household. Show the code as text and as a QR code.
4. `contacts()` lists everybody and in `caps` what may be sent to each. Hide or disable the rest.
5. Send: `send_file`, `send_clipboard`, `send_url`, `ring`, `send_notification`, `send_remote`, …
   Files, texts and the like return `Delivered` or `Queued`: tell the person which.
6. `set_active(true)` while a window is open, `false` in the background: it saves battery.

An error that holds a `Refused` (`downcast_ref`) means the other device answered no; its `code` is
for the program. Everything else is a failure on the way.

### Offering something of your own device

Some requests are answered by the app, because only it can: `SmsRequest`, `PhoneRequest`,
`FilesRequest`, `ScreenRequest`. Each comes as an event with a `req_id`; answer with the matching
`…_reply(req_id, value)`, with `{ "error": "…" }` to refuse. If you do not offer it, refuse at
once, or the other side waits for ten seconds or more.

| To offer | Do |
|---|---|
| files | `localfs::answer(&roots, &op)` does all of it, read-only and only inside `roots` |
| the screen | answer `status`, `ask` and `watch`, then hand every encoded H.264 picture (Annex B) to `screen_picture`; it returns the bitrate and whether a key frame is needed. `screen_end` at the end |
| being controlled | turn `Remote` events into input the way the system wants it |

### Other languages

[`core/zima-connect-android`](../core/zima-connect-android/src/lib.rs) puts the library behind two
functions with JSON, and the whole Android app is built on them:

- `call(method, args)` returns `{"ok": …}` or `{"err": "…"}`. It blocks: call it off the main thread.
- `next_event(timeout)` returns the next event or nothing. Read it in a loop on its own thread.

Pictures of the screen have their own function, `screen_picture`, because they are raw bytes.

Today only the JNI (Java, Kotlin) wrapper exists. For Swift, C#, Python and others the same two
functions need a thin C or [UniFFI](https://mozilla.github.io/uniffi-rs/) wrapper; the platform name
in `init` is fixed to `android` and has to become an argument. Contributions are welcome.

## LocalSend and Quick Share

Both work without pairing, a household or a `Node`:

| | `localsend::LocalSend` | `quickshare::QuickShare` |
|---|---|---|
| Works with | the LocalSend app, protocol v2 | Android and Samsung phones |
| Network | UDP multicast 224.0.0.167 and TCP, both port 53317 | mDNS `_FC9F5ED42C8A._tcp` and any TCP port |
| Limits | | same Wi-Fi only; the protocol is not published and can change |

`start`, `subscribe`, `peers`, `send`, `decide` are the same in both. Four rules:

- Give every program its own `data_dir`. It holds the LocalSend identity, and two programs with the
  same one do not see each other.
- A device is hidden until `show_for(time)`. Offer it as "visible for ten minutes", not as a
  permanent switch.
- Nothing is saved before `decide(session, true)`. Ask the person, with the sender and the files;
  with Quick Share also show the four digit PIN.
- LocalSend's port can be taken by the LocalSend app itself. Then start with port 0: sending works
  and the real port is announced.

## Making it native

Use what the system already has, before building your own:

| | Linux | Windows | macOS | Android | iOS |
|---|---|---|---|---|---|
| Send from other apps | file manager extension, `.desktop` action | Share target, Send to | Share extension | share sheet | Share extension |
| Notifications with buttons | `org.freedesktop.Notifications` | toast | UserNotifications | notification actions | UserNotifications |
| Being controlled | RemoteDesktop portal; X11 test extension | `SendInput` | Accessibility permission | accessibility service | not possible |
| Files of others as a folder | `webdav::serve`, opened as `dav://` | `webdav::serve`, opened in Explorer | `webdav::serve`, opened in Finder | app | Files extension |
| Start with the system | autostart entry or user service | Run key | login item | foreground service, boot receiver | not possible |

The Linux and Windows app uses the portal, `SendInput`, toasts and WebDAV today; the rest of the
table is a recommendation. `webdav::serve` needs an `Fs` built on `Node::files` and
`Node::read_file`; it listens on this computer only and its address contains a secret, so do not log it.

The clipboard is the person's: offer an incoming text in a notification, and copy it by itself only
from their own devices and only when they turned that on.

### iOS

iOS stops an app soon after it leaves the screen. Then the device is offline and what others send
waits on the household server, if there is one, until the app is opened (`pull_inbox`). Texts,
calls and control of the screen are not available to apps at all. Finding devices on the network
needs `NSLocalNetworkUsageDescription`, and multicast (LocalSend, mDNS) an
[entitlement from Apple](https://developer.apple.com/documentation/bundleresources/entitlements/com.apple.developer.networking.multicast).

## Packaging for Linux

```bash
cd desktop
npm ci
npx tauri build --no-bundle    # the program is in src-tauri/target/release
```

- Needs Rust, Node.js 20 and the development packages of WebKitGTK 4.1, GTK 3, Ayatana AppIndicator,
  librsvg and libxdo. The exact list for Debian and Ubuntu is in
  [`release.yml`](../.github/workflows/release.yml).
- `Cargo.lock` and `package-lock.json` are in the repository; vendor from them for offline builds.
- Set `version` in `desktop/src-tauri/tauri.conf.json` to the tag. In the repository it is a
  placeholder.
- The identifier is `dev.zimaconnect.desktop`. Data is in the user's data folder under that name;
  `ZC_DATA_DIR` moves it.
- The app looks for new versions on GitHub. Only an AppImage replaces itself; other installs get a
  link. There is no switch to turn the check off yet, so a package has to patch `updater.rs`.
- Firewall: pairing and transfers need no open port. LocalSend needs 53317 TCP and UDP, finding
  devices needs mDNS (5353 UDP), and Quick Share an incoming TCP port that changes.
- Flatpak has not been tried. It needs the network, notifications, the RemoteDesktop portal and
  access to the download folder.

The server is one program without other files: `cargo build --release -p zima-connect-hub` in
`core`. Run it as its own user, with `ZC_DATA_DIR` on storage that is backed up.

| Variable | Default | |
|---|---|---|
| `ZC_DATA_DIR` | `./data` | keys, household, queue, shelf |
| `ZC_DASHBOARD_PORT` | `9121` | plain HTTP, for a trusted network only |
| `ZC_HOUSEHOLD`, `ZC_SERVER_NAME` | `Home`, `Zima Connect Hub` | names |
| `ZC_OFFLINE` | | `1`: no relays, home network only |

## Staying compatible

- Skip what you do not know: fields, events, features.
- Send a new kind of request only to a device whose `about` lists the feature. Announce only what
  you really do.
- Do not invent requests under `zima-connect/1` on your own. Open an issue first, so that everybody
  implements the same one.
- Add a test in `core/zima-connect-net/tests`; `tests/raw` has helpers that play an older device.

Before a pull request, in `core`: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`,
`cargo test --all`.

## License

- `core` is [MPL-2.0](../core/LICENSE). You may use the library in any program, also a closed one or
  one in an app store. If you distribute it, say where its source is, and publish your changes to its
  files under the same license. Your own files stay yours.
- The apps in `desktop` and `android`, and the rest, are [GPL-3.0](../LICENSE). What contains their
  code has to be distributed under compatible terms.

For a package of the desktop app both apply: `GPL-3.0-only AND MPL-2.0`. Libraries it depends on have
licenses of their own. Speaking the protocol from your own code needs no license.
