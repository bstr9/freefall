# Freefall clients for Windows and Linux

Rust workspace: `core` (shared, OS-neutral), `windows`, `linux`. The macOS
client is the Swift package in `app/` (moving to `clients/macos/`). Layout,
technology choice and first tasks: `MONOREPO.md`.

```
make test-clients       # every Rust test, plus end-to-end runs against the real brain with the fake model
make test-windows       # Windows crate only
make check-windows      # type-check the real Windows backends from any OS (needs the msvc target in rustup)
make test-linux         # Linux crate only
make check-linux        # type-check the Linux backends for x86_64 Linux from any OS (rustup target)
make e2e-linux          # Linux only: real backends against Xvfb, at-spi2-core and GTK windows
make appimage-linux     # Linux x86_64 only: AppImage with the bundled brain (never published)
make build-clients      # release binaries
```

The Windows client's real backends, its fixture app, end-to-end test and MSI
packaging: `windows/README.md`.

Every test runs on any OS: the OS seams (`core/src/backend.rs`: capture,
accessibility, input, process identity) have fakes (`core/src/fakes.rs`) that
never capture the real screen or touch the real pointer or keyboard. The
end-to-end tests start the brain with the scripted fake model
(`scripts/fake_brain.py`, loopback only, no key) when `FREEFALL_PYTHON` points
at a Python with the brain installed; `make test-clients` sets it.

Try a client against a local brain, with the fakes:

```
cargo run --manifest-path clients/Cargo.toml -p freefall-linux -- --fake --text "show me a dry run"
```

Modes: dry-run (the default), background (needs `--private`: it acts only on
the bound app), guide (explain, point and draw; the client refuses every
acting command itself) and drive (moves the real mouse and keyboard; every
run asks for a fresh yes in the terminal, or takes `--drive-consent` on the
command line; a Windows or Linux drive run needs the bundled brain the
client started itself, or `drive_allowed = true` in the brain's config when
the brain was started by hand, since the brain ignores `drive_consent` from
any other client).

## Desktop UI (Windows and Linux)

`clients/ui/` is the Rust counterpart of the macOS app's shell, built on
`egui`/`eframe` (one code base for Windows and Linux):

- **Popover** (`freefall-windows-ui` / `freefall-linux-ui`): header with
  status, ask field, the four-mode selector, Now (task steps with their
  clocks), the answer card (Copy), Recent tasks, History, Settings and Quit.
- **Companion overlay**: one transparent, click-through, always-on-top viewport
  per display; the Drop follows the pointer, flies to actions, shows the
  label pill (with Stop) and the confirmation pill (countdown ring, Cancel /
  Now; approvals in the first 0.5 s are ignored, a timeout means no), a
  speech bubble for `say`, and Guide marks (point, circle, arrow, highlight,
  clear) and `ink.draw` marks.
- **Drawing (`draw` capability)**: the UI advertises `draw`, so the brain can
  send the full drawing set (`x-draw`): boxes, highlights, circles, ellipses,
  lines, curved arrows, smoothed strokes, numbered steps, label pills, text,
  glass notes, the markdown answer card (headings, lists, code; Copy and
  close), pen and marker ink drawn at a pace with the Drop following, `erase`
  (by `@id` or rect) and `clear`. Drawings are placed from the frame mapping
  or an element table (`box #N`), bounded by the board limits (24 on screen,
  8 kept) and never drawn over a password field (`draw_secure_field`; only
  the bound target's secure field frames are read, in Private mode). A click
  on a drawing or its close button dismisses it (`draw.event dismissed`),
  one Esc clears them (`draw.event cleared`), and Settings can pause drawing
  (`draw_paused` / `draw.event paused`). `draw.visible` is advertised only
  when the Settings switch "Let the model see the overlay and its drawings"
  is on: the overlay is then part of the captured frames; otherwise the UI
  asks Windows to exclude its overlay windows from capture
  (`WDA_EXCLUDEFROMCAPTURE`; on Linux X11 the overlay is in the root-window
  grab).
- **Tray icon**: a status line (Ready / Working with the elapsed task time),
  Show Freefall (Ctrl+Shift+Space), Stop task, checkable Pause drawing and
  Show the companion, History…, Settings… and Quit; left click toggles the
  popover, and closing the popover hides it to the tray (only Quit ends the
  app). The global shortcut Ctrl+Shift+Space toggles the popover too.
- **Popover position** is remembered (`ui-settings.json`), and a session the
  brain closed reconnects by itself (2 s, 4 s, 8 s, then every 30 s) unless
  the user stopped it. A picked model whose key is missing says so in the
  popover with a one-click Open Settings link.
- **Push to talk & answers**: the mic button or holding Ctrl+Shift+M
  records from the microphone (WASAPI on Windows; ALSA's default capture
  device on Linux, loaded at run time), resamples to 24 kHz mono PCM16 and
  sends it as `audio_in` media frames; releasing sends `input.audio.end`
  with the pointer position, and the brain transcribes with the speech
  model chosen in Settings and runs the spoken request (or a spoken
  "stop"). The answer card has **Type it** (`answer.insert` into the focused
  field of the app, through the safety gate) beside Copy, and a Recent task
  can be clicked to run again (`task.activate`). The consent screen names
  the voice with the screen and text.
- **Live mode**: the popover's Live row (provider in Settings or the
  brain's default) opens the microphone continuously and streams `audio_in`
  frames while screen frames keep flowing; the brain's `live.state`,
  `live.transcript` and `live.activity` are shown (who is speaking, the newest
  line, the provider and fps). The UI advertises `live` and (when spoken
  replies are on) `voice.out`; the Live agent's `voice_out` PCM16 frames play
  back (Windows: winmm waveOut, Linux: aplay) and can be interrupted by the
  user speaking or Stop. Live is refused while speech-to-text stays on this
  computer (the brain refuses it too).
- **Spoken replies**: with Settings' *Speak answers and Live replies aloud*
  on, every `say` is spoken (Windows: SAPI `ISpVoice`; Linux: `spd-say` from
  speech-dispatcher), stopped on Stop or before push-to-talk. Off by default.
- **Memory**: Settings keeps a small local memory of the user's recent tasks
  and stated preferences (`~/.freefall/memory.json`, 0600 in 0700), ported
  from the macOS app: secret-like tokens and password text are never kept,
  the context is sent to the brain only via `memory.set` while memory is on
  and after consent, and Clear memory empties both sides.
- **Saved routines**: a UI session advertises `routines`; after the brain
  answers `session.created.routines == true` it sends the local catalog
  (`routines.set`) only once consent is accepted. The catalog lives in
  `~/.freefall/routines.json` (0600 in 0700, same validation as the brain:
  no coordinates, raw keys or secrets, a typed word refers to a word of the
  original request). In Private mode a finished user task that the brain
  sends a `routine` candidate for is offered in the popover for review and
  explicit saving (never replayed tasks, model-added tasks, Guide or
  full-screen sessions). Saved routines can be run with **Run** in the
  popover or in Settings (`run <name>` with `routine_only`, so a missing or
  stale name is refused by the brain instead of becoming a new prompt), and
  removed in Settings.
- **Per-app notes**: Settings lists, adds and removes short notes per app
  (`~/.freefall/app-notes.json`, the same file the brain's `freefall notes`
  command uses; 10 apps, 5 notes each, 200 characters). Notes reach the model
  only while that app is the target or the one in front, never turn
  confirmations off, and can be turned off for the session
  (`session.create.app_notes = false`).
- **History & report**: the History window has a search box, tasks grouped by
  day and a detail pane with each action's six clocks, **Replay in Dry-run**
  (`task.activate`) and **Copy log**. Settings > About has **Copy a report**
  (app/system versions, mode, model and whether a key is provided, the last
  task's state and the allowlisted brain log lines — keys removed, quoted
  text blanked, home shortened; never a request title, screen content or
  key). The bundled brain starter writes its output to
  `~/.freefall/brain.log` (rotated to `brain.1-3.log`, 0600).
- **Models, keys and voice (macOS parity)**: Settings > Model has the
  provider picker, the benchmark picks (`model_picks.json`: best overall,
  best value, best local with their numbers), the Demo notice, and the
  ChatGPT plan check (`codex login status`, with "Sign in with ChatGPT").
  API keys are checked with one free request before they are saved to
  `~/.freefall/keys.json` (0600, folder 0700; keys are never in
  `ui-settings.json`, logs or arguments and go only to the brain this UI
  starts as environment variables; `FREEFALL_APP_KEYS` marks them for the
  brain). Settings > Voice has the speech-to-text language picker, the
  on-device speech models (`freefall speech-model status|install|remove`:
  Parakeet v3, Canary 180M Flash, Whisper Small/Turbo) with progress and
  per-model Download/Remove, and spoken replies: engine (on this computer or
  OpenAI cloud; falls back to the system voice without a key or on failure),
  voice list (SAPI voices / `spd-say -L` / OpenAI voices), rate and
  **Play a test reply**. Settings > General has Companion speed (careful to
  fast); Settings > Safety has pointer tolerance (Sensitive / Standard /
  Assistive, applied to the running session, Background keeps Standard).
- **Updates (check, download, install)**: the tray menu and Settings >
  Startup run `freefall update check --json` (opt-in daily or on demand),
  then `update download` (signed manifest + SHA-256 verified by the brain,
  progress shown), then install and restart: a Windows MSI runs with
  `msiexec /i`; a Linux AppImage replaces itself and restarts; no task may be
  running (`installGate`). The tray item follows the phase (Check / Download
  / Restart to Install) and the daily check never downloads by itself.
- **On-device speech fallback**: when the brain's speech-to-text and every
  downloaded local model fail, an `audio` error carrying `speech_fallback`
  makes the app transcribe its own copy of the push-to-talk recording on this
  computer (Windows: built-in System.Speech recognition; Linux: a plain
  message to pick a model) and send it as a spoken request
  (`input.text.append` with `spoken: true`), never sending audio anywhere new.
- **Onboarding**: five pages (what is sent and to whom with Private mode,
  agent with the first-look dry run "scroll down" and key check,
  permissions and stop keys, voice with a test reply, practice); the
  consent screen of each session still comes before the first frame.
- **Startup, keys and device**: Settings > Startup can open Freefall at login
  (Windows: `HKCU\...\Run`; Linux: `~/.config/autostart/freefall-ui.desktop`,
  launching `--hidden` so only the companion and tray start), check for a
  newer release once a day or on demand (`freefall update check --json`,
  which only tells you; nothing is downloaded), and rerun the first-run
  onboarding (welcome, model, voice, safety; the consent screen still comes
  before the first frame). Settings > Keys edits the global shortcuts
  (`global-hotkey` names; Esc twice always stops everything); Settings >
  Microphone lists the capture devices (WASAPI friendly names on Windows,
  ALSA PCM names on Linux) and accepts a typed device name/id. Settings >
  Safety sets the confirmation countdown cap (1–10 s, applied to the running
  session; the pill still refuses approvals in the first 0.5 s, and a
  timeout still means no).
- **Drawings in the frames**: Settings lets the model see the overlay and
  drawings (`draw.visible`, the overlay is then in the screenshots) or hides
  Freefall's own overlay from capture (Windows: `WDA_EXCLUDEFROMCAPTURE` on
  the overlay windows; Linux X11 has no per-window exclusion, the overlay is
  in the root-window grab).
- **Settings** (saved in `~/.freefall/ui-settings.json`, private folder):
  companion, drawing pause, Private mode and app, Drive consent, safety
  confirmations, model (`vendor:model`), API key, speech-to-text and language,
  safety checker and the brain URL. The API key typed there is never written
  to disk, logs or arguments: it lives in this process only and is passed as
  an environment variable to the brain this UI starts (`--app-provider`,
  `--decider`, `--stt`, `--stt-language`); changing the model, key or voice
  restarts that brain. A key already in the environment (`OPENROUTER_API_KEY`
  and the brain's other key variables) is used as before; keyless local
  models (Ollama, whisper-local, parakeets) need none.
- **Consent screen** before the first frame (same disclosure as the terminal
  gate, remembered per recipient set in `~/.freefall/client-consent.json`).
  Nothing is captured or sent before Accept.
- The popover is the root window; the overlay viewports are created when the
  brain's `session.created` reports the displays. Mouse pass-through switches
  on while the pointer is away from a pill, so the overlay never blocks
  clicks meant for other apps.

Build and test:

```
cargo build --manifest-path clients/Cargo.toml -p freefall-linux --bin freefall-linux-ui
cargo test --manifest-path clients/Cargo.toml -p freefall-ui
cargo check --manifest-path clients/Cargo.toml -p freefall-windows --bin freefall-windows-ui --target x86_64-pc-windows-msvc
```

Testing hooks: `freefall-*-ui --self-test DIR` runs a deterministic self-test
with a throwaway HOME and a scripted brain and writes `DIR/result.json`;
`--test-driver PORT` opens a loopback JSON control channel (state, actions,
wait, screenshots) for an automated agent; `--live-ui DIR` opens the real
windows, screenshots them through egui and writes `DIR/live-ui.json`. See
`clients/ui/TESTING.md` for every check and command.

On Linux the UI needs an OpenGL-capable display (X11 or Wayland with
XWayland for the transparent overlay; pure Wayland has no click-through
overlay, so the companion then stays in its own window). The UI relies on a
system CJK font (Noto Sans CJK, WenQuanYi or Microsoft YaHei) for Chinese
text; the default egui fonts have none.

`--mode` and `--private APP` work as on the command line; the UI reconnects
when the mode changes (as the macOS app does) and remembers the Settings from
one run to the next (command line flags win for that run).

Packaging: the Windows MSI ships `bin\freefall-windows-ui.exe` (and the Start
menu entry `freefall.cmd` starts it when present; a missing UI falls back to
the terminal client), and the Linux AppImage ships `usr/bin/freefall-linux-ui`
(`Freefall.AppImage ui`, or the desktop launch with no terminal, starts it;
`FREEFALL_UI=0|1` picks explicitly). Both UI binaries start the bundled brain
themselves with the Settings chosen in the UI, using the owner-token
handshake, and restart it when the model, key or voice changes.

## Linux client

```
freefall-linux [--brain URL] [--text TEXT] [--mode dry-run|background|drive|guide]
               [--private NAME|pid:N] [--yes] [--drive-consent] [--max-width N]
```

Screenshots are scaled down by a whole factor to at most 1920 px wide.
`--max-width N` (320 to 7680) sets another cap. A vision model on this
computer (Ollama, LM Studio, vLLM) can take over a minute to read a 1920 px
screenshot on a small GPU or the CPU; `--max-width 1280` sends 960 px on a
1920-wide screen and answers much sooner (public #1225). The brain gives a
model server on this computer up to 300 s per read, and a timeout with one
names this flag.

| Part | X11 | Wayland |
|---|---|---|
| Full screen (default) | root window, RandR monitors | ScreenCast portal, monitor source, PipeWire (`pipewire` feature) |
| Private mode (fail closed) | the target's own window pixmaps (Composite) on a black frame; windows by `_NET_WM_PID` plus /proc start time; a window shows only after Damage reports the app redrew all of it since its pixmap was made (first redirect, map, resize) | ScreenCast portal, window source (the compositor streams that one window) |
| Accessibility (Private mode only) | AT-SPI over zbus, only connections whose pid (and start time) is the target, checked again for every bus name met while walking; password text never read; full-screen runs never touch AT-SPI | same |
| Background mode | AT-SPI Action (a press-like action only, never "action 0"), EditableText, Component.GrabFocus; pointer and keyboard untouched; coordinate input refused | same |
| Drive mode | XTest (refused while the user holds a modifier) | RemoteDesktop portal |
| Esc twice | XInput2 raw events; XTest input is tagged as the agent's | GlobalShortcuts portal stop shortcut (default Super+Esc), stops everything at once; counts only when the compositor reports the keys it bound |

Background mode needs a working stop monitor: without one (no XInput2, or a
stop shortcut the compositor did not bind) only dry-run and guide run.
Portal calls time out (10 s for a call, 120 s for a dialog answer).
After the Wayland portal opens the stream, Freefall waits up to 5 seconds
for the first usable PipeWire frame. If the portal omits the stream size
or reports an empty size, Freefall uses the frame dimensions.
The capture links only to the portal's own stream: by its `pipewire-serial`
(ScreenCast v6), or, from an older portal, by the node id that session
returned, and only when the portal's PipeWire remote lists that node. If it
does not, capture is refused; it never falls back to another node, such as
a camera.
Frames come as 32-bit RGB in shared memory or, for compositors that share
only DMA-BUFs and require a modifier (niri), as linear DMA-BUFs, which the
CPU reads directly. Tiled DMA-BUF layouts are not offered. If the compositor
and Freefall find no format in common, PipeWire's error ("no more input
formats") stops capture at once instead of after the 5 seconds.

`--private NAME` matches /proc comm, the executable name, X11 WM_CLASS or the
AT-SPI application name; two running instances are refused (use `pid:N`).
The client sends `platform: "linux"` in session.create (the core derives it
from the client name).

What has run where:

- macOS: every pure part (pixels and JPEG, window ownership, paint tracking,
  the AT-SPI walk over a scripted bus, key maps, XInput2 mapping, portal
  parsing, target resolution, the stop-monitor rule) is unit-tested;
  `make check-linux` type-checks and clippy-checks all Linux code except the
  `pipewire` module.
- Real Linux (Ubuntu 24.04, Xvfb, throwaway machine): `scripts/e2e.sh`
  passes, and `pw.rs` type-checks against libpipewire. The Wayland portals
  at runtime have not run; the AppImage script has run there (see the PR).
- Wayland Private mode: the portal does not say which process owns the
  window the user picked, so the binding is the user's pick in the dialog.

The AppImage script remaps build paths in the binary (`--remap-path-prefix`),
drops pip's `direct_url.json`, and fails if the home or repo path appears in
the client, the brain or its metadata.

Hosted services (public #1250): the brain the AppImage or the Windows client
starts by itself keeps the shell's keys but runs with `serve
--only-named-hosted`, so the safety check and speech-to-text use a hosted
model only when you named one (`decider` / `stt` in the config file,
`FREEFALL_DECIDER` / `FREEFALL_STT`, `--decider` / `--stt`). Both
clients print at the start of every run which hosted services the brain sends
the screen, text or audio to, from its `session.created`; a job an older brain
does not report is printed as "an unknown service". `Freefall.AppImage brain`
and `freefall-brain.cmd` run by hand do not add the flag.

Consent before the first frame: a run without `--text` connects, prints
"connected, no screen sent" and exits. It sends no frame, and the client
builds no screen or input backend for it (on Wayland no screen-share dialog).
A real run with `--text` names those hosted services, and the brain itself
when `--brain` is on another machine, then waits for Enter before its first
frame (`--yes` accepts without asking; no terminal and no `--yes` sends no
frame). What is shared and how to stop is printed after the yes. The yes is
kept per recipient in `~/.freefall/client-consent.json`
(`%USERPROFILE%\.freefall` on Windows), and a run that names a service not
accepted yet asks again, as the Mac app's disclosure does. `--fake` runs send
the fixture frame and do not ask. Drive mode asks a fresh yes on every run
(type `drive`, or pass `--drive-consent`); unlike the recipients, it is never
remembered.

Owner proof: a launcher that starts the brain (AppRun, `freefall.cmd`, the
Windows client's own start) gives it a fresh 32-byte token in
`FREEFALL_OWNER_TOKEN`, and the client the same token with
`FREEFALL_OWNER_BRAIN` naming that brain's URL. The client proves the token
with HMAC-SHA256 over a fresh nonce in `session.create` and stops with "brain
not verified" before any frame unless the brain proves it back in
`session.created` (the Mac app's handshake, `core/src/owner.rs`). A brain the
launch did not start is used but named: "brain not verified: this launch did
not start the brain". The Windows client starts its brain on the next free
port when another program (not a Freefall brain) holds the asked one.
`FREEFALL_OWNER_BRAIN` names the brain the token is for, so a token in the
environment is never offered to a brain at another address. Until the proof
matches, the client acts on nothing the brain sends. A brain started with a
token serves only the Freefall that started it, so a second launch while it
runs (a second AppImage, Start menu entry or terminal run) is refused: the
client says another Freefall is running and to close it first, and exits 3.

Dependencies are pinned exactly in `Cargo.toml` and fixed with checksums in
`Cargo.lock`; build with `--locked`. Add one only pinned, with a reason.
Linux: `x11rb` 0.13.2, `zbus` 5.13.2 (pure Rust), `jpeg-encoder` 0.6.1 (pure
Rust, all OSes), `pipewire` 0.9.2 (optional, needs libpipewire-0.3 and clang).
