//! Writes a transcript (merged segments) as txt, srt, vtt or json.

use crate::opts::Format;
use crate::segment::Segment;
use serde::Serialize;

/// Display names for the channel keys.
pub struct Names {
    pub me: String,
    pub them: String,
}

impl Names {
    fn get<'a>(&'a self, key: &'a str) -> &'a str {
        match key {
            "me" => &self.me,
            "them" => &self.them,
            other => other,
        }
    }
}

/// Engines without timestamps give one "segment" per uploaded chunk; only txt makes sense for
/// those, which the caller checks up front.
pub fn render(fmt: Format, segs: &[Segment], names: &Names) -> String {
    match fmt {
        Format::Txt => txt(segs, names),
        Format::Srt => cues(segs, names, ","),
        Format::Vtt => cues(segs, names, "."),
        Format::Json => json(segs, names),
    }
}

/// With speakers: "[00:01:23] Me: ..." lines, consecutive segments of one speaker joined.
/// Without: one segment per line.
fn txt(segs: &[Segment], names: &Names) -> String {
    let mut out = String::new();
    let mut current: Option<&str> = None;
    for s in segs {
        match s.speaker.as_deref() {
            None => {
                if current.take().is_some() {
                    out.push('\n');
                }
                out.push_str(&s.text);
                out.push('\n');
            }
            Some(k) if current == Some(k) => {
                out.push(' ');
                out.push_str(&s.text);
            }
            Some(k) => {
                if current.is_some() {
                    out.push('\n');
                }
                out.push_str(&format!(
                    "[{}] {}: {}",
                    &timestamp(s.start, ".")[..8],
                    names.get(k),
                    s.text
                ));
                current = Some(k);
            }
        }
    }
    if current.is_some() {
        out.push('\n');
    }
    out
}

/// srt (millisecond separator ",", numbered cues, "Me: " prefix) or vtt ("." and `<v Me>`).
fn cues(segs: &[Segment], names: &Names, sep: &str) -> String {
    let vtt = sep == ".";
    let mut out = String::new();
    if vtt {
        out.push_str("WEBVTT\n\n");
    }
    for (i, s) in segs.iter().enumerate() {
        if !vtt {
            out.push_str(&format!("{}\n", i + 1));
        }
        out.push_str(&format!(
            "{} --> {}\n",
            timestamp(s.start, sep),
            timestamp(s.end, sep)
        ));
        match s.speaker.as_deref() {
            Some(k) if vtt => out.push_str(&format!("<v {}>", names.get(k))),
            Some(k) => out.push_str(&format!("{}: ", names.get(k))),
            None => {}
        }
        out.push_str(&s.text);
        out.push_str("\n\n");
    }
    out
}

fn json(segs: &[Segment], names: &Names) -> String {
    #[derive(Serialize)]
    struct Out<'a> {
        segments: Vec<Seg<'a>>,
    }
    #[derive(Serialize)]
    struct Seg<'a> {
        start: f64,
        end: f64,
        speaker: Option<&'a str>,
        text: &'a str,
    }
    let round = |t: f64| (t * 1000.0).round() / 1000.0;
    let out = Out {
        segments: segs
            .iter()
            .map(|s| Seg {
                start: round(s.start),
                end: round(s.end),
                speaker: s.speaker.as_deref().map(|k| names.get(k)),
                text: &s.text,
            })
            .collect(),
    };
    let mut text = serde_json::to_string_pretty(&out).expect("serializing transcript");
    text.push('\n');
    text
}

/// HH:MM:SS<sep>mmm
fn timestamp(t: f64, sep: &str) -> String {
    let ms = (t.max(0.0) * 1000.0).round() as u64;
    format!(
        "{:02}:{:02}:{:02}{sep}{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names() -> Names {
        Names {
            me: "Me".into(),
            them: "Anna".into(),
        }
    }

    fn segs() -> Vec<Segment> {
        vec![
            Segment::new(1.03, 4.0, Some("me"), "Hi."),
            Segment::new(4.0, 6.5, Some("me"), "Can you hear me?"),
            Segment::new(3725.5, 3727.0, Some("them"), "Yes \"loud\" and clear."),
        ]
    }

    #[test]
    fn txt_groups_turns() {
        assert_eq!(
            render(Format::Txt, &segs(), &names()),
            "[00:00:01] Me: Hi. Can you hear me?\n[01:02:05] Anna: Yes \"loud\" and clear.\n"
        );
        let plain = vec![
            Segment::new(0.0, 1.0, None, "one"),
            Segment::new(1.0, 2.0, None, "two"),
        ];
        assert_eq!(render(Format::Txt, &plain, &names()), "one\ntwo\n");
    }

    #[test]
    fn srt_and_vtt() {
        let srt = render(Format::Srt, &segs()[..1], &names());
        assert_eq!(srt, "1\n00:00:01,030 --> 00:00:04,000\nMe: Hi.\n\n");
        let vtt = render(Format::Vtt, &segs()[2..], &names());
        assert_eq!(
            vtt,
            "WEBVTT\n\n01:02:05.500 --> 01:02:07.000\n<v Anna>Yes \"loud\" and clear.\n\n"
        );
    }

    #[test]
    fn json_is_valid() {
        let v: serde_json::Value =
            serde_json::from_str(&render(Format::Json, &segs(), &names())).unwrap();
        assert_eq!(v["segments"][2]["speaker"], "Anna");
        assert_eq!(v["segments"][2]["text"], "Yes \"loud\" and clear.");
        assert_eq!(v["segments"][0]["start"], 1.03);
    }
}
