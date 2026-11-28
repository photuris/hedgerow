# Hedgerow: notes for agents

Read `README.md` first. This file holds what the code does not say.

## Shape

- Rust workspace, edition 2024. `hedgerow-core` holds all logic. `hedgerow-gui`
  is a GPUI Kit view (built by the `gpui-desktop-apps` skill), with a tokio
  runtime beside GPUI for the session: it sends `session::Command`s and
  re-reads the `Store` when the session broadcasts `Update::StoreChanged`. The
  GUI never talks to the radio.
- `radio::Radio` is an enum: `Mesh` wraps `meshcore_rs::MeshCore`, `Fake` is an
  in-memory radio for tests and UI test mode. `meshcore-rs` has no public
  constructor for a custom transport, so the fake sits at this enum.
- Notifications: `hedgerow_core::notify::Notifier` decides every post from the
  store, with the clock passed in, so its tests control time.
  `crates/hedgerow-gui/src/notifier.rs` only feeds it events and shows what it
  returns. Keep timing and filtering logic in core.
- The session is an actor task. A connect attempt runs as a spawned task. The
  actor keeps handling commands while it is pending.
- The original build plan and its review history are in the gitignored overseer
  ledger (`.overseer/runs/2026-10-14-mvp/`), present on the original machine.
  The doc comments in `crates/hedgerow-core/src` are the live contract.

## Rules that bit us

- **Never touch a real radio from a test or an automated run.** Tests use
  `Connector::Fake`. Only `examples/probe.rs` talks to hardware, and it only
  reads. The owner's radio settings must not change by accident.
- **Never drive the desktop session.** No `hyprctl`, `wtype`, `ydotool`, cursor
  or focus tools. An agent's `hyprctl repl` call crashed the owner's Hyprland
  once. Test UI behavior with headless GPUI tests (`#[gpui_kit::test]` in
  `crates/hedgerow-gui/src/ui_tests/`).
- The store is history, not a cache. Messages pulled off the radio queue exist
  nowhere else. Schema changes migrate forward. Never drop tables.
- Everything in the store is scoped by node id, the radio's 64-hex public key.
- A channel thread names a slot (`ThreadId::Channel(idx)`), but the store keys
  channel history by the slot's secret. A different channel in the same slot
  starts empty. A channel that moves to a new slot keeps its history.
  `Store::message` returns `None` for a row whose channel is not installed.
  Read the channel-identity doc comments in `store.rs` before you change
  channel code.
- Every mutating radio operation is a raw frame sent with
  `send_multi(&frame, &[<expected>, EventType::Error], ..)`. An `Error` frame
  is `Error::Rejected` (the device changed nothing). A timeout or transport
  failure is `Error::Radio` (the outcome is unknown). After an unknown channel
  write the session reconnects, so the slot map is read again.
- `meshcore-rs` is vendored with three patches (contact URI hex encoding, reply
  subscription before enqueue, BLE link-loss detection). Keep
  `vendor/meshcore-rs/PATCHES.md` current. `bluez-async` (Linux BLE, under
  `btleplug`) is vendored with one patch: no panic when a D-Bus match is
  already gone at disconnect. Keep `vendor/bluez-async/PATCHES.md` current.
  Vendored crates are excluded from the workspace, so workspace clippy does
  not lint them.
- `std::env::set_var` only in a synchronous `main`. Tests use the `_at` and
  `open_memory` entry points.
- GPUI Kit: text fields forward through `views/input.rs` and are written from
  state only for a replacement or a refresh while unfocused; the shell's focus
  net (`views/layers.rs`) keeps focus inside the topmost open layer or the
  shell; layers are drawn by the shell with the `Modal` key context on dialog
  cards; tokio futures run on the tokio runtime handle, and GUI delays run on
  GPUI timers.

## Checks before claiming done

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
```

A GUI smoke run opens a real window. Do it only when a person is watching the
screen:

```sh
HEDGEROW_UI_TEST=1 HEDGEROW_EXIT_AFTER_MS=4000 cargo run -p hedgerow-gui
```

## graphify

This project has a knowledge graph at graphify-out/ with god nodes, community
structure, and cross-file relationships.

When the user types `/graphify`, use the installed graphify skill or
instructions before doing anything else.

Rules:
- For codebase questions, first run `graphify query "<question>"` when
  graphify-out/graph.json exists. Use `graphify path "<A>" "<B>"` for
  relationships and `graphify explain "<concept>"` for focused concepts. These
  return a scoped subgraph, usually much smaller than GRAPH_REPORT.md or raw
  grep output.
- Dirty graphify-out/ files are expected after hooks or incremental updates;
  dirty graph files are not a reason to skip graphify. Only skip graphify if
  the task is about stale or incorrect graph output, or the user explicitly
  says not to use it.
- If graphify-out/wiki/index.md exists, use it for broad navigation instead of
  raw source browsing.
- Read graphify-out/GRAPH_REPORT.md only for broad architecture review or when
  query/path/explain do not surface enough context.
- After modifying code, run `graphify update .` to keep the graph current
  (AST-only, no API cost).
