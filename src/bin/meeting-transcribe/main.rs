//! meeting-transcribe: the transcription hook for meeting-recorder. See `opts::USAGE` and the
//! README ("Transcription"). Called as `meeting-transcribe [options] <audio> <meta.json>`.

mod audio;
mod clean;
mod cloud;
mod local;
mod opts;
mod render;
mod segment;

use anyhow::{bail, Result};
use audio::{Lock, Sel, TempDir};
use opts::{Backend, Echo, Format, Opts, Switch, UsageError};
use segment::Segment;
use std::path::{Path, PathBuf};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match Opts::parse(&args) {
        Ok(None) => 0,
        Ok(Some(opts)) => match run(&opts) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("meeting-transcribe: {e:#}");
                if e.downcast_ref::<UsageError>().is_some() {
                    2
                } else {
                    1
                }
            }
        },
        Err(e) => {
            eprintln!("meeting-transcribe: {e:#}");
            2
        }
    };
    std::process::exit(code);
}

enum Engine {
    Local(local::Local),
    Cloud(cloud::Cloud),
}

impl Engine {
    fn describe(&self) -> String {
        match self {
            Engine::Local(l) => l.describe(),
            Engine::Cloud(c) => c.describe(),
        }
    }

    fn transcribe(
        &mut self,
        audio_path: &Path,
        sel: Sel,
        speaker: Option<&str>,
        work: &Path,
    ) -> Result<Vec<Segment>> {
        let tag = sel.tag();
        let wav = work.join(format!("{tag}.wav"));
        audio::to_wav(audio_path, sel, &wav)?;
        let segs = match self {
            Engine::Local(l) => l.transcribe(&wav, work, &tag, speaker),
            Engine::Cloud(c) => c.transcribe(&wav, work, &tag, speaker),
        };
        let _ = std::fs::remove_file(&wav);
        segs
    }
}

/// The parts of the recording's metadata we use.
struct Meta {
    duration_secs: Option<i64>,
    /// Who is on each channel, e.g. ["me", "them"]; empty for a mixed recording.
    channels: Vec<String>,
}

fn read_meta(path: &Path) -> Meta {
    // A missing or broken metadata file isn't fatal: transcribe as a mixed recording.
    let v: serde_json::Value = std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    Meta {
        duration_secs: v["duration_secs"].as_i64(),
        channels: v["channels"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|c| c.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default(),
    }
}

fn run(opts: &Opts) -> Result<()> {
    let audio_path = &opts.audio;
    if !audio_path.is_file() {
        bail!("audio file not found: {}", audio_path.display());
    }
    let name = audio_path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let meta = read_meta(&opts.meta);

    // Skip short recordings (test calls, false starts).
    if let Some(d) = meta.duration_secs {
        if d < opts.min_seconds {
            println!("skipping {name}: {d}s < --min-seconds {}", opts.min_seconds);
            return Ok(());
        }
    }

    let cloud = opts.backend == Backend::Cloud;
    if !cloud {
        local::check_opts(opts)?;
    }
    let formats: Vec<Format> = opts.formats.clone().unwrap_or_else(|| {
        if cloud {
            vec![Format::Txt]
        } else {
            vec![Format::Txt, Format::Srt]
        }
    });

    let dir = audio_path.parent().unwrap_or(Path::new("."));
    let stem = audio_path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let output = |f: Format| -> PathBuf { dir.join(format!("{stem}.{}", f.ext())) };

    // One run per recording at a time (a pipeline run and a manual re-run), keyed on the
    // resolved path so relative and absolute invocations share the lock.
    let canonical = std::fs::canonicalize(audio_path)?;
    let _recording_lock = Lock::acquire(&audio::runtime_dir().join(format!(
        "meeting-recorder-transcribe-{}.lock",
        audio::hash_hex(&[&canonical.to_string_lossy()])
    )))?;

    // Already transcribed? Outputs are only ever moved into place complete, so an existing
    // file means a previous run finished (an empty one is a recording with no speech).
    if !opts.force && formats.iter().all(|&f| output(f).exists()) {
        let list: Vec<&str> = formats.iter().map(|f| f.ext()).collect();
        println!(
            "skipping {name}: already transcribed ({} exist; use --force to redo)",
            list.join(",")
        );
        return Ok(());
    }
    let work = TempDir::new()?;
    let mut engine = if cloud {
        Engine::Cloud(cloud::Cloud::new(opts, audio_path, work.path())?)
    } else {
        Engine::Local(local::Local::new(opts)?)
    };

    // Timestamps: local Whisper always has them; cloud only with Whisper models.
    let has_timestamps = match &engine {
        Engine::Cloud(c) => cloud::model_has_timestamps(&c.model),
        Engine::Local(_) => true,
    };
    if !has_timestamps {
        if let Some(f) = formats.iter().find(|f| f.needs_timestamps()) {
            let model = if let Engine::Cloud(c) = &engine {
                c.model.clone()
            } else {
                String::new()
            };
            return Err(UsageError(format!(
                "{model} can't return timestamps, so it can't produce {}; use --model whisper-1 \
                 (openrouter: openai/whisper-1) or --formats txt",
                f.ext()
            ))
            .into());
        }
    }

    // Split by speaker? Needs channel info in the metadata and timestamps to merge by time.
    let split = match opts.speakers {
        Switch::Off => false,
        _ if meta.channels.len() < 2 => {
            if opts.speakers == Switch::On {
                bail!("--speakers on: {name} has no separate channels (mixed recording); use --speakers auto");
            }
            false
        }
        _ if !has_timestamps => {
            let model = engine.describe();
            if opts.speakers == Switch::On {
                return Err(UsageError(format!(
                    "--speakers on: {model} can't return timestamps; use e.g. --model whisper-1"
                ))
                .into());
            }
            println!("note: {model} has no timestamps, so the transcript isn't split by speaker (use e.g. --model whisper-1 for that)");
            false
        }
        _ => true,
    };
    if let Engine::Cloud(c) = &mut engine {
        c.timed = split || formats.iter().any(|f| f.needs_timestamps());
    }

    if let (true, Engine::Cloud(c)) = (opts.force, &engine) {
        c.clear_cache();
    }

    // One local transcription at a time: Whisper saturates the CPU/GPU, and two calls can end
    // close together. Cloud runs don't need it.
    let _whisper_lock = match engine {
        Engine::Local(_) => Some(Lock::acquire(
            &audio::runtime_dir().join("meeting-recorder-whisper.lock"),
        )?),
        Engine::Cloud(_) => None,
    };

    let by = if split {
        format!("by speaker: {}", meta.channels.join(" "))
    } else {
        "mixed".into()
    };
    println!("transcribing {name} with {}, {by}", engine.describe());

    let mut report = clean::Report::default();
    let mut tidy = |segs: Vec<Segment>| {
        if opts.clean {
            clean::clean(segs, &mut report)
        } else {
            segs
        }
    };

    let segments: Vec<Segment> = if split {
        let me = meta.channels.iter().position(|c| c == "me");
        let them = meta.channels.iter().position(|c| c == "them");
        let echo_pair = me.zip(them);
        // Each side on its own, then merged by time. Echo: with speakers instead of headphones
        // the mic also picks up the call audio, so their words would show up as "Me" as well.
        // If that happened (or with --echo duck), redo the mic side ducked while the call side
        // is loud. Not done by default: ducking also drops what you say while they talk.
        let mut sides: Vec<Vec<Segment>> = Vec::new();
        for (i, key) in meta.channels.iter().enumerate() {
            let sel = match echo_pair {
                Some((m, t)) if opts.echo == Echo::Duck && i == m => Sel::Ducked { ch: m, side: t },
                _ => Sel::Channel(i),
            };
            sides.push(engine.transcribe(audio_path, sel, Some(key), work.path())?);
        }
        if let (Echo::Auto, Some((m, t))) = (opts.echo, echo_pair) {
            let ratio = segment::echo_ratio(&sides[m], &sides[t]);
            println!("echo check: {ratio:.2} of the call side's words also heard on the mic");
            if ratio >= 0.4 {
                println!("mic picks up the call audio (speakers?); transcribing the mic side again with the call side ducked");
                sides[m] = engine.transcribe(
                    audio_path,
                    Sel::Ducked { ch: m, side: t },
                    Some("me"),
                    work.path(),
                )?;
            }
        }
        segment::merge(sides.into_iter().flat_map(&mut tidy).collect())
    } else {
        let segs = engine.transcribe(audio_path, Sel::Mix, None, work.path())?;
        segment::merge(tidy(segs))
    };

    if !report.dropped.is_empty() || report.collapsed > 0 {
        println!(
            "cleaned up: dropped {} segment(s) that look made up, collapsed {} repetition loop(s) (--clean off to keep everything)",
            report.dropped.len(),
            report.collapsed
        );
        for d in &report.dropped {
            println!(
                "  dropped [{:.1}s] {:?} ({})",
                d.segment.start, d.segment.text, d.reason
            );
        }
    }

    let names = render::Names {
        me: opts.speaker_names.0.clone(),
        them: opts.speaker_names.1.clone(),
    };
    let mut written = Vec::new();
    for &f in &formats {
        let path = output(f);
        audio::write_atomic(&path, render::render(f, &segments, &names).as_bytes())?;
        written.push(path.display().to_string());
    }

    if let Engine::Cloud(c) = &engine {
        let s = &c.stats;
        let mut line = format!(
            "uploaded {:.1} min of audio in {} request(s)",
            s.uploaded_secs / 60.0,
            s.requests
        );
        if s.reused > 0 {
            line.push_str(&format!(
                ", {} chunk(s) reused from an earlier attempt",
                s.reused
            ));
        }
        if let Some(cost) = s.cost {
            line.push_str(&format!(", provider-reported cost ${cost:.4}"));
        }
        println!("{line}");
        c.finish();
    }
    println!("done: {}", written.join(" "));
    Ok(())
}
