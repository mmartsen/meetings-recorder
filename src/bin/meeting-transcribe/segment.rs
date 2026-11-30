//! The transcript model: a list of timed segments, each from one side of the call. Every
//! engine's output is turned into this, and all output formats are written from it.

use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, PartialEq)]
pub struct Segment {
    /// Seconds from the start of the recording.
    pub start: f64,
    pub end: f64,
    /// Channel key from the metadata ("me", "them"), or None for a mixed recording.
    pub speaker: Option<String>,
    pub text: String,
    /// Whisper's probability that this is not speech, if the engine reports it.
    pub no_speech_prob: Option<f64>,
    /// Whisper's mean token log-probability, if the engine reports it.
    pub avg_logprob: Option<f64>,
}

impl Segment {
    pub fn new(start: f64, end: f64, speaker: Option<&str>, text: &str) -> Segment {
        Segment {
            start,
            end,
            speaker: speaker.map(String::from),
            text: normalize_space(text),
            no_speech_prob: None,
            avg_logprob: None,
        }
    }

    pub fn is_me(&self) -> bool {
        self.speaker.as_deref() == Some("me")
    }
}

/// Collapses tabs, newlines and runs of spaces into single spaces.
pub fn normalize_space(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Lowercase words without punctuation, for comparing texts. Apostrophes stay ("let's").
pub fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !(c.is_alphanumeric() || c == '\'' || c == '’'))
        .filter(|w| !w.is_empty())
        .map(String::from)
        .collect()
}

/// Parses Whisper JSON into segments shifted by `offset` seconds (a chunk's position in the
/// recording). Understands whisper.cpp's `-oj` output (`transcription[].offsets`, ms) and the
/// OpenAI-style `segments[]` (seconds) of verbose_json, openai-whisper and faster-whisper.
pub fn from_whisper_json(v: &Value, offset: f64, speaker: Option<&str>) -> Result<Vec<Segment>> {
    if let Some(items) = v.get("transcription").and_then(Value::as_array) {
        items
            .iter()
            .map(|it| {
                let from = it["offsets"]["from"]
                    .as_f64()
                    .context("segment without offsets")?;
                let to = it["offsets"]["to"]
                    .as_f64()
                    .context("segment without offsets")?;
                let text = it["text"].as_str().unwrap_or_default();
                Ok(Segment::new(
                    offset + from / 1000.0,
                    offset + to / 1000.0,
                    speaker,
                    text,
                ))
            })
            .collect()
    } else if let Some(items) = v.get("segments").and_then(Value::as_array) {
        items
            .iter()
            .map(|it| {
                let start = it["start"].as_f64().context("segment without start")?;
                let end = it["end"].as_f64().context("segment without end")?;
                let text = it["text"].as_str().unwrap_or_default();
                let mut s = Segment::new(offset + start, offset + end, speaker, text);
                s.no_speech_prob = it.get("no_speech_prob").and_then(Value::as_f64);
                s.avg_logprob = it.get("avg_logprob").and_then(Value::as_f64);
                Ok(s)
            })
            .collect()
    } else {
        bail!("no segments in the response")
    }
}

/// Cleans up segments from one or more sides into one time-ordered transcript:
///  - drops empty segments;
///  - caps each segment's end at the next start of the same speaker (Whisper rounds a
///    chunk's last segment up past the chunk end);
///  - drops "me" segments that are an echo of the other side: with speakers instead of
///    headphones the mic also picks up the call audio. A "me" segment overlapping a "them"
///    segment in time, with >= 60% of its words also in that segment, is treated as echo.
pub fn merge(mut segs: Vec<Segment>) -> Vec<Segment> {
    segs.retain(|s| !s.text.is_empty());
    segs.sort_by(|a, b| a.speaker.cmp(&b.speaker).then(a.start.total_cmp(&b.start)));
    for i in 1..segs.len() {
        if segs[i - 1].speaker == segs[i].speaker && segs[i - 1].end > segs[i].start {
            segs[i - 1].end = segs[i].start;
        }
    }
    // Stable: segments starting at the same moment keep speaker order.
    segs.sort_by(|a, b| a.start.total_cmp(&b.start));
    let echo: Vec<bool> = segs.iter().map(|s| is_echo(s, &segs)).collect();
    segs.into_iter()
        .zip(echo)
        .filter_map(|(s, e)| (!e).then_some(s))
        .collect()
}

fn is_echo(s: &Segment, all: &[Segment]) -> bool {
    if !s.is_me() {
        return false;
    }
    let mine: HashSet<String> = words(&s.text).into_iter().collect();
    if mine.is_empty() {
        return false;
    }
    all.iter()
        .filter(|o| o.speaker.is_some() && !o.is_me())
        .filter(|o| o.start <= s.end + 1.0 && o.end >= s.start - 1.0)
        .any(|o| {
            let theirs: HashSet<String> = words(&o.text).into_iter().collect();
            let common = mine.iter().filter(|w| theirs.contains(*w)).count();
            common as f64 / mine.len() as f64 >= 0.6
        })
}

/// Fraction (0..1) of the call side's words (4+ letters, so "the"/"and" don't count) that
/// the mic side also has within 2 s. High means the mic recorded the call audio as well
/// (speakers, no echo cancellation). Segments are long, so each word's time is estimated
/// from its position in its segment; otherwise a topic word you said a few seconds before
/// them would count as echo.
pub fn echo_ratio(me: &[Segment], them: &[Segment]) -> f64 {
    let mut mine: HashMap<String, Vec<f64>> = HashMap::new();
    for (w, t) in me.iter().flat_map(timed_words) {
        mine.entry(w).or_default().push(t);
    }
    let theirs: Vec<(String, f64)> = them.iter().flat_map(timed_words).collect();
    if theirs.is_empty() {
        return 0.0;
    }
    let found = theirs
        .iter()
        .filter(|(w, t)| {
            mine.get(w)
                .is_some_and(|ts| ts.iter().any(|x| (x - t).abs() <= 2.0))
        })
        .count();
    found as f64 / theirs.len() as f64
}

fn timed_words(s: &Segment) -> Vec<(String, f64)> {
    let ws = words(&s.text);
    let n = ws.len() as f64;
    ws.into_iter()
        .enumerate()
        .filter(|(_, w)| w.chars().count() >= 4)
        .map(|(i, w)| (w, s.start + (s.end - s.start) * (i as f64 + 0.5) / n))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn seg(start: f64, end: f64, spk: &str, text: &str) -> Segment {
        Segment::new(start, end, Some(spk), text)
    }

    #[test]
    fn parses_whisper_cpp_and_openai_json() {
        let cpp = json!({"transcription": [{"offsets": {"from": 1500, "to": 3000}, "text": " hi\tthere "}]});
        let s = from_whisper_json(&cpp, 10.0, Some("me")).unwrap();
        assert_eq!(s, vec![seg(11.5, 13.0, "me", "hi there")]);

        let oai = json!({"segments": [{"start": 1.0, "end": 2.0, "text": " a ", "no_speech_prob": 0.9, "avg_logprob": -1.5}]});
        let s = from_whisper_json(&oai, 0.0, None).unwrap();
        assert_eq!(
            (
                s[0].text.as_str(),
                s[0].no_speech_prob,
                s[0].speaker.clone()
            ),
            ("a", Some(0.9), None)
        );

        assert!(from_whisper_json(&json!({"text": "plain"}), 0.0, None).is_err());
        assert!(from_whisper_json(&json!({"transcription": []}), 0.0, None)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn merge_orders_clamps_and_drops_echo() {
        let segs = vec![
            seg(
                7.0,
                16.0,
                "them",
                "Yes, I can hear you fine. The migration is almost done.",
            ),
            seg(1.0, 6.0, "me", "Hi, can you hear me?"),
            seg(4.0, 9.0, "me", "Talk about the migration."),
            // echo of their line on the mic
            seg(
                7.2,
                15.0,
                "me",
                "I can hear you fine, the migration is almost done",
            ),
            seg(0.0, 0.5, "them", ""),
        ];
        let m = merge(segs);
        let got: Vec<(f64, f64, &str)> = m
            .iter()
            .map(|s| (s.start, s.end, s.speaker.as_deref().unwrap()))
            .collect();
        assert_eq!(
            got,
            vec![(1.0, 4.0, "me"), (4.0, 7.2, "me"), (7.0, 16.0, "them")]
        );
    }

    #[test]
    fn echo_ratio_uses_word_times() {
        let them = vec![seg(
            7.0,
            13.0,
            "them",
            "Yes I can hear you fine, migration almost done",
        )];
        // Same topic word, said seconds earlier inside a long segment: not echo.
        let me_overlap = vec![seg(1.0, 12.0, "me", "Hi can you hear me I wanted to talk about the database migration today sorry to interrupt")];
        assert!(echo_ratio(&me_overlap, &them) < 0.2);
        let me_echo = vec![seg(
            7.1,
            13.0,
            "me",
            "Yes I can hear you fine migration almost done",
        )];
        assert!(echo_ratio(&me_echo, &them) > 0.8);
        assert_eq!(echo_ratio(&me_echo, &[]), 0.0);
    }
}
