# Protocol

The source of truth is `core/zima-connect-net/src/proto.rs`. This page is the overview.

## Connections

[iroh](https://www.iroh.computer/) connects devices by their public key (Ed25519), over QUIC with
TLS 1.3. The application protocol is `zima-connect/1`. Devices on one network find each other with
mDNS; elsewhere iroh tries a direct path and falls back to a relay.

Devices that announce `keep` hold one connection for all requests while the app is in use. Older
ones (up to 0.5.5) open a connection for each request.

## Messages

Each request has its own two-way stream:

1. the request: length (4 bytes, big endian, at most 4 MB) and JSON with the field `t`,
2. for some requests, raw data right after it (`file`, `shelf_put`, `deposit` of a file),
3. the answer in the same form, for some requests followed by raw data (`shelf_get`, `fetch`, reading in `files`).

A request has to keep arriving: ten seconds without data end it. Raw data has no time limit.

| Between devices | |
|---|---|
| `pair` | pair two devices with a code, no server needed |
| `ping`, `battery` | is it there, how is it |
| `clipboard`, `open_url`, `notify`, `file` | send something |
| `ring`, `ring_stop` | find a device |
| `remote` | touchpad, keyboard, media keys |
| `sms`, `sms_push`, `phone`, `phone_push` | texts and calls of a phone |
| `files`, `screen` | files and screen another device shares; the screen (`watch`) is one lasting stream, see `screen.rs` |

| To the server | |
|---|---|
| `join`, `leave`, `rename`, `color` | membership |
| `sync` | the signed list of people, devices and rules, if it changed |
| `admin` | changes by a person who may manage the household |
| `shelf_put`, `shelf_list`, `shelf_get`, `shelf_delete` | the personal shelf |
| `deposit`, `inbox`, `fetch`, `ack` | the queue for devices that are off |

`changed` goes from the server to devices that announce `push`: something new, come and look.

## Versions

Unknown fields are skipped. Every answer may carry `about` with the level and the features (`can`)
of its sender; a new kind of request goes only to a device that announced it. An unknown request
is answered with an error with the code `unknown_request`. Errors have a `code` for programs and a
`message` for people.

## Who may do what

A device answers only devices it is paired with or that are in the same household, and in a
household only what the rules between the two people allow. Everybody else may only `pair` or, on a
server, `join`, both with a valid code.

## Queue

An item is encrypted for the receiving device (ephemeral X25519, HKDF-SHA256, AES-256-GCM; files in
64 KiB pieces) and signed by the sender together with sender, receiver and kind. The server sees
those, the size and the time. It keeps an item for two days. The receiver checks the signature and
the rules, remembers what it already took over, and confirms with `ack` only after saving.
