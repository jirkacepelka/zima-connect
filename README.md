# Zima Connect

Connects your computers and phones: files, clipboard, notifications, calls and texts, remote
control. At home and away, with your own server or without one.

It is also a toolkit: everything between devices, including LocalSend and Quick Share, is one Rust
library that distributions and other apps can build on. See
[Building on Zima Connect](docs/implementing.md).

## How it works

Devices talk **directly to each other**, encrypted end to end. There is no account and no port to
open. Each device has its own key; the path is found automatically: the home network first, a direct
connection over the internet when both sides allow it, otherwise a relay that passes on encrypted
data it cannot read.

The household server is **optional**. Two devices can be paired with a code and need nothing else.
The server adds:

- one list of people and devices, with rules for who may do what to whom,
- a queue for things sent to a device that is off (kept for two days, encrypted for that device),
- a personal shelf for files (**not** encrypted: whoever manages the server can read it),
- optionally your own relay, when the server has a public address.

## What it does

| | Windows, Linux | Android |
|---|---|---|
| Send files, texts, links | yes | yes |
| Copy received texts by itself | own devices, when turned on | own devices, when turned on |
| Receive while off (with a server) | yes | yes |
| Ring to find a device | yes | yes |
| Notifications of the phone | shows them | sends them |
| Calls and text messages of the phone | dial, answer, read, write | provides them |
| Screen of the phone | view and control, quality follows the line | provides it |
| Files of another device as a folder | yes | provides them |
| Touchpad, keyboard, media keys | is controlled | controls |
| LocalSend | send and receive | send and receive |
| Quick Share | send and receive | no |

LocalSend and Quick Share see a device only for ten minutes after you ask for it.

There is no app for macOS and iOS yet. What is ready for one and what these systems allow is in
[Building on Zima Connect](docs/implementing.md).

## Parts

| Directory | What it is |
|---|---|
| `core/zima-connect-net` | everything between devices: connections, household, queue, LocalSend, Quick Share |
| `core/zima-connect-hub` | the household server and its dashboard |
| `core/zima-connect-android` | the bridge between `zima-connect-net` and the Android app |
| `desktop` | app for Windows and Linux (Tauri 2, Svelte) |
| `android` | app for Android (Kotlin, Jetpack Compose) |
| `server` | Docker image and ZimaOS app of the server |

What travels between devices is described in [docs/protocol.md](docs/protocol.md).

## Installing

Apps are in [Releases](https://github.com/jirkacepelka/zima-connect/releases).

### Server

```bash
cd server
docker compose up -d
docker logs zima-connect
```

Open `http://<server>:9121`. The first time it asks for the code from the log and for a new
password. The dashboard uses plain HTTP: open it only from a network you trust.

### Building

```bash
cd desktop
npm install
npm run tauri build
```

The Android app needs the native library first, see `.github/workflows/release.yml`.

### Contributing

Before a pull request, run in `core`:

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --all
```

What to keep in mind so that older versions keep working is in
[Staying compatible](docs/implementing.md#staying-compatible).

## Security

- Connections between devices: QUIC with TLS 1.3. Both sides prove their key, so nobody in between,
  including relays, can read or change anything.
- Queue on the server: X25519, HKDF and AES-256-GCM for the one device that will read it, signed by
  the sender.
- The list of people and devices is signed by the server; devices check it with the key they learned
  when joining.
- Password of the dashboard: Argon2id, with growing waits after wrong attempts. A sign-in lasts 30
  days; changing the password ends all others.
- Keys are ordinary files in the app's own data folder, readable by your user account.

## License

- Everything in `core` (the library, the server and the Android bridge): MPL-2.0, see
  [core/LICENSE](core/LICENSE). Any program may use the library, also a closed one; changes to these
  files stay open.
- The rest, including the apps for Windows, Linux and Android: GPL-3.0, see [LICENSE](LICENSE).

## Acknowledgments

Inspired by [KDE Connect](https://kdeconnect.kde.org/).
