<p align="center">
  <img src="assets/icons/meeting-recorder.svg" alt="Meeting Recorder icon" width="96" height="96">
</p>

# meeting-recorder

A Linux tray app that watches your system audio, automatically detects when you're in a real
meeting (Discord, Google Meet, MS Teams, Slack huddles, Zoom, ...), and records it — with an
optional Google Calendar cross-check and a fully pluggable post-processing pipeline (Whisper,
diarization, upload, whatever you want) that runs as external commands you configure yourself.

## How it works

- **Audio detection**: reads live audio-routing info from PipeWire/PulseAudio via `pactl`
  (`pactl subscribe` for instant change events, `pactl list source-outputs|sink-inputs` for
  who's using the mic / producing sound). This is how it knows the mic just went active and
  which app is talking.
- **Platform detection**: matches the app name/binary against a configurable list
  (Discord, Teams, Slack, Zoom, Skype). For browser-based calls (Google Meet, Slack huddles,
  Teams web) it matches the tab title against `browser_meeting_titles`. The title comes from
  the browser's own audio stream (`media.name`, e.g. `Meet - Weekly sync`), which works on
  Wayland too. Window titles from `wmctrl` are also checked, but on Wayland it only sees
  XWayland windows.
- **Meeting vs. noise**: a confidence score (0-100) built from independent signals — mic active,
  known app producing audio, browser meeting-tab title, sustained duration — so a 2-second
  notification ping doesn't trigger a recording. Tunable via `confidence_threshold` and
  `min_duration_secs` in the config.
- **Recording**: `ffmpeg` capturing the default mic input and/or `@DEFAULT_SINK@.monitor`
  (everything currently playing), encoded to Opus (or MP3) in your recordings folder. With
  both, the file is stereo: your mic on the left channel, the call audio on the right, so the
  transcription hook can label who said what (see [Who said what](#who-said-what-me--them)).
- **Calendar cross-check (optional)**: see "Calendar backends" below.
- **Pipeline hooks (optional)**: after a recording finishes, each configured hook is run as
  `<command> <args...> <audio_file> <metadata.json>`. This is intentionally *not* baked into the
  recorder — wire in Whisper, a diarizer, a summarizer, an auto-uploader, or your own script.
  A ready-made transcription hook is included, `meeting-transcribe`, a separate binary that
  runs local Whisper or a cloud API (see [Transcription](#transcription)).
- **Tray icon**: a blue speech bubble when idle, red while recording. The menu shows today's
  recording count and duration, lets you force start/stop, and opens the config file or
  recordings folder. Note that force start/stop pins that state and turns off automatic
  detection until you click it again (or restart the app).
- **Notifications**: a desktop notification when a recording starts and when it's saved
  (`general.notify_on_start_stop`). With the `.desktop` file installed, Plasma keeps them in
  its notification history and lists "Meeting Recorder" in its per-app notification settings.
- **Clean shutdown**: stopping or restarting the service, logging out, or Quit from the tray
  finishes an active recording properly (file finalized, metadata written, hooks run) before
  exiting.
- **Startup system-info log**: on every launch, logs your session type (Wayland/X11), desktop
  environment (`XDG_CURRENT_DESKTOP`), and whether each external tool it depends on (`pactl`,
  `ffmpeg`, `wmctrl`, `curl`) is actually present on `PATH` — so a missing dependency shows up
  immediately in the logs instead of as a silent failure later.

## Calendar backends

Set `calendar.provider` in the config to one of:

- **`"none"`** (default) — no calendar cross-check.
- **`"ics"`** — reads local `.ics` calendar files directly. No OAuth, no network, no Google
  account required. This is the recommended option if you use **KDE's calendar (KOrganizer)**:
  with `ics.auto_discover_kde = true` (the default), the app scans `~/.config` for Akonadi's
  local ICal-resource config files and automatically reads whatever `.ics` file(s) they point
  at — zero extra setup if you already have a local ICS calendar added in KOrganizer. You can
  also point it at specific files/directories via `ics.paths` (works for Thunderbird calendars,
  vdirsyncer/davical-synced folders, or any plain `.ics` export).

  **Important limitation**: this only sees *local* ICS resources. If your KDE calendar syncs a
  Google/CalDAV/Exchange account through Akonadi's own sync agents, those events live in
  Akonadi's internal database, not a flat file — Akonadi doesn't expose event contents over
  simple D-Bus calls, and reading its internal store properly would require linking against KDE
  Frameworks/Qt, which this lightweight Rust daemon deliberately avoids. Two ways around that:
  add a second, separate local ICS calendar in KOrganizer for this tool to read, or use the
  `google` provider below to talk to the same account directly.

- **`"google"`** — talks to the Google Calendar API directly via OAuth (see setup below). Use
  this if you want to cross-check a Google account that isn't (or can't be) mirrored as a local
  `.ics` file.

### Google Calendar setup (one-time, optional)

1. Create a Google Cloud project, enable the **Google Calendar API**.
2. Create an OAuth 2.0 Client ID of type "Desktop app" — this gives you `client_id` and
   `client_secret`.
3. Use the OAuth 2.0 Playground (or any installed-app OAuth flow) to authorize the
   `https://www.googleapis.com/auth/calendar.readonly` scope with that client, and exchange the
   authorization code for a **refresh token**.
4. Put all three values into `config.toml` under `[calendar.google]` and set
   `calendar.provider = "google"`.

The app only ever calls the read-only `events.list` endpoint on your primary calendar, to look
for an event whose time window currently overlaps "now".

## Install

### 1. System dependencies

- `pactl`: from `pipewire-pulse` (or `pulseaudio-utils` on PulseAudio systems). Required.
- `ffmpeg`, built with PulseAudio input support (the default on Arch/Manjaro, Fedora, Debian,
  Ubuntu). Required.
- `wmctrl`: optional; window-title matching on X11. Browser meetings are detected without it.
- `curl`: only if you use the Google Calendar cross-check.
- A StatusNotifierItem tray host. KDE Plasma and most desktops have one built in; stock GNOME
  needs the "AppIndicator and KStatusNotifierItem Support" extension.

To build you also need Rust from [rustup](https://rustup.rs). Distro packages are often too
old. No system libraries are needed to build; all dependencies are pure Rust.

```bash
# Arch / Manjaro
sudo pacman -S --needed pipewire-pulse ffmpeg wmctrl
# Debian / Ubuntu
sudo apt install pipewire-pulse ffmpeg wmctrl
# Fedora (ffmpeg from RPM Fusion, or the stock ffmpeg-free package)
sudo dnf install pipewire-pulseaudio ffmpeg-free wmctrl
```

### 2. Build and install

```bash
./install.sh
```

This builds a release binary and installs, for your user only (no root):

| What | Where |
|---|---|
| binary | `~/.local/bin/meeting-recorder` |
| desktop entry | `~/.local/share/applications/meeting-recorder.desktop` |
| systemd user service (enabled + started) | `~/.config/systemd/user/meeting-recorder.service` |
| transcription hook | `~/.local/bin/meeting-transcribe` (plus `~/.local/share/meeting-recorder/hooks/*.sh`, wrappers for older configs) |

The app installs its own icons into `~/.local/share/icons/hicolor/scalable/apps/` on startup.
Change the binary location with `BIN_DIR=~/bin ./install.sh`. Other flags:

- `--no-service`: skip the systemd unit, if you'd rather start it some other way
  (e.g. KDE Autostart).
- `--no-build`: install an existing `target/release/meeting-recorder` without rebuilding.
- `--uninstall`: remove everything above. Your config, recordings, stats and logs are kept.

**Updating**: `git pull && ./install.sh`. Restarting during a call is safe: the current
recording is finished and saved first, and a new one starts once the call is detected again.
The call still ends up split across two files.

### Manual install

```bash
cargo build --release
install -Dm755 target/release/meeting-recorder ~/.local/bin/meeting-recorder
install -Dm755 target/release/meeting-transcribe ~/.local/bin/meeting-transcribe   # transcription hook
cp packaging/meeting-recorder.desktop ~/.local/share/applications/   # set Exec= to the binary path
cp packaging/meeting-recorder.service ~/.config/systemd/user/        # set ExecStart= if not ~/.local/bin
systemctl --user daemon-reload
systemctl --user enable --now meeting-recorder.service
```

Install the desktop entry even if you never launch it from the menu. Plasma only keeps an
app's notifications in its history when it can match them to an installed `.desktop` file.

## Running

As a service (after `./install.sh`):

```bash
systemctl --user status meeting-recorder
systemctl --user restart meeting-recorder
journalctl --user -u meeting-recorder -f
```

Or run the binary in a terminal: `~/.local/bin/meeting-recorder` (stop the service first, or
two copies will both record).

On first run it writes a default config to `~/.config/meeting-recorder/config.toml` and starts
watching. Recordings land in `~/Recordings/meetings/` by default, each with a `.json` metadata
file next to it.

## Logs

Logs go to two places:

- **stderr** (so `journalctl --user -u meeting-recorder -f` when running as a service), at the
  level set by `RUST_LOG` (default `info`).
- **a daily-rotated file** in `~/.local/state/meeting-recorder/logs/meeting-recorder.YYYY-MM-DD.log`
  (14 days kept), at `info,meeting_recorder=debug` by default. You can override this with
  `MEETING_RECORDER_FILE_LOG`, using the same syntax as `RUST_LOG`.

At `info`, every detection state change is logged with its confidence, its reasons and the
current mic/audio streams. That covers meeting candidates, candidates that drop out before
`min_duration_secs`, start/stop, ffmpeg pid/exit status/output size, and force-override
changes. So "why didn't this call get recorded?" can usually be answered from one log. At
`debug` you also get every audio-stream change. At `trace` you get every tick and raw
`pactl subscribe` event. Panics are written to the file log with a backtrace.

## Configuration

Edit `~/.config/meeting-recorder/config.toml`. Key sections:

- `[detection]` — add/remove known apps (`known_apps`), browser meeting-title matches
  (`browser_meeting_titles`), confidence threshold, minimum duration.
- `[recording]` — output directory, capture mode (`mic` / `call_audio` / `both`), format
  (`opus` / `mp3`), and `separate_channels` (default `true`: with `both`, mic on the left
  channel and call audio on the right instead of mixed together; set `false` for the old
  mixed recording).
- `[pipeline]` — commands to run after each recording, e.g. transcription. See
  [Post-processing pipeline](#post-processing-pipeline) and [Transcription](#transcription)
  below.

- `[calendar]` — set `provider = "ics"` (for KDE/local calendars) or `"google"`, plus the
  matching `[calendar.ics]` or `[calendar.google]` sub-table. See "Calendar backends" above.

## Post-processing pipeline

After each recording is saved, every hook in `[pipeline]` runs in order as:

```
<command> <args...> <audio_file> <metadata_json>
```

- `metadata_json` is the `.json` file next to the recording: start/end time, duration,
  platform, detection confidence, the matched calendar event title if any, and for split
  recordings `"channels": ["me", "them"]` (who is on each audio channel; absent when mixed).
- Hooks run in the background, so a long transcription doesn't stop the next meeting from
  being detected and recorded.
- A hook that fails or can't be started is logged with its stderr. If it has
  `required = true`, the hooks after it are skipped for that recording.
- Each hook's start, duration and exit status are in the log (`grep hook` in the log file).
- A desktop notification is shown when each hook finishes ("<name> done") or fails
  ("<name> failed", with the last lines of its stderr). Turn this off with
  `notify = false` under `[pipeline]`.
- Hooks are killed if the app stops mid-run (service restart, logout). Re-run them by hand
  on the recording if needed.
- `meeting-transcribe` skips a recording whose transcript files (every format in
  `--formats`) already exist, so re-running it never transcribes (or pays for) the same call
  twice. Pass `--force` to redo one. Transcripts are only moved
  into place once complete, so a killed run doesn't leave a half-written file behind.
- Because hooks run in order, later hooks can use earlier hooks' output (e.g. a summarizer
  that reads the `.txt` transcript).

## Transcription

`install.sh` installs `meeting-transcribe` next to `meeting-recorder` (in `~/.local/bin`)
([source](src/bin/meeting-transcribe/)). It's a pipeline hook that transcribes a recording,
locally with Whisper or with a cloud speech-to-text API, and writes the transcript next to it:

```
2026-11-24_12-49-51_Google-Meet.opus
2026-11-24_12-49-51_Google-Meet.opus.json
2026-11-24_12-49-51_Google-Meet.txt     <- "[00:00:01] Me: ..." / "[00:00:07] Them: ..."
2026-11-24_12-49-51_Google-Meet.srt     <- with timestamps
```

Whisper itself (or the API call, via `curl`) and `ffmpeg` run as external programs, so the
binary stays small. `meeting-transcribe --help` lists every option.

### Enable it

In `~/.config/meeting-recorder/config.toml`, local Whisper:

```toml
[pipeline]
enabled = true

[[pipeline.hooks]]
name = "transcribe"
command = "/home/you/.local/bin/meeting-transcribe"
args = ["--model", "small", "--language", "en"]
required = false
```

or a cloud API (see [Cloud APIs](#cloud-apis) for the key):

```toml
[[pipeline.hooks]]
name = "transcribe"
command = "/home/you/.local/bin/meeting-transcribe"
args = ["--provider", "groq", "--language", "en"]
required = false
```

`command` must be an absolute path (no `~`). Then `systemctl --user restart meeting-recorder`
(not mid-call: it splits the recording). Config files created by a recent version already
contain the local hook, disabled; just set `enabled = true`. Use one transcription hook, not
two, unless you want two transcripts.

Older configs that point at `~/.local/share/meeting-recorder/hooks/whisper-transcribe.sh` or
`cloud-transcribe.sh` keep working: those are now wrappers around `meeting-transcribe` with
the same options.

### Options

Put them in the hook's `args`.

| Option | Default | Meaning |
|---|---|---|
| `--backend` | `auto` | `whisper.cpp`, `faster-whisper`, `openai` (the openai-whisper CLI) or `cloud`. `auto`: cloud if `--provider` is given, otherwise the first local Whisper installed, in that order |
| `--model` | `base` / per provider | local: `tiny`, `base`, `small`, `medium`, `large-v3`, `large-v3-turbo`, `.en` variants, or a ggml file path; cloud: see [providers](#supported-providers) |
| `--language` | `auto` | spoken language code (`en`, `uk`, `de`...). Setting it avoids wrong auto-detection on calls that start quietly or in another language |
| `--formats` | `txt,srt` (local), `txt` (cloud) | any of `txt`, `srt`, `vtt`, `json` |
| `--speakers` | `auto` | `auto`, `on`, `off`: label who said what, see [Who said what](#who-said-what-me--them) |
| `--speaker-names` | `Me,Them` | labels for your side and the call side |
| `--echo` | `auto` | `auto`, `duck`, `off`: handling of call audio the mic picked up from speakers |
| `--clean` | `on` | drop text Whisper likely made up, see [Made-up text](#made-up-text) |
| `--min-seconds` | `10` | skip recordings shorter than this |
| `--force` | off | transcribe (and pay) again even if the transcript files already exist |
| `--threads` | all cores | local: CPU threads |
| `--vad` | `auto` | local: skip silence with voice activity detection. whisper.cpp needs the VAD model file (`auto` = on when it exists); faster-whisper has it built in |
| `--vad-model` | `<models dir>/ggml-silero-v5.1.2.bin` | whisper.cpp: path to the Silero VAD model |
| `--provider` | `openai` | cloud: `openai`, `groq`, `openrouter` or `custom` |
| `--base-url` | per provider | cloud: API base URL; required for `custom` (e.g. `http://192.168.1.10:8000/v1`) |
| `--api-key-file` | `~/.config/meeting-recorder/<provider>.key` | cloud: file containing only the key |
| `--prompt` | none | cloud: names and jargon to help spelling, e.g. `"Kubernetes, PostgreSQL, Anna Kowalski"` |
| `--chunk-minutes` | `20` | cloud: upload in pieces of this length (`0` = whole file) |
| `--chunk-overlap` | `10` | cloud: seconds the pieces overlap, see [Cloud APIs](#cloud-apis) |

### Test it

Run it by hand on an existing recording. It's the same command the app runs:

```bash
meeting-transcribe --model small \
  ~/Recordings/meetings/<recording>.opus ~/Recordings/meetings/<recording>.opus.json
```

After the next real call, check the log for `running pipeline hook 'transcribe'` and
`hook 'transcribe' completed in Ns`. If it failed, the log line (and the "failed"
notification) includes the error: missing model, Whisper not on `PATH`, API error, etc.

### Local Whisper

`meeting-transcribe` works with whichever of these three you have installed:

| Implementation | Good for | Install |
|---|---|---|
| **[whisper.cpp](https://github.com/ggml-org/whisper.cpp)** (recommended) | Fast on CPU, no Python. GPU builds (CUDA, Vulkan) available. | AUR `whisper.cpp`, or build from source (below) |
| **[faster-whisper](https://github.com/Softcatala/whisper-ctranslate2)** | Fast, Python-based, NVIDIA GPU via CUDA | `pipx install whisper-ctranslate2` |
| **[openai-whisper](https://github.com/openai/whisper)** | The reference implementation. Slowest on CPU, large PyTorch install | `pipx install openai-whisper` |

**whisper.cpp from source** (any distro; needs `git`, `cmake` and a C++ compiler):

```bash
git clone https://github.com/ggml-org/whisper.cpp
cd whisper.cpp
cmake -B build && cmake --build build -j --config Release
install -m755 build/bin/whisper-cli ~/.local/bin/
```

whisper.cpp also needs a model file, which is looked up in
`~/.local/share/whisper.cpp/models/` (override with `WHISPER_CPP_MODELS`, or pass a full path
as `--model`):

```bash
mkdir -p ~/.local/share/whisper.cpp/models
curl -L -o ~/.local/share/whisper.cpp/models/ggml-base.bin \
  https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base.bin
```

Also download the Silero voice activity detection (VAD) model (under 1 MB). With it, silence
is cut out before Whisper sees it. Without it, Whisper tends to invent text in quiet stretches
("Дякую за перегляд!", "Thanks for watching", fake subtitle credits) or repeat one line for
minutes:

```bash
curl -L -o ~/.local/share/whisper.cpp/models/ggml-silero-v5.1.2.bin \
  https://huggingface.co/ggml-org/whisper-vad/resolve/main/ggml-silero-v5.1.2.bin
```

It's used automatically when the file is there (`--vad auto`). whisper.cpp also always gets
`-mc 0 -sns`, which stops repetition loops. In a test on a 3-minute clip, VAD removed all
invented lines and halved the run time.

**GPU (whisper.cpp).** On Arch/Manjaro, `sudo pacman -S ggml-vulkan` adds a Vulkan backend
that `whisper-cli` uses automatically, including on integrated AMD graphics. On a Ryzen 7
5800U's built-in Radeon, `large-v3-turbo` ran about 4× faster than on all CPU cores, and a
39-minute call took ~6 minutes with VAD (38 minutes CPU-only, without VAD).

faster-whisper and openai-whisper download models automatically the first time they're used.

Choosing a model: `base` is fast and fine for clear English. `small` is a good default for
meetings. `medium` and `large-v3-turbo` are noticeably better with accents, crosstalk and
non-English speech, but much slower on CPU; use them if you have a GPU. Only one local
transcription runs at a time; if two calls end close together, the second waits.

Whisper is found on `PATH`. The systemd service's `PATH` may not include `~/.local/bin`, so
if the log says `no Whisper found on PATH`, add
`Environment=PATH=%h/.local/bin:/usr/local/bin:/usr/bin` to
`~/.config/systemd/user/meeting-recorder.service` and run `systemctl --user daemon-reload`.

### Cloud APIs

With `--provider` (or `--backend cloud`) the recording is sent to a cloud speech-to-text API
instead.

> **Privacy:** this uploads the audio of everyone on the call to a third party. Make sure the
> other participants are OK with that, and check the provider's data retention and training
> policy. Local Whisper keeps everything on your machine.

#### Supported providers

Any provider with an OpenAI-compatible `/audio/transcriptions` endpoint:

| `--provider` | Default model | Other models | API key from |
|---|---|---|---|
| `openai` | `gpt-transcribe` | `whisper-1` (older, deprecated) | [platform.openai.com](https://platform.openai.com/api-keys) |
| `groq` | `whisper-large-v3-turbo` (fast, cheap) | `whisper-large-v3` (more accurate) | [console.groq.com](https://console.groq.com/keys) |
| `openrouter` | `openai/gpt-transcribe` | `openai/whisper-1`, `openai/gpt-4o-mini-transcribe` | [openrouter.ai](https://openrouter.ai/settings/keys) |
| `custom` | set `--model` | anything the server offers | depends on the server |

`custom` with `--base-url` covers other OpenAI-compatible services and self-hosted servers
(e.g. a Whisper server on another machine in your network). Model names and prices change;
check the provider's docs.

OpenRouter model names carry a vendor prefix (`openai/...`); its chat-only audio models
(Gemini, `gpt-audio`) don't work on this endpoint. OpenRouter refuses audio requests while
the account balance is under $0.50 (HTTP 402). In a test on a 53-minute call,
`openai/gpt-transcribe` took ~80 s and cost ~$0.24, and `openai/whisper-1` took ~3 min and
cost ~$0.32.

Claude and most chat LLMs can't take audio input, so they can't do the transcription step.
They are good at the next step: summarizing the `.txt` transcript. Add that as another hook
after the transcription hook.

#### API key

Put the key in a file only you can read. Don't put it in `config.toml`, because hook
arguments are visible in `ps`:

```bash
install -m 600 /dev/null ~/.config/meeting-recorder/openai.key   # or groq.key, openrouter.key, custom.key
$EDITOR ~/.config/meeting-recorder/openai.key                     # paste the key, save
```

`~/.config/meeting-recorder/<provider>.key` is read by default (override with
`--api-key-file`). Without a key file it falls back to `OPENAI_API_KEY`, `GROQ_API_KEY`,
`OPENROUTER_API_KEY` or `TRANSCRIBE_API_KEY` in the service's environment. The key is passed
to `curl` through a private temporary file, never on the command line.

#### Timestamps

`srt`, `vtt`, `json` and the [Me/Them split](#who-said-what-me--them) need segment
timestamps (the API's `verbose_json`). Only Whisper models return them: `whisper-1`
(OpenRouter: `openai/whisper-1`) and Groq's `whisper-large-v3*`. The `gpt-*-transcribe`
models return plain text only: asking them for `srt`/`vtt`/`json` fails before anything is
uploaded, and the transcript isn't split by speaker (a note says so). You can't have both
best accuracy (`gpt-transcribe`) and timestamps from one run; for timestamps use
`args = ["--provider", "openrouter", "--model", "openai/whisper-1", "--formats", "txt,srt"]`.

#### Long calls, failures and cost

- **Chunks.** OpenAI and Groq's free tier accept at most 25 MB per request. The audio is
  re-encoded to 16 kHz mono Opus (speech doesn't need more), roughly 10–15 MB per hour, and
  uploaded in 20-minute pieces, so any length of meeting works.
- **Overlap.** Neighbouring pieces overlap by 10 s (`--chunk-overlap`), so a sentence cut at a
  boundary is heard whole by one of them. The duplicate is removed when they're joined: by
  time with timestamps, by matching the repeated words for plain-text models. In a test with
  1-minute pieces, the joined transcript matched a single-upload run except for words Whisper
  heard differently.
- **Resume.** Each piece's response is kept in `~/.cache/meeting-recorder/transcribe/` until
  the transcript is written. If a run fails part-way (network, rate limit, service restart),
  running it again only uploads the missing pieces. `--force` starts from scratch.
- **Cost.** The log line at the end says how much audio was uploaded, how many pieces were
  reused, and the provider-reported cost when the API returns one (OpenRouter does):
  `uploaded 53.2 min of audio in 3 request(s), provider-reported cost $0.2400`.

### Who said what (Me / Them)

With `capture_mode = "both"` and `separate_channels = true` (the defaults), your mic is
recorded on the left channel and the call audio on the right. Each side is transcribed on its
own, then the two are merged by time:

```
[00:00:01] Me: Hi, can you hear me? I wanted to talk about the database migration today.
[00:00:07] Them: Yes, I can hear you fine, the migration is almost done.
[00:00:12] Me: Great, let's schedule the rollback test for Thursday afternoon.
```

`.srt` cues start with `Me: ` / `Them: `, `.vtt` uses voice tags (`<v Me>`), and `.json` is
`{"segments": [{"start", "end", "speaker", "text"}]}` (`speaker` is null for a mixed
recording). Rename the sides with `--speaker-names "Anna,Team"`.

- **Only two sides.** "Them" is everyone else on the call. Telling the remote people apart
  needs a diarization model, which isn't built in.
- **Older recordings** (mixed, no `channels` in the `.json`) are transcribed without labels.
  `--speakers off` does the same for new ones.
- **Cloud**: needs a model with [timestamps](#timestamps). Each side is uploaded separately,
  so a call costs about twice as many audio minutes.
- **Speakers instead of headphones**: the mic also records the call audio, so their words
  would be transcribed as yours too. With `--echo auto` this is checked (the log says
  `echo check: 0.85 of the call side's words also heard on the mic`). From 0.4 up, your side
  is transcribed again, turned down while the other side is loud. That also loses what you
  say while they talk, which is why it isn't done for every recording. `--echo duck` always
  does it (one run instead of two), `--echo off` never does. Echo cancellation in PipeWire
  (`module-echo-cancel`) avoids the problem at the source.
- **Order is per segment.** Whisper returns segments of a sentence or a few, so a quick
  "yeah" while the other person talks shows up after their segment, not inside it.
  Occasionally one long segment spans two of your turns.
- **Listening**: in headphones you hear yourself on the left and the call on the right.

### Made-up text

Whisper learned from subtitled video, so on silence, noise or music it sometimes writes text
nobody said. With `--clean on` (the default) these are removed, and listed in the hook's
output (`dropped [312.0s] "Thanks for watching!" (typical invented phrase)`):

- non-speech tags like `[BLANK_AUDIO]`, `(music)`, `♪`;
- segments Whisper itself rates as probably silence (no-speech probability > 0.6 and low
  confidence; reported by the cloud APIs, faster-whisper and openai-whisper, not whisper.cpp);
- whole segments that are typical inventions: "Thanks for watching", "Please subscribe",
  "Дякую за перегляд", "Продолжение следует", subtitle credits (Amara.org, DimaTorzok...);
  "Thank you" alone is kept, people say it in meetings;
- repetition loops ("I think I think I think ...") collapsed to one, and a segment that
  repeats the previous one word for word dropped.

This only catches the typical patterns. On pure noise without VAD, Whisper can still invent
plausible sentences ("I'm going to go to the bathroom.") that no text rule can tell from
speech, and whisper.cpp's token probabilities didn't separate them either. VAD is what
prevents those: keep the VAD model installed (whisper.cpp) or `--vad auto` (faster-whisper).

## Troubleshooting

- **A call wasn't recorded.** Check the log for that time:
  `grep -E "detection changed|candidate|starting|stopping|WARN|ERROR" ~/.local/state/meeting-recorder/logs/meeting-recorder.$(date +%F).log`.
  Each `detection changed` line shows the confidence score, why it was given, and which
  streams were active. A browser call stuck around 35 means the tab title didn't match any
  `browser_meeting_titles` entry; add a substring of the tab title (shown in the line as
  `Firefox[firefox]{"..."}`). Also check for a `suppressed by a force-stop override` warning.
- **No tray icon.** On GNOME, install the AppIndicator extension. Otherwise run the binary in
  a terminal and look for `tray icon service started` or a tray error.
- **Notifications aren't kept in history / no app icon on them.** Install the desktop entry
  (`./install.sh` does it) and log out and back in, or run `kbuildsycoca6` on KDE.
- **Empty or very short files.** Look for `ffmpeg exited ... wrote N bytes` and `ffmpeg:`
  warnings in the log. Make sure `ffmpeg -f pulse -i default -t 3 /tmp/t.opus` works.

## Notes on consent

Recording calls can have legal implications depending on your jurisdiction (some places require
all-party consent) and may violate the ToS of some platforms if you record others without
telling them. This tool records your own machine's audio; how and when you use those recordings
is on you.

## Project layout

```
src/
  main.rs        - wires everything together: detection loop, recorder lifecycle, tray thread
  logging.rs     - tracing setup: stderr + rotating file log, panic hook
  system_info.rs - logs session type, desktop environment, and tool availability at startup
  audio.rs       - pactl-based mic/app-audio snapshot + subscribe watcher
  window.rs      - active window titles (wmctrl) for browser-based meeting detection
  detector.rs    - platform + meeting-confidence scoring
  recorder.rs    - ffmpeg process lifecycle (start/stop)
  pipeline.rs    - metadata file + external hook runner
  calendar/
    mod.rs       - dispatches to whichever provider is configured
    google.rs    - Google Calendar cross-check (via curl, no heavy HTTP deps)
    ics.rs       - local .ics file cross-check, with Akonadi/KDE auto-discovery
  stats.rs       - daily recording stats, persisted to ~/.local/share/meeting-recorder/stats.json
  state.rs       - shared app state (Arc<Mutex<..>>) used by both the tray and main loop
  tray.rs        - ksni system tray icon/menu
  icons.rs       - bundled icons: tray pixmaps, SVGs installed to ~/.local/share/icons
  config.rs      - TOML config schema + defaults
assets/icons/    - idle / recording icons: SVG sources + PNG renders for the tray
packaging/
  meeting-recorder.service - systemd --user unit (installed by install.sh)
  meeting-recorder.desktop - desktop entry (installed by install.sh)
install.sh       - build + per-user install / update / uninstall
src/bin/meeting-transcribe/ - the transcription hook binary
  main.rs        - flow: metadata, skip/lock, Me/Them split + echo check, writing outputs
  opts.rs        - command-line options (--help text)
  local.rs       - whisper.cpp / faster-whisper / openai-whisper as external programs
  cloud.rs       - OpenAI-compatible API via curl: overlapping chunks, resume cache, cost
  segment.rs     - the transcript model (timed segments per side), merge, echo detection
  clean.rs       - removal of text Whisper made up
  render.rs      - txt / srt / vtt / json output
  audio.rs       - ffmpeg helpers (channel extraction, ducking, chunks), locks, temp dirs
examples/hooks/
  whisper-transcribe.sh    - old hook path, wrapper around meeting-transcribe
  cloud-transcribe.sh      - old hook path, wrapper around meeting-transcribe --backend cloud
```

The tray PNGs are rendered from the SVGs. After editing an SVG, regenerate them:

```bash
for n in meeting-recorder meeting-recorder-recording; do for sz in 22 32 48 64; do
  rsvg-convert -w $sz -h $sz assets/icons/$n.svg -o assets/icons/png/$n-$sz.png; done; done
```

## License

Released into the public domain under [the Unlicense](LICENSE). See
[CONTRIBUTING.md](CONTRIBUTING.md) for how to report issues.
