# Automated verification: `--self-test` and `--test-driver`

The Windows and Linux desktop UI binaries (`freefall-windows-ui` /
`freefall-linux-ui`) carry two test entry points so an agent (or a CI job)
can verify a build without a human at the screen. Neither changes normal
behaviour: they are plain flags parsed before the shared CLI parser.

## 1. `--self-test DIR` — deterministic self-test

```sh
freefall-windows-ui.exe --self-test C:\Temp\ff-selftest
freefall-linux-ui --self-test /tmp/ff-selftest --self-test-no-ui
```

Runs the checks below against a **throwaway HOME** (`DIR/home`; settings,
keys, consent, memory, notes, brain logs and updates never touch the real
`~/.freefall`), a scripted brain on a free loopback port and the real
platform code. Writes `DIR/result.json` and prints it; exits `0` only when
every check passed. `--self-test-no-ui` skips nothing today; the windowed
pass is the separate `--live-ui` below. `--self-test-mic SECONDS` adds a real
microphone capture run (reports bytes captured). `FREEFALL_SELFTEST_KEEP=1`
keeps the throwaway home for inspection (it is removed on success
otherwise).

`result.json`: `{"ok": bool, "platform", "arch", "version", "failed": [names],
"facts": {...}, "checks": [{"name", "ok", "detail"}]}`.

| check | what it proves |
|---|---|
| `bundled_python_found` | the bundled brain Python is found next to the binary (an install has one; a cargo build reports where a venv was found instead) |
| `brain_command_line` | the brain command carries `--app-provider`, `--stt`, `--only-named-hosted`, the owner token env, `FREEFALL_EXIT_WITH_APP=1`, the key only as an env var (never an argument) and `FREEFALL_APP_KEYS` |
| `owner_proof` | app and brain proofs differ per role label, a matching proof compares equal, another token's proof does not |
| `running_apps` | the platform app list (process names of visible top-level windows) is callable, clean and sorted |
| `launch_at_login` | the real autostart store round-trips (state on, on, off, off); the original state is restored |
| `overlay_capture_affinity` | Windows: a hidden own window titled `Freefall Overlay 99` gets `WDA_EXCLUDEFROMCAPTURE`, reads it back and is restored to `WDA_NONE`; Linux: the no-op path |
| `pointer_readable` | the pointer reader returns a finite position (or reports headless when no display is set) plus the system DPI |
| `key_check_and_store` | the real HTTPS stack (WinHTTP / curl) hits a local server: `sk-good` → 200 `Valid`, `sk-bad` → 401 `Refused`; the key store saves, reloads, is private (0600) and sends the key only in the auth header |
| `microphone_enumerate` | WASAPI / ALSA device list |
| `speech_voices` | SAPI / `spd-say -L` voice list |
| `speech_test_reply` | a test reply is queued and stopped; the cloud engine is inactive without a key |
| `speech_fallback` | on-device transcription runs on a silent recording (Windows: System.Speech, hears nothing → error; Linux: plain no-recognizer message) |
| `update_check_and_download` | a signed local update feed (newer version 99.0.0) is prepared with the repo's `tests/fake_github.py`, the brain's `update check`/`download` verify the signature and SHA-256, and the UI's parser accepts the downloaded file (needs a Python with `cryptography`; skipped with a reason otherwise) |
| `update_install_gate` | install refused while a task runs, allowed when idle |
| `scripted_session_connect` | a real `Client` (fake OS backends) connects to the scripted brain, advertises `draw`, `live`, `voice.out`, `routines` |
| `scripted_first_look_scroll` | the onboarding first look (`scroll down`, dry-run, Demo) completes |
| `scripted_routine_candidate_and_catalog` | Private-mode user task offers a routine candidate; `routines.set` carried the catalog |
| `scripted_audio_in_end` | `audio_in` media frames (40 ms PCM16) total the sent bytes; `input.audio.end` with pointer triggers `speech_fallback`; Windows sends the transcript as `spoken` |
| `scripted_live_and_voice` | `live.start`/`live.stop` and a `voice_out` frame is queued for playback |
| `scripted_memory_set` | `memory.set` carries the context |
| `scripted_draw_marks` | a `draw` line (`box ... keep`) lands on the board |
| `scripted_pointer_tolerance` | the session takes the Assistive tolerance |

## 2. `--live-ui DIR` — real windows + screenshots (needs a display)

```sh
# Windows desktop, or Linux desktop / Xvfb with software GL:
freefall-windows-ui.exe --live-ui C:\Temp\ff-live
DISPLAY=:99 LIBGL_ALWAYS_SOFTWARE=1 freefall-linux-ui --live-ui /tmp/ff-live
```

Starts the real egui app against the scripted brain, then drives it through
the test driver: waits for `connected`, checks `overlay_count >= 1`,
screenshots the popover, opens Settings, Onboarding and History and
screenshots each, asks `scroll down`, prints the report length and quits.
Writes `DIR/live-ui.json` and `DIR/{popover,settings,onboarding,history}.png`
(egui framebuffer PNGs, not OS screen captures); exits 0 only when all steps
worked. `DIR/trace.jsonl` records every driver command.

## 3. `--test-driver PORT [--test-driver-dir DIR]` — agent control channel

Run the app normally with a loopback JSON HTTP server bound to `PORT` (`0`
picks a free port and prints it as `test-driver listening on
http://127.0.0.1:N (dir ...)` on stderr). Every command is executed on the
UI thread through the same action handlers the widgets use and appended to
`DIR/trace.jsonl`.

- `GET /hello` → `{"ok": true, "dir": "..."}` once the app is up.
- `GET /state` → the full snapshot (no secrets; `key_source` says whether a
  key is set, `saved_keys` lists vendor names only): connection, label,
  answer, tasks and steps, listening/mic level, live state, memory count,
  routine candidate/names, notes, running apps, key check/result, speech
  model states, update phase/note, windows open, consent, overlay count,
  overlays excluded, drawings count, pending confirm, settings (every field
  except keys) and the log tail.
- `POST /cmd` with a JSON body:
  - `{"cmd": "action", "action": "...", ...}` — `ask` (`text`), `stop`,
    `confirm` (`approved`), `mode` (`mode`), `provider` (`provider`),
    `key_save`/`key_check` (`vendor`, `key`), `key_remove` (`vendor`),
    `add_note` (`app`, `note`), `remove_note`/`ask_remove_note` (`app`),
    `confirm_remove_note`, `cancel_remove_note`, `save_routine`/`remove_routine`
    (`name`), `run_routine` (`name`), `dismiss_routine`, `test_voice`,
    `speech_install`/`speech_remove` (`id`), `speech_cancel`,
    `speech_refresh`, `update_action`, `install_update`, `talk_start`,
    `talk_stop`, `live_start`, `live_stop`, `dismiss_answer`, `insert_answer`,
    `replay` (`run`), `clear_memory`, `open_settings`/`close_settings`,
    `open_history`/`close_history`, `open_onboarding`/`close_onboarding`,
    `onboarding_next`/`onboarding_back`, `first_look`, `refresh_apps`,
    `reconnect`, `copy_report`, `report` (returns the diagnostic report
    text), `launch_at_login` (`on`), `shortcuts` (`open`, `talk`, `stop`),
    `pointer_tolerance` (`tolerance`), `set_settings` (`settings`: a JSON
    object of Settings fields; a model/voice change reconnects).
  - `{"cmd": "wait", "for": {...}, "timeout_ms": N}` — wait until every key
    matches the snapshot: exact match on any snapshot field (`connected`,
    `session`, `label`, `status`, `live`, `listening`, `update_phase_kind`,
    `onboarding_open`, `settings_open`, ...); `answer_contains`,
    `key_check_contains`, `live_detail_contains` do a case-insensitive
    substring match. Answers `{"ok": true, "state": ...}` or
    `{"ok": false, "timeout": true, "state": ...}`.
  - `{"cmd": "screenshot", "name": "popover"}` — egui screenshot of the root
    viewport saved as `DIR/<name>.png`; answers `{"ok", "path", "width",
    "height", "bytes"}`.
  - `{"cmd": "trace"}` → the recorded commands; `{"cmd": "quit"}` saves and
    exits the app.

Example (Python, driving a running UI):

```python
import json, urllib.request
def call(path, body=None):
    req = urllib.request.Request(f"http://127.0.0.1:{PORT}{path}",
        data=None if body is None else json.dumps(body).encode(),
        headers={"Content-Type": "application/json"})
    return json.load(urllib.request.urlopen(req, timeout=60))
call("/cmd", {"cmd": "wait", "for": {"connected": True}, "timeout_ms": 15000})
call("/cmd", {"cmd": "action", "action": "ask", "text": "scroll down"})
state = call("/cmd", {"cmd": "wait", "for": {"answer_contains": ""}, "timeout_ms": 1000})
call("/cmd", {"cmd": "screenshot", "name": "after"})
```

The channel is loopback (`127.0.0.1`) and unauthenticated: use it on a test
machine only, and prefer a throwaway `HOME`/`USERPROFILE` (as `--live-ui`
does) so settings and keys survive only the run.
