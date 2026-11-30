//! Command-line options. Hooks are called as `<command> <args...> <audio> <meta.json>`, so the
//! last two arguments are always the recording and its metadata; everything before is options.

use anyhow::Result;
use std::fmt;
use std::path::PathBuf;

pub const USAGE: &str = "\
meeting-transcribe: transcribe a meeting-recorder recording, locally with Whisper or with a
cloud speech-to-text API, and write the transcript next to it:
  2026-11-24_12-49-51_Google-Meet.opus -> 2026-11-24_12-49-51_Google-Meet.txt / .srt / ...

usage: meeting-transcribe [options] <audio_file> <metadata_json>

Engine:
  --backend NAME        auto | whisper.cpp | faster-whisper | openai (the openai-whisper CLI)
                        | cloud.  auto: cloud if --provider is given, otherwise the first local
                        Whisper installed, in that order                          (default: auto)
  --model NAME|PATH     local: tiny, base, small, medium, large-v3, large-v3-turbo, *.en, or a
                        ggml .bin path for whisper.cpp                            (default: base)
                        cloud: gpt-transcribe (openai), whisper-large-v3-turbo (groq),
                        openai/gpt-transcribe (openrouter)
  --language CODE|auto  spoken language, e.g. en, uk, de                          (default: auto)

Local (whisper.cpp / faster-whisper / openai):
  --threads N           CPU threads                                               (default: all)
  --vad auto|on|off     whisper.cpp: skip silence with voice activity detection, so Whisper
                        doesn't invent text there. auto = on if the model exists  (default: auto)
  --vad-model PATH      Silero VAD model (default: <models dir>/ggml-silero-v5.1.2.bin)

Cloud (any OpenAI-compatible /audio/transcriptions endpoint):
  --provider NAME       openai | groq | openrouter | custom                     (default: openai)
  --base-url URL        API base, required for custom (e.g. http://localhost:8000/v1)
  --api-key-file PATH   file containing only the key
                        (default: ~/.config/meeting-recorder/<provider>.key, falling back to
                        $OPENAI_API_KEY / $GROQ_API_KEY / $OPENROUTER_API_KEY / $TRANSCRIBE_API_KEY)
  --prompt TEXT         names / jargon to help spelling, e.g. \"Kubernetes, Anna Kowalski\"
  --chunk-minutes N     upload in pieces of N minutes (25 MB request limit; 0 = whole file)
                                                                                    (default: 20)
  --chunk-overlap SECS  pieces overlap by this much, so a sentence cut at a boundary is heard
                        whole in one of them; the duplicate is removed            (default: 10)

Output:
  --formats LIST        comma-separated: txt, srt, vtt, json
                        (default: txt,srt locally, txt for cloud)
                        srt/vtt/json need timestamps, which gpt-*-transcribe models don't give
  --speakers auto|on|off  label who said what (\"Me:\" / \"Them:\"). Needs a recording with the
                        mic and call audio on separate channels (capture_mode \"both\" with
                        separate_channels, the default) and, for cloud, a model with timestamps.
                        Each side is transcribed on its own (cloud: twice the audio minutes).
                        auto = on when possible                                   (default: auto)
  --speaker-names A,B   names for the mic side and the call side               (default: Me,Them)
  --echo auto|duck|off  with speakers instead of headphones the mic also records the call.
                        auto = if detected, redo the mic side turned down while they talk;
                        duck = always do that; off = never                       (default: auto)
  --clean on|off        drop text Whisper likely made up (silence rated as no speech,
                        [BLANK_AUDIO]-style tags, \"Thanks for watching\", subtitle credits) and
                        collapse repetition loops                                   (default: on)

Other:
  --min-seconds N       skip recordings shorter than this                           (default: 10)
  --force               transcribe (and, for cloud, pay) again even if the transcript exists
  -h, --help            show this help

A recording whose requested formats all exist already is skipped (see --force). A cloud run
that fails part-way keeps the pieces it already got and reuses them when run again.
";

/// A bad command line: reported with exit code 2, like the scripts this replaces.
#[derive(Debug)]
pub struct UsageError(pub String);
impl fmt::Display for UsageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (see --help)", self.0)
    }
}
impl std::error::Error for UsageError {}

fn usage<T>(msg: impl Into<String>) -> Result<T> {
    Err(UsageError(msg.into()).into())
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Backend {
    Auto,
    WhisperCpp,
    FasterWhisper,
    OpenaiWhisper,
    Cloud,
}

impl Backend {
    pub fn name(self) -> &'static str {
        match self {
            Backend::Auto => "auto",
            Backend::WhisperCpp => "whisper.cpp",
            Backend::FasterWhisper => "faster-whisper",
            Backend::OpenaiWhisper => "openai-whisper",
            Backend::Cloud => "cloud",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    Txt,
    Srt,
    Vtt,
    Json,
}

impl Format {
    pub const ALL: [Format; 4] = [Format::Txt, Format::Srt, Format::Vtt, Format::Json];

    pub fn ext(self) -> &'static str {
        match self {
            Format::Txt => "txt",
            Format::Srt => "srt",
            Format::Vtt => "vtt",
            Format::Json => "json",
        }
    }

    /// Everything but plain text needs segment timestamps.
    pub fn needs_timestamps(self) -> bool {
        self != Format::Txt
    }
}

/// auto / on / off, for --vad and --speakers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Switch {
    Auto,
    On,
    Off,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Echo {
    Auto,
    Duck,
    Off,
}

#[derive(Debug, Clone)]
pub struct Opts {
    pub backend: Backend,
    pub model: Option<String>,
    pub language: String,
    pub threads: usize,
    pub vad: Switch,
    pub vad_model: Option<PathBuf>,
    pub provider: Option<String>,
    pub base_url: Option<String>,
    pub api_key_file: Option<PathBuf>,
    pub prompt: Option<String>,
    pub chunk_minutes: u32,
    pub chunk_overlap: f64,
    /// None = not given, use the backend's default.
    pub formats: Option<Vec<Format>>,
    pub speakers: Switch,
    pub speaker_names: (String, String),
    pub echo: Echo,
    pub clean: bool,
    pub min_seconds: i64,
    pub force: bool,
    pub audio: PathBuf,
    pub meta: PathBuf,
}

impl Opts {
    /// Parses `args` (without the program name). `Ok(None)` means --help was printed.
    pub fn parse(args: &[String]) -> Result<Option<Opts>> {
        if args.iter().any(|a| a == "-h" || a == "--help") {
            print!("{USAGE}");
            return Ok(None);
        }
        if args.len() < 2 {
            return usage("expected <audio_file> <metadata_json>");
        }
        let (flags, positional) = args.split_at(args.len() - 2);
        let mut o = Opts {
            backend: Backend::Auto,
            model: None,
            language: "auto".into(),
            threads: std::thread::available_parallelism().map_or(4, |n| n.get()),
            vad: Switch::Auto,
            vad_model: None,
            provider: None,
            base_url: None,
            api_key_file: None,
            prompt: None,
            chunk_minutes: 20,
            chunk_overlap: 10.0,
            formats: None,
            speakers: Switch::Auto,
            speaker_names: ("Me".into(), "Them".into()),
            echo: Echo::Auto,
            clean: true,
            min_seconds: 10,
            force: false,
            audio: PathBuf::from(&positional[0]),
            meta: PathBuf::from(&positional[1]),
        };

        let mut it = flags.iter();
        while let Some(flag) = it.next() {
            if flag == "--force" {
                o.force = true;
                continue;
            }
            let Some(value) = it.next() else {
                return usage(format!("{flag} needs a value (or unknown option)"));
            };
            let v = value.as_str();
            match flag.as_str() {
                "--backend" => {
                    o.backend = match v {
                        "auto" => Backend::Auto,
                        "whisper.cpp" | "whisper-cpp" => Backend::WhisperCpp,
                        "faster-whisper" => Backend::FasterWhisper,
                        "openai" | "openai-whisper" => Backend::OpenaiWhisper,
                        "cloud" => Backend::Cloud,
                        _ => return usage(format!("unknown backend: {v}")),
                    }
                }
                "--model" => o.model = Some(v.into()),
                "--language" => o.language = v.into(),
                "--threads" => o.threads = num(flag, v)?,
                "--vad" => o.vad = switch(flag, v)?,
                "--vad-model" => o.vad_model = Some(v.into()),
                "--provider" => {
                    if !matches!(v, "openai" | "groq" | "openrouter" | "custom") {
                        return usage(format!("unknown provider: {v}"));
                    }
                    o.provider = Some(v.into())
                }
                "--base-url" => o.base_url = Some(v.trim_end_matches('/').into()),
                "--api-key-file" => o.api_key_file = Some(v.into()),
                "--prompt" => o.prompt = Some(v.into()),
                "--chunk-minutes" => o.chunk_minutes = num(flag, v)?,
                "--chunk-overlap" => o.chunk_overlap = num(flag, v)?,
                "--formats" => {
                    let mut fmts = Vec::new();
                    for f in v.split(',').map(str::trim).filter(|f| !f.is_empty()) {
                        let Some(fmt) = Format::ALL.into_iter().find(|x| x.ext() == f) else {
                            return usage(format!(
                                "unsupported format: {f} (use txt, srt, vtt, json)"
                            ));
                        };
                        if !fmts.contains(&fmt) {
                            fmts.push(fmt);
                        }
                    }
                    if fmts.is_empty() {
                        return usage("--formats is empty");
                    }
                    o.formats = Some(fmts);
                }
                "--speakers" => o.speakers = switch(flag, v)?,
                "--speaker-names" => {
                    let Some((me, them)) = v.split_once(',') else {
                        return usage("--speaker-names takes two names: MINE,THEIRS");
                    };
                    o.speaker_names = (me.trim().into(), them.trim().into());
                }
                "--echo" => {
                    o.echo = match v {
                        "auto" => Echo::Auto,
                        "duck" => Echo::Duck,
                        "off" => Echo::Off,
                        _ => return usage("--echo must be auto, duck or off"),
                    }
                }
                "--clean" => {
                    o.clean = match v {
                        "on" => true,
                        "off" => false,
                        _ => return usage("--clean must be on or off"),
                    }
                }
                "--min-seconds" => o.min_seconds = num(flag, v)?,
                _ => return usage(format!("unknown option: {flag}")),
            }
        }

        if o.provider.is_some() {
            match o.backend {
                Backend::Auto => o.backend = Backend::Cloud,
                Backend::Cloud => {}
                b => {
                    return usage(format!(
                        "--provider is for cloud, not --backend {}",
                        b.name()
                    ))
                }
            }
        }
        if o.chunk_overlap < 0.0 {
            return usage("--chunk-overlap can't be negative");
        }
        Ok(Some(o))
    }
}

fn num<T: std::str::FromStr>(flag: &str, v: &str) -> Result<T> {
    match v.parse() {
        Ok(n) => Ok(n),
        Err(_) => usage(format!("{flag} expects a number, got {v:?}")),
    }
}

fn switch(flag: &str, v: &str) -> Result<Switch> {
    match v {
        "auto" => Ok(Switch::Auto),
        "on" => Ok(Switch::On),
        "off" => Ok(Switch::Off),
        _ => usage(format!("{flag} must be auto, on or off")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Opts> {
        let v: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        Opts::parse(&v).map(|o| o.unwrap())
    }

    #[test]
    fn positional_and_flags() {
        let o = parse(&[
            "--backend",
            "whisper.cpp",
            "--formats",
            "txt,srt,txt",
            "--force",
            "a.opus",
            "a.opus.json",
        ])
        .unwrap();
        assert_eq!(o.backend, Backend::WhisperCpp);
        assert_eq!(o.formats, Some(vec![Format::Txt, Format::Srt]));
        assert!(o.force);
        assert_eq!(o.audio, PathBuf::from("a.opus"));
        assert_eq!(o.meta, PathBuf::from("a.opus.json"));
    }

    #[test]
    fn provider_implies_cloud() {
        let o = parse(&["--provider", "groq", "a", "b"]).unwrap();
        assert_eq!(o.backend, Backend::Cloud);
        assert!(parse(&["--backend", "whisper.cpp", "--provider", "groq", "a", "b"]).is_err());
    }

    #[test]
    fn bad_input_is_a_usage_error() {
        for args in [
            &["a"][..],
            &["--formats", "doc", "a", "b"],
            &["--model", "a", "b"],
            &["--bogus", "x", "a", "b"],
        ] {
            let err = parse(args).unwrap_err();
            assert!(
                err.downcast_ref::<UsageError>().is_some(),
                "{args:?}: {err}"
            );
        }
    }
}
