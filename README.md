# Hedgerow

A desktop chat client for [MeshCore](https://meshcore.co.uk) companion
radios. It's written in Rust, with a GPUI Kit desktop GUI. A hedgerow is
a living mesh strung between fields.

![Hedgerow showing the Public channel, with channels and direct messages in the sidebar](docs/screenshot.png)

This is a first pass. It covers chat in channels and direct threads,
unread tracking, contacts, channels, and device settings. GPS, maps, room
servers, repeater administration, and telemetry are not in it yet.

## Features

- Connects over Bluetooth LE, USB serial, or TCP (WiFi companion firmware).
  You pick the transport in Settings > Connection.
- Shows channels and direct-message threads in a sidebar with an inset
  raised connection status card (click to open Device or Connection
  settings, with a quick Reconnect button when offline), unread badges,
  channel previews with sender names, and a soft highlight on the current thread.
  The window title shows the total unread count.
- Virtualized chat view with 5-minute same-author message clustering,
  circular monogram avatars, hairline-flanked day separators, delivery
  state for direct messages (pending, sent, delivered, failed), "Load older
  messages" pagination, and smart auto-scroll with a "Jump to latest" pill
  when scrolled up. Hover a message for floating quick-actions or
  right-click to copy its text, mention `@[Sender]` in channels, or Retry a
  failed send. Each channel sender gets a stable color mapped from the
  active theme's harmonized 6-hue palette, keeping text readable in both
  light and dark themes.
- Unified raised composer card with per-thread drafts, Enter to send
  (Shift+Enter for a newline), and a live LoRa byte-budget meter.
- Marks a thread read when you open it. Right-click a thread to mark it
  read or unread, or use "Mark all read".
- Archives a direct-message thread: right-click it and choose Archive. The
  thread moves into a collapsed "Show archived (n)" group under the direct
  messages, and its messages are marked read. The history stays. Right-click
  an archived thread and choose Unarchive to put it back; the next message
  in either direction also brings it back.
- Keeps every message in a local SQLite database, so history survives
  restarts and works offline. Single-transaction indexed skip-scan
  snapshots (iterative two-step range-seek thread discovery plus two
  indexed lookups per active thread), split domain revisions, incremental
  chat appends, and LRU thread switching keep navigation responsive on
  large histories.
- Searches messages with an SQLite FTS5 trigram index. Type two or more
  characters in the box at the top of the sidebar (or press Ctrl+F, Cmd+F
  on macOS) to list matching messages, newest first, up to 200. Queries of
  three or more characters use the FTS5 trigram pre-filter with exact
  case-insensitive verification over message text and sender names. Click a
  result to open its thread at that message. Click the clear button or
  press Escape to clear the box and bring back the view you were in.
- The sidebar resizes and collapses. Drag the divider between the sidebar
  and the main area to set its width (180 to 480 px, saved in
  `config.toml` as `ui.sidebar_width`). Press Ctrl+B (Cmd+B on macOS) or
  use the panel button to hide or show it. The collapsed state is not
  saved.
- Keyboard navigation and Command Palette: press Ctrl+K (Cmd+K on macOS) to
  open the grouped Command Palette for jumping to threads, contacts, and
  actions. Alt+Up and Alt+Down cycle conversations, Alt+Shift+Up and
  Alt+Shift+Down jump between unread conversations, Ctrl+1..Ctrl+9
  (Cmd+1..Cmd+9 on macOS) switch directly to a visible thread, and Ctrl+,
  (Cmd+, on macOS) opens Settings. Buttons with a shortcut show it in their
  tooltip.
- Raises desktop notifications for direct messages and for channel
  messages that mention your radio's name (`@[Name]` or `@Name`), while
  the window does not have focus. Each conversation raises at most one
  notification a minute; messages that arrive inside that minute are
  summed up in one notification when it ends ("#test (3 new)"). Right-click
  a conversation to change this: a channel can notify on mentions only,
  on every message, or never; a direct thread can notify or be muted. A
  muted conversation shows a crossed-out bell. On Linux, clicking a
  notification opens its conversation.
- Virtualized contacts list: search, filter by kind, sort by Kind, Name,
  Path, or Heard, click a key prefix to copy the full public key, see
  contact table capacity warnings on radios that report an exact limit
  below 255, message, share as a `meshcore://` URI, import a URI, reset a
  path, remove, and send adverts.
- Channels: add hashtag channels (the key comes from the name), add
  private channels with a generated or pasted key, and remove channels.
- Device settings: name, TX power, frequency, bandwidth, spreading factor,
  coding rate, manual contact adding, advert location, and multiple acks.
  Every change goes through a confirmation dialog that lists it.
- Follows the Omarchy theme when it is present, else the system light or
  dark scheme, using theme-harmonized 6-hue chromaticity across sender
  avatars, channel icons, and tinted badges.

## Layout

| Path | What it is |
|---|---|
| `crates/hedgerow-core` | All logic: config, SQLite store, radio wrapper (real and fake), session actor, demo fixtures. |
| `crates/hedgerow-gui` | The `hedgerow` binary: a GPUI Kit desktop view over the core. |
| `assets/icon` | The SVG icon masters. |
| `packaging/` | Generated icons (Linux, macOS, Windows), the Linux launcher entry, and the Arch `PKGBUILD`. |
| `scripts/render-icons.sh` | Renders the icons in `packaging/` from `assets/icon`. |
| `vendor/bluez-async` | [`bluez-async`](https://github.com/bluez-rs/bluez-async) 0.8.2 (MIT or Apache-2.0) with one patch. `PATCHES.md` lists it. |
| `vendor/meshcore-rs` | [`meshcore-rs`](https://github.com/andrewdavidmackenzie/meshcore-rs) 0.2.0 (MIT) with three patches. `PATCHES.md` lists them. |

## Build and run

```sh
cargo build --workspace
cargo test --workspace
cargo run -p hedgerow-gui        # the app
```

On Linux the GUI needs a Vulkan or OpenGL driver, a Wayland or X11 session,
and BlueZ for Bluetooth.

### macOS app bundle

On a Mac with Xcode or the Command Line Tools installed, run:

```sh
./scripts/bundle-macos.sh
```

The script builds `dist/Hedgerow.app` and signs it ad hoc. It runs on the
Mac that built it. Another Mac needs a Developer ID signature and
notarization. The `Info.plist` holds the Bluetooth usage text. macOS asks
for Bluetooth permission the first time the app connects.

macOS hides Bluetooth addresses from apps. Use the radio's advertised
name, for example `MeshCore-MYNODE`, or click Scan in Settings >
Connection.

## Install

**Arch / Omarchy.** Build and install the package:

```sh
cd packaging/arch && makepkg -si
```

This builds the latest commit on GitHub, not your local changes. It
installs the binary, the launcher entry, and the icons. Remove it with
`sudo pacman -R hedgerow-git`.

**macOS.** Run `./scripts/bundle-macos.sh` (see above). The bundle carries
`Hedgerow.icns`, so Finder and the Dock show the Hedgerow icon.

**Windows.** There is no installer yet. Notifications still appear under
PowerShell's name. `packaging/windows/hedgerow.ico` is ready for an
installer.

## First run

1. Pair the radio with the operating system first, if it uses Bluetooth.
2. Start `hedgerow`.
3. Open Settings > Connection.
4. Select the transport. For Bluetooth, type the device name or address,
   or click Scan and choose the radio.
5. Click Save. Hedgerow saves the settings and connects.

The app connects again on its next start when "Connect automatically on
start" is on. On macOS, use the Bluetooth device name, because macOS does
not expose Bluetooth addresses.

Only one client can use a radio's Bluetooth link at a time. Disconnect
the phone app before you connect Hedgerow.

## Data

Data lives in `$HEDGEROW_DATA_DIR`, default `~/.local/share/hedgerow`
(the platform data directory on macOS and Windows):

- `config.toml`: the connection settings and UI options.
- `hedgerow.db`: the message history, contacts, and channels, scoped by
  the radio's public key.
- `hedgerow.log`: the log, also written to stderr, panics included. At
  start, a log over 5 MB moves to `hedgerow.log.1`. `RUST_LOG` sets the
  level, for example `RUST_LOG=info,hedgerow_core=debug`.

The radio holds incoming messages in a queue until a client fetches them.
Hedgerow fetches them and stores them in `hedgerow.db`. After that, the
phone app does not get them. Back up `hedgerow.db` if the history matters
to you.

```toml
# config.toml
[connection]
transport = "ble"          # "ble", "serial", or "tcp"
ble_device = "AA:BB:CC:DD:EE:FF"   # or the advertised name, e.g. "MeshCore-MYNODE"
serial_port = ""
baud = 115200
tcp_host = ""
tcp_port = 5000
auto_connect = true

[ui]
decorations = "auto"       # "auto", "on", or "off"
```

## UI test mode

`HEDGEROW_UI_TEST=1 hedgerow` runs on an in-memory store with a fake
radio full of demo data. It never reads or writes the config or the log, and it never
touches Bluetooth or serial ports. These variables help with automated
checks:

| Variable | Effect |
|---|---|
| `HEDGEROW_EXIT_AFTER_MS=<n>` | Exit with code 0 after n milliseconds. |
| `HEDGEROW_START_VIEW=<view>` | Open `thread:channel:<idx>`, `thread:contact:<prefix>`, `contacts`, or `settings:<connection\|device\|channels>`. |

`scripts/screenshot.sh [view] [out.png]` retakes `docs/screenshot.png` in this
mode, on a private Xvfb display and session bus, so no window opens on your
desktop. It needs `xorg-server-xvfb` and ImageMagick.

## Hardware check

`examples/probe.rs` connects, reads the device report, the channel names,
the contact count, and the radio's own contact URI, then prints JSON. It
changes nothing on the radio.

```sh
cargo run -p hedgerow-core --example probe -- --ble AA:BB:CC:DD:EE:FF
```

## Known limitations

- Connecting can take up to 30 seconds over Bluetooth. A Disconnect during
  that time takes effect at once in the UI. The app closes the link when
  the attempt finishes.
- `meshcore-rs` reports a contact capacity of at most 255. The device
  panel shows `≥255` for that value.
- Views read from single-transaction indexed skip-scan snapshots
  (iterative range-seek thread discovery plus two indexed lookups per
  active thread), split domain revisions, incremental chat appends, and an
  LRU thread view cache over a dedicated SQLite WAL reader, while FTS5
  trigram message search runs off the UI thread; cold cache misses and
  older-history page loads still read SQLite synchronously.
- Direct messages are not resent automatically. Use Retry on a failed
  message.
- Some radios reboot when a program opens their USB serial port. The
  LilyGo T-LoRa Pager does this. Use Bluetooth for those radios.
- Notifications on Windows appear under PowerShell's name, and clicking
  one does nothing, until Hedgerow has an installer that registers it
  with Windows. On macOS, clicking a notification does not open the
  conversation, and Hedgerow cannot tell when macOS refuses to show one.
  Notifications identify themselves as the `.app` bundle's ID
  (`io.github.photuris.hedgerow`), so use the bundle that
  `scripts/bundle-macos.sh` builds.
- When the app falls far behind on radio events, it can skip the
  notification for a few messages. The messages are still stored and
  marked unread.

## Not in this first pass

GPS and maps, room-server login, repeater administration, telemetry, path
discovery and trace, private-key export or import, packages for
distributions other than Arch, a Windows installer, and a notarized macOS build.
