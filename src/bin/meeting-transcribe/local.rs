//! Local Whisper: whisper.cpp (`whisper-cli`), faster-whisper (`whisper-ctranslate2`) or
//! openai-whisper (`whisper`), run as external programs on a 16 kHz mono WAV.

use crate::audio::which;
use crate::opts::{Backend, Opts, Switch, UsageError};
use crate::segment::{from_whisper_json, Segment};
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

pub struct Local {
    pub backend: Backend,
    bin: PathBuf,
    /// whisper.cpp: the ggml file; others: the model name.
    model: String,
    /// Extra flags (whisper.cpp: decoding and VAD settings).
    flags: Vec<String>,
    language: String,
    threads: usize,
    pub vad_on: bool,
}

impl Local {
    /// Picks the backend (for `Auto`, the first one installed) and checks its binary, model and
    /// VAD model exist, with download hints when they don't.
    pub fn new(opts: &Opts) -> Result<Local> {
        let backend = match opts.backend {
            Backend::Auto => {
                if which(&["whisper-cli", "whisper-cpp"]).is_some() {
                    Backend::WhisperCpp
                } else if which(&["whisper-ctranslate2"]).is_some() {
                    Backend::FasterWhisper
                } else if which(&["whisper"]).is_some() {
                    Backend::OpenaiWhisper
                } else {
                    bail!("no Whisper found on PATH (whisper-cli, whisper-ctranslate2 or whisper); see README");
                }
            }
            b => b,
        };
        let names: &[&str] = match backend {
            Backend::WhisperCpp => &["whisper-cli", "whisper-cpp"],
            Backend::FasterWhisper => &["whisper-ctranslate2"],
            _ => &["whisper"],
        };
        let bin = which(names).with_context(|| format!("{} not found on PATH", names[0]))?;
        let model = opts.model.clone().unwrap_or_else(|| "base".into());
        let mut local = Local {
            backend,
            bin,
            model,
            flags: Vec::new(),
            language: opts.language.clone(),
            threads: opts.threads,
            vad_on: false,
        };
        match backend {
            Backend::WhisperCpp => local.setup_whisper_cpp(opts)?,
            // faster-whisper has Silero VAD built in, no model file needed.
            Backend::FasterWhisper if opts.vad != Switch::Off => {
                local.flags = vec!["--vad_filter".into(), "True".into()];
                local.vad_on = true;
            }
            _ => {}
        }
        Ok(local)
    }

    fn setup_whisper_cpp(&mut self, opts: &Opts) -> Result<()> {
        let models_dir = std::env::var_os("WHISPER_CPP_MODELS").map_or_else(
            || {
                dirs::data_dir()
                    .unwrap_or_default()
                    .join("whisper.cpp/models")
            },
            PathBuf::from,
        );
        let mut file = PathBuf::from(&self.model);
        if !file.is_file() {
            file = models_dir.join(format!("ggml-{}.bin", self.model));
        }
        if !file.is_file() {
            bail!(
                "whisper.cpp model not found: {f}\ndownload it with:\n  mkdir -p '{d}' && curl -L -o '{f}' \
                 https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-{m}.bin",
                f = file.display(),
                d = file.parent().unwrap_or(Path::new(".")).display(),
                m = self.model
            );
        }
        self.model = file.to_string_lossy().into_owned();
        // -mc 0: don't feed earlier text back in as context, which is what lets Whisper fall
        // into repeating one line for minutes. -sns: suppress non-speech tokens.
        self.flags = vec!["-mc".into(), "0".into(), "-sns".into()];
        let vad_model = opts
            .vad_model
            .clone()
            .unwrap_or_else(|| models_dir.join("ggml-silero-v5.1.2.bin"));
        match opts.vad {
            Switch::Off => {}
            _ if vad_model.is_file() => {
                self.flags.extend([
                    "--vad".into(),
                    "-vm".into(),
                    vad_model.to_string_lossy().into_owned(),
                ]);
                self.vad_on = true;
            }
            Switch::On => bail!(
                "VAD model not found: {f}\ndownload it with:\n  curl -L -o '{f}' \
                 https://huggingface.co/ggml-org/whisper-vad/resolve/main/ggml-silero-v5.1.2.bin",
                f = vad_model.display()
            ),
            Switch::Auto => println!(
                "note: no VAD model at {}; silent parts may produce invented text (see README)",
                vad_model.display()
            ),
        }
        Ok(())
    }

    pub fn describe(&self) -> String {
        let model = Path::new(&self.model)
            .file_stem()
            .map_or(self.model.clone(), |s| {
                s.to_string_lossy().trim_start_matches("ggml-").to_string()
            });
        let vad = if self.backend != Backend::OpenaiWhisper {
            format!(", vad {}", if self.vad_on { "on" } else { "off" })
        } else {
            String::new()
        };
        format!(
            "{} (model {model}, language {}{vad})",
            self.backend.name(),
            self.language
        )
    }

    /// Transcribes `wav`, using `work/<tag>*` for Whisper's output files.
    pub fn transcribe(
        &self,
        wav: &Path,
        work: &Path,
        tag: &str,
        speaker: Option<&str>,
    ) -> Result<Vec<Segment>> {
        let json_path = match self.backend {
            Backend::WhisperCpp => {
                let of = work.join(tag);
                let status = Command::new(&self.bin)
                    .args(["-m", &self.model, "-f"])
                    .arg(wav)
                    .args(["-l", &self.language, "-t", &self.threads.to_string(), "-np"])
                    .args(&self.flags)
                    .args(["-oj", "-of"])
                    .arg(&of)
                    .status()
                    .with_context(|| format!("running {}", self.bin.display()))?;
                if !status.success() {
                    bail!("{} failed ({status})", self.bin.display());
                }
                of.with_extension("json")
            }
            _ => {
                let out_dir = work.join(tag);
                std::fs::create_dir_all(&out_dir)?;
                let mut cmd = Command::new(&self.bin);
                cmd.arg(wav)
                    .args([
                        "--model",
                        &self.model,
                        "--threads",
                        &self.threads.to_string(),
                    ])
                    .args(&self.flags)
                    .arg("--output_dir")
                    .arg(&out_dir)
                    .args(["--output_format", "json"]);
                if self.language != "auto" {
                    cmd.args(["--language", &self.language]);
                }
                let status = cmd
                    .status()
                    .with_context(|| format!("running {}", self.bin.display()))?;
                if !status.success() {
                    bail!("{} failed ({status})", self.bin.display());
                }
                let stem = wav.file_stem().context("wav without a name")?;
                out_dir.join(stem).with_extension("json")
            }
        };
        let text = std::fs::read_to_string(&json_path)
            .with_context(|| format!("Whisper produced no output at {}", json_path.display()))?;
        let value: serde_json::Value = serde_json::from_str(&text)
            .with_context(|| format!("parsing {}", json_path.display()))?;
        from_whisper_json(&value, 0.0, speaker)
    }
}

/// Usage errors local options can produce, checked before any work.
pub fn check_opts(opts: &Opts) -> Result<()> {
    if opts.chunk_minutes != 20 || opts.prompt.is_some() || opts.base_url.is_some() {
        // Harmless, but probably a mistake in the hook's args.
        println!("note: --chunk-minutes/--prompt/--base-url only apply to --backend cloud");
    }
    if let Some(m) = &opts.model {
        if m.contains('/') && !Path::new(m).exists() {
            return Err(UsageError(format!("model {m:?} looks like a cloud model; local models are names like small, large-v3-turbo")).into());
        }
    }
    Ok(())
}
