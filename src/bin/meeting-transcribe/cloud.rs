//! Cloud speech-to-text through any OpenAI-compatible `/audio/transcriptions` endpoint
//! (OpenAI, Groq, OpenRouter, self-hosted). HTTP goes through `curl` on purpose: no HTTP
//! client crate (see CLAUDE.md).
//!
//! Long recordings are uploaded in overlapping chunks (25 MB request limit). Each chunk's
//! response is cached until the whole run succeeds, so a run that fails part-way (network,
//! rate limit, killed service) resumes without paying for the chunks it already got.

use crate::audio::{self, hash_hex, write_atomic};
use crate::opts::Opts;
use crate::segment::{from_whisper_json, words, Segment};
use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

pub struct Cloud {
    pub provider: String,
    base_url: String,
    pub model: String,
    language: String,
    prompt: Option<String>,
    /// File with the Authorization header (never on curl's argv, where `ps` shows it).
    headers: Option<PathBuf>,
    chunk_secs: f64,
    overlap: f64,
    /// Ask for segment timestamps (verbose_json). Set by the caller once it knows the formats.
    pub timed: bool,
    cache_dir: PathBuf,
    pub stats: Stats,
}

#[derive(Default)]
pub struct Stats {
    pub requests: usize,
    pub reused: usize,
    pub uploaded_secs: f64,
    /// Sum of `usage.cost` from the responses, if the provider reports it (OpenRouter does).
    pub cost: Option<f64>,
}

/// gpt-*-transcribe models return plain text only, no segment timestamps.
pub fn model_has_timestamps(model: &str) -> bool {
    let name = model.split_once('/').map_or(model, |(_, m)| m);
    !(name.starts_with("gpt-") && name.contains("transcribe"))
}

impl Cloud {
    pub fn new(opts: &Opts, audio_path: &Path, work: &Path) -> Result<Cloud> {
        let provider = opts.provider.clone().unwrap_or_else(|| "openai".into());
        let (default_url, default_model, env_var) = match provider.as_str() {
            "openai" => (
                "https://api.openai.com/v1",
                "gpt-transcribe",
                "OPENAI_API_KEY",
            ),
            "groq" => (
                "https://api.groq.com/openai/v1",
                "whisper-large-v3-turbo",
                "GROQ_API_KEY",
            ),
            // OpenRouter routes to OpenAI's STT models; names need the vendor prefix. It
            // refuses audio below a $0.50 balance.
            "openrouter" => (
                "https://openrouter.ai/api/v1",
                "openai/gpt-transcribe",
                "OPENROUTER_API_KEY",
            ),
            _ => ("", "", "TRANSCRIBE_API_KEY"),
        };
        let base_url = opts.base_url.clone().unwrap_or_else(|| default_url.into());
        let model = opts.model.clone().unwrap_or_else(|| default_model.into());
        if base_url.is_empty() || model.is_empty() {
            return Err(crate::opts::UsageError(
                "--provider custom needs --base-url and --model".into(),
            )
            .into());
        }

        let config_dir = dirs::config_dir()
            .unwrap_or_default()
            .join("meeting-recorder");
        let key_file = opts
            .api_key_file
            .clone()
            .unwrap_or_else(|| config_dir.join(format!("{provider}.key")));
        let key = if key_file.is_file() {
            std::fs::read_to_string(&key_file)
                .with_context(|| format!("reading {}", key_file.display()))?
                .split_whitespace()
                .collect::<String>()
        } else {
            std::env::var(env_var).unwrap_or_default()
        };
        if key.is_empty() && provider != "custom" {
            bail!(
                "no API key: put it in {} (chmod 600) or set {env_var}",
                key_file.display()
            );
        }
        let headers = if key.is_empty() {
            None
        } else {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            let path = work.join("headers");
            let mut f = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&path)?;
            writeln!(f, "Authorization: Bearer {key}")?;
            Some(path)
        };

        let chunk_secs = opts.chunk_minutes as f64 * 60.0;
        // More than half a chunk of overlap would make chunks pointless.
        let overlap = if chunk_secs > 0.0 {
            opts.chunk_overlap.min(chunk_secs / 2.0)
        } else {
            0.0
        };

        // Cache key: everything that changes what a chunk's response would be.
        let meta = std::fs::metadata(audio_path)?;
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
        let canonical = std::fs::canonicalize(audio_path)?;
        let key_parts = [
            canonical.to_string_lossy().into_owned(),
            meta.len().to_string(),
            mtime.to_string(),
            base_url.clone(),
            model.clone(),
            opts.language.clone(),
            opts.prompt.clone().unwrap_or_default(),
            chunk_secs.to_string(),
            overlap.to_string(),
        ];
        let refs: Vec<&str> = key_parts.iter().map(String::as_str).collect();
        let cache_dir = dirs::cache_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("meeting-recorder/transcribe")
            .join(hash_hex(&refs));

        Ok(Cloud {
            provider,
            base_url,
            model,
            language: opts.language.clone(),
            prompt: opts.prompt.clone(),
            headers,
            chunk_secs,
            overlap,
            timed: false,
            cache_dir,
            stats: Stats::default(),
        })
    }

    pub fn describe(&self) -> String {
        format!("{}/{}", self.provider, self.model)
    }

    /// Forget responses from an earlier, failed run (used with --force).
    pub fn clear_cache(&self) {
        let _ = std::fs::remove_dir_all(&self.cache_dir);
    }

    /// Called once the transcript is written: the cached responses are no longer needed.
    pub fn finish(&self) {
        self.clear_cache();
    }

    /// Transcribes `wav` (16 kHz mono) chunk by chunk. `tag` names the audio (mix, ch0, ...)
    /// in the cache. Untimed models give one segment per chunk spanning the chunk.
    pub fn transcribe(
        &mut self,
        wav: &Path,
        work: &Path,
        tag: &str,
        speaker: Option<&str>,
    ) -> Result<Vec<Segment>> {
        let total = audio::duration(wav)?;
        let plan = plan_chunks(total, self.chunk_secs, self.overlap);
        if plan.len() > 1 {
            println!(
                "  {tag}: {} chunk(s) of up to {} min, {}s overlap",
                plan.len(),
                self.chunk_secs / 60.0,
                self.overlap
            );
        }
        std::fs::create_dir_all(&self.cache_dir)
            .with_context(|| format!("creating {}", self.cache_dir.display()))?;
        let fmt = if self.timed { "verbose" } else { "json" };
        let mut responses = Vec::with_capacity(plan.len());
        for (k, &(start, end)) in plan.iter().enumerate() {
            let cached = self.cache_dir.join(format!("{tag}-{fmt}-{k:03}.json"));
            if let Some(v) = std::fs::read_to_string(&cached)
                .ok()
                .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            {
                self.stats.reused += 1;
                responses.push(v);
                continue;
            }
            let chunk = work.join(format!("{tag}-{k:03}.ogg"));
            audio::encode_chunk(wav, start, end - start, &chunk)?;
            let body = self
                .post(&chunk)
                .with_context(|| format!("chunk {} of {tag}", k + 1))?;
            let v: Value = serde_json::from_str(&body).with_context(|| {
                format!(
                    "API returned something that isn't JSON: {}",
                    truncate(&body)
                )
            })?;
            if self.timed && v.get("segments").is_none() {
                bail!(
                    "no segment timestamps in the response; {} probably doesn't support verbose_json, use --formats txt",
                    self.model
                );
            }
            self.stats.requests += 1;
            self.stats.uploaded_secs += end - start;
            if let Some(cost) = v.pointer("/usage/cost").and_then(Value::as_f64) {
                *self.stats.cost.get_or_insert(0.0) += cost;
            }
            write_atomic(&cached, body.as_bytes())?;
            responses.push(v);
        }

        if self.timed {
            let mut chunks = Vec::with_capacity(plan.len());
            for (v, &(start, _)) in responses.iter().zip(&plan) {
                chunks.push(from_whisper_json(v, start, speaker)?);
            }
            Ok(stitch_timed(chunks, self.chunk_secs, self.overlap))
        } else {
            let texts: Vec<String> = responses
                .iter()
                .map(|v| v["text"].as_str().unwrap_or_default().to_string())
                .collect();
            Ok(stitch_text(&texts)
                .into_iter()
                .zip(&plan)
                .map(|(text, &(start, end))| Segment::new(start, end, speaker, &text))
                .collect())
        }
    }

    fn post(&self, chunk: &Path) -> Result<String> {
        let mut cmd = Command::new("curl");
        cmd.args([
            "-sS",
            "--fail-with-body",
            "--retry",
            "3",
            "--retry-delay",
            "5",
            "--max-time",
            "900",
        ]);
        if let Some(h) = &self.headers {
            cmd.arg("-H").arg(format!("@{}", h.display()));
        }
        cmd.arg("-F")
            .arg(format!("file=@{};type=audio/ogg", chunk.display()));
        cmd.arg("--form-string")
            .arg(format!("model={}", self.model));
        if self.timed {
            cmd.args([
                "-F",
                "response_format=verbose_json",
                "-F",
                "timestamp_granularities[]=segment",
            ]);
        } else {
            cmd.args(["-F", "response_format=json"]);
        }
        if self.language != "auto" {
            // gpt-transcribe takes a list of languages; older models a single `language`.
            let field = if self
                .model
                .split_once('/')
                .map_or(self.model.as_str(), |(_, m)| m)
                .starts_with("gpt-transcribe")
            {
                "languages[]"
            } else {
                "language"
            };
            cmd.arg("--form-string")
                .arg(format!("{field}={}", self.language));
        }
        if let Some(p) = &self.prompt {
            cmd.arg("--form-string").arg(format!("prompt={p}"));
        }
        cmd.arg(format!("{}/audio/transcriptions", self.base_url));
        let out = cmd.output().context("running curl")?;
        let body = String::from_utf8_lossy(&out.stdout).into_owned();
        if !out.status.success() {
            bail!(
                "API request failed ({}): {} {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim(),
                truncate(&body)
            );
        }
        Ok(body)
    }
}

fn truncate(s: &str) -> String {
    let s = s.trim();
    if s.chars().count() > 500 {
        format!("{}...", s.chars().take(500).collect::<String>())
    } else {
        s.to_string()
    }
}

/// Chunk k covers [k*L - overlap, (k+1)*L] (the first starts at 0, the last ends at `total`).
/// `chunk_secs` 0 = one chunk.
pub fn plan_chunks(total: f64, chunk_secs: f64, overlap: f64) -> Vec<(f64, f64)> {
    if chunk_secs <= 0.0 || total <= chunk_secs {
        return vec![(0.0, total)];
    }
    let n = (total / chunk_secs).ceil() as usize;
    (0..n)
        .map(|k| {
            let start = if k == 0 {
                0.0
            } else {
                k as f64 * chunk_secs - overlap
            };
            (start, ((k + 1) as f64 * chunk_secs).min(total))
        })
        .collect()
}

/// Joins the segments of overlapping chunks. For each overlap, a cut point is chosen: the
/// earlier chunk keeps segments starting before it, the later chunk those from it on. The cut
/// is the segment start where the two sides join most cleanly (smallest gap or overlap between
/// the last kept segment and the first one after it), avoiding a segment the earlier chunk cut
/// off at its end, or one the later chunk began hearing mid-sentence at its start. Finally a
/// segment that duplicates its neighbour across the cut is dropped, keeping the longer text.
pub fn stitch_timed(chunks: Vec<Vec<Segment>>, chunk_secs: f64, overlap: f64) -> Vec<Segment> {
    // cuts[k]: chunk k-1 keeps segments starting before it, chunk k from it on.
    let mut cuts = vec![f64::NEG_INFINITY; chunks.len() + 1];
    cuts[chunks.len()] = f64::INFINITY;
    for k in 1..chunks.len() {
        let edge = k as f64 * chunk_secs; // where chunk k-1's audio ends
        cuts[k] = choose_cut(&chunks[k - 1], &chunks[k], edge - overlap, edge);
    }
    let mut out: Vec<Segment> = Vec::new();
    for (k, segs) in chunks.into_iter().enumerate() {
        let (from, to) = (cuts[k], cuts[k + 1]);
        let mut kept = segs.into_iter().filter(|s| s.start >= from && s.start < to);
        let Some(first) = kept.next() else { continue };
        match out.last() {
            Some(prev) if first.start < prev.end - 0.5 && similar(&prev.text, &first.text) => {
                if words(&first.text).len() > words(&prev.text).len() {
                    out.pop();
                    out.push(first);
                }
            }
            _ => out.push(first),
        }
        out.extend(kept);
    }
    out
}

/// Cut point between `prev` (audio up to `edge`) and `next` (audio from `start`), see
/// `stitch_timed`.
fn choose_cut(prev: &[Segment], next: &[Segment], start: f64, edge: f64) -> f64 {
    let cost = |t: f64| {
        let last = prev.iter().rfind(|s| s.start < t);
        let first = next.iter().find(|s| s.start >= t);
        let mut c = (first.map_or(edge, |s| s.start) - last.map_or(start, |s| s.end)).abs();
        if last.is_some_and(|s| s.end >= edge - 1.0) {
            c += 5.0; // cut off by the end of its chunk
        }
        if first.is_some_and(|s| s.start <= start + 0.5) {
            c += 2.0; // may have started mid-sentence
        }
        c
    };
    let candidates = next
        .iter()
        .map(|s| s.start)
        .filter(|&t| t >= start - 0.01 && t <= edge + (edge - start))
        .chain(
            prev.iter()
                .map(|s| s.start)
                .filter(|&t| t >= start && t <= edge),
        );
    candidates
        .map(|t| (cost(t), t))
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map_or(edge, |(_, t)| t)
}

/// At least half of the shorter text's words are in the other.
fn similar(a: &str, b: &str) -> bool {
    let (wa, wb) = (words(a), words(b));
    let (short, long) = if wa.len() <= wb.len() {
        (&wa, &wb)
    } else {
        (&wb, &wa)
    };
    !short.is_empty() && short.iter().filter(|w| long.contains(w)).count() * 2 >= short.len()
}

/// Joins plain-text transcripts of overlapping chunks: the end of one and the start of the
/// next contain the same words (the overlap). Finds the longest run of 3+ words they share
/// near the cut and keeps it once. Without such a run (Whisper heard the overlap too
/// differently) the texts are kept as they are.
pub fn stitch_text(texts: &[String]) -> Vec<String> {
    const WINDOW: usize = 80;
    let mut out: Vec<Vec<String>> = texts
        .iter()
        .map(|t| t.split_whitespace().map(String::from).collect())
        .collect();
    for k in 1..out.len() {
        let (prev, next) = (&out[k - 1], &out[k]);
        let a0 = prev.len().saturating_sub(WINDOW);
        let a: Vec<String> = prev[a0..].iter().map(|w| words(w).join(" ")).collect();
        let b: Vec<String> = next[..next.len().min(WINDOW)]
            .iter()
            .map(|w| words(w).join(" "))
            .collect();
        // Longest common run of words (dynamic programming over the two windows).
        let mut best = (0, 0, 0); // (length, end in a, end in b)
        let mut row = vec![0usize; b.len() + 1];
        for i in 1..=a.len() {
            let mut prev_diag = 0;
            for j in 1..=b.len() {
                let tmp = row[j];
                row[j] = if !a[i - 1].is_empty() && a[i - 1] == b[j - 1] {
                    prev_diag + 1
                } else {
                    0
                };
                if row[j] > best.0 {
                    best = (row[j], i, j);
                }
                prev_diag = tmp;
            }
        }
        if best.0 >= 3 {
            let (_, end_a, end_b) = best;
            out[k - 1].truncate(a0 + end_a);
            out[k].drain(..end_b);
        }
    }
    out.into_iter().map(|w| w.join(" ")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_by_model() {
        assert!(!model_has_timestamps("gpt-transcribe"));
        assert!(!model_has_timestamps("openai/gpt-4o-mini-transcribe"));
        assert!(model_has_timestamps("openai/whisper-1"));
        assert!(model_has_timestamps("whisper-large-v3-turbo"));
    }

    #[test]
    fn chunk_plan_overlaps() {
        assert_eq!(plan_chunks(50.0, 1200.0, 10.0), vec![(0.0, 50.0)]);
        assert_eq!(
            plan_chunks(2500.0, 1200.0, 10.0),
            vec![(0.0, 1200.0), (1190.0, 2400.0), (2390.0, 2500.0)]
        );
        assert_eq!(plan_chunks(2500.0, 0.0, 10.0), vec![(0.0, 2500.0)]);
    }

    fn seg(start: f64, end: f64, text: &str) -> Segment {
        Segment::new(start, end, None, text)
    }

    #[test]
    fn timed_stitch_keeps_overlap_once() {
        // L = 100, overlap 10: cut at 95.
        let c0 = vec![
            seg(70.0, 80.0, "intro"),
            seg(80.0, 88.0, "first part of the talk"),
            seg(88.0, 94.0, "then"),
        ];
        let c1 = vec![
            seg(90.0, 91.0, "of the talk"), // chunk 1 starts mid-sentence: before the cut, dropped
            seg(91.0, 94.0, "then"),        // same as chunk 0's, before the cut, dropped
            seg(96.0, 103.0, "next one"),
        ];
        let got: Vec<String> = stitch_timed(vec![c0, c1], 100.0, 10.0)
            .into_iter()
            .map(|s| s.text)
            .collect();
        assert_eq!(
            got,
            vec!["intro", "first part of the talk", "then", "next one"]
        );

        // Chunk 0's last segment runs into its end (cut off); chunk 1 heard it whole.
        let c0 = vec![
            seg(80.0, 92.0, "first part of the talk"),
            seg(92.0, 100.0, "a sentence that got"),
        ];
        let c1 = vec![
            seg(90.0, 92.0, "of the talk"),
            seg(92.5, 99.0, "a sentence that got cut in the middle"),
            seg(99.0, 105.0, "next one"),
        ];
        let got: Vec<String> = stitch_timed(vec![c0, c1], 100.0, 10.0)
            .into_iter()
            .map(|s| s.text)
            .collect();
        assert_eq!(
            got,
            vec![
                "first part of the talk",
                "a sentence that got cut in the middle",
                "next one"
            ]
        );

        // The chunk 1 version starts after the cut and duplicates chunk 0's: keep the longer one.
        let c0 = vec![seg(93.0, 100.0, "we should ship it")];
        let c1 = vec![
            seg(95.5, 99.0, "we should ship it on monday"),
            seg(99.0, 101.0, "agreed"),
        ];
        let got: Vec<String> = stitch_timed(vec![c0, c1], 100.0, 10.0)
            .into_iter()
            .map(|s| s.text)
            .collect();
        assert_eq!(got, vec!["we should ship it on monday", "agreed"]);
    }

    #[test]
    fn timed_stitch_long_segment_at_chunk_start() {
        // Seen with whisper.cpp: chunk 1 (from 50 s) returns one 25 s segment starting at its
        // very beginning; chunk 0's last segment runs into its end at 60 s, cut off.
        let c0 = vec![
            seg(46.8, 50.5, "Next, the offsite in March."),
            seg(
                50.5,
                60.0,
                "The venue is booked and the agenda will include a hackathon on",
            ),
        ];
        let c1 = vec![
            seg(
                50.0,
                75.1,
                "The venue is booked and the agenda will include a hackathon on the second day.",
            ),
            seg(75.1, 80.9, "The fix is deployed."),
        ];
        let got: Vec<String> = stitch_timed(vec![c0, c1], 60.0, 10.0)
            .into_iter()
            .map(|s| s.text)
            .collect();
        assert_eq!(
            got,
            vec![
                "Next, the offsite in March.",
                "The venue is booked and the agenda will include a hackathon on the second day.",
                "The fix is deployed."
            ]
        );
    }

    #[test]
    fn text_stitch_removes_duplicate_overlap() {
        let texts = vec![
            "We talked about the budget and then about the new hire who starts on".to_string(),
            "the new hire who starts on Monday. Next topic is the offsite.".to_string(),
            "Something completely different.".to_string(),
        ];
        assert_eq!(
            stitch_text(&texts),
            vec![
                "We talked about the budget and then about the new hire who starts on",
                "Monday. Next topic is the offsite.",
                "Something completely different.",
            ]
        );
    }
}
