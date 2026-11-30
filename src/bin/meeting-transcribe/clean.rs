//! Removes text Whisper made up. Whisper was trained on subtitled video, so on silence, noise
//! or music it tends to write subtitle credits and outros ("Thanks for watching!"), and it
//! sometimes gets stuck repeating one phrase. Applied to each side's segments (in time order)
//! before merging.

use crate::segment::{words, Segment};

pub struct Dropped {
    pub segment: Segment,
    pub reason: &'static str,
}

#[derive(Default)]
pub struct Report {
    pub dropped: Vec<Dropped>,
    /// Segments whose text had a repetition loop collapsed.
    pub collapsed: usize,
}

/// Whole-segment texts (as `words()` joined by spaces) that are almost always invented.
/// "Thank you" alone is NOT here: people say it in meetings all the time.
const PHRASES: &[&str] = &[
    "thanks for watching",
    "thank you for watching",
    "thank you so much for watching",
    "thanks for watching see you next time",
    "thank you for watching see you next time",
    "please subscribe",
    "please like and subscribe",
    "like and subscribe",
    "don't forget to like and subscribe",
    "see you in the next video",
    "subscribe to my channel",
    "дякую за перегляд",
    "дякуємо за перегляд",
    "підписуйтесь на канал",
    "спасибо за просмотр",
    "продолжение следует",
    "подписывайтесь на канал",
    "ご視聴ありがとうございました",
];

/// Substrings (of the lowercased text) of subtitle-credit lines.
const CREDITS: &[&str] = &[
    "amara.org",
    "dimatorzok",
    "subtitles by",
    "captions by",
    "субтитры сделал",
    "субтитры создавал",
    "субтитры подготовил",
    "редактор субтитров",
    "субтитри створено",
    "субтитри зроблено",
];

pub fn clean(segs: Vec<Segment>, report: &mut Report) -> Vec<Segment> {
    let mut out: Vec<Segment> = Vec::with_capacity(segs.len());
    for mut s in segs {
        if let Some(reason) = made_up(&s) {
            report.dropped.push(Dropped { segment: s, reason });
            continue;
        }
        if let Some(text) = collapse_repeats(&s.text) {
            s.text = text;
            report.collapsed += 1;
        }
        // Whisper loops can also span segments: the same sentence again and again.
        let w = words(&s.text);
        if w.len() >= 3 {
            if let Some(prev) = out.iter().rev().find(|p| p.speaker == s.speaker) {
                if words(&prev.text) == w {
                    report.dropped.push(Dropped {
                        segment: s,
                        reason: "repeat of the previous segment",
                    });
                    continue;
                }
            }
        }
        out.push(s);
    }
    out
}

fn made_up(s: &Segment) -> Option<&'static str> {
    let t = s.text.trim();
    let wrapped =
        |open: char, close: char| t.len() >= 2 && t.starts_with(open) && t.ends_with(close);
    if wrapped('[', ']')
        || wrapped('(', ')')
        || wrapped('*', '*')
        || t.chars().all(|c| !c.is_alphanumeric())
    {
        return Some("non-speech tag");
    }
    // Whisper's own rule for "this was silence": likely no speech AND low confidence.
    if let (Some(nsp), Some(lp)) = (s.no_speech_prob, s.avg_logprob) {
        if nsp > 0.6 && lp < -1.0 {
            return Some("rated as no speech");
        }
    }
    let lower = t.to_lowercase();
    if CREDITS.iter().any(|c| lower.contains(c)) {
        return Some("subtitle credit");
    }
    let joined = words(t).join(" ");
    if PHRASES.contains(&joined.as_str()) {
        return Some("typical invented phrase");
    }
    None
}

/// Collapses a phrase of 1-20 words repeated back to back ("I think I think I think ...") to
/// one occurrence: 3+ repeats covering 6+ words, or a phrase of 8+ words twice. Returns None
/// if nothing changed.
fn collapse_repeats(text: &str) -> Option<String> {
    let toks: Vec<&str> = text.split_whitespace().collect();
    let norm: Vec<String> = toks.iter().map(|t| words(t).join(" ")).collect();
    let mut out: Vec<&str> = Vec::with_capacity(toks.len());
    let mut changed = false;
    let mut i = 0;
    while i < toks.len() {
        let mut best: Option<(usize, usize)> = None; // (phrase length, repeats)
        for n in 1..=20 {
            if i + 2 * n > toks.len() {
                break;
            }
            if norm[i..i + n].iter().any(String::is_empty) {
                continue;
            }
            let mut reps = 1;
            while i + (reps + 1) * n <= toks.len()
                && (0..n).all(|k| norm[i + k] == norm[i + reps * n + k])
            {
                reps += 1;
            }
            // Short phrases need 3+ repeats ("no, no, no" is real speech); 8+ words said
            // twice back to back word for word is a loop.
            let looped = (reps >= 3 && n * reps >= 6) || (reps >= 2 && n >= 8);
            if looped && best.is_none_or(|(bn, br)| n * reps > bn * br) {
                best = Some((n, reps));
            }
        }
        match best {
            Some((n, reps)) => {
                out.extend_from_slice(&toks[i..i + n]);
                i += n * reps;
                changed = true;
            }
            None => {
                out.push(toks[i]);
                i += 1;
            }
        }
    }
    changed.then(|| out.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(start: f64, text: &str) -> Segment {
        Segment::new(start, start + 2.0, Some("them"), text)
    }

    #[test]
    fn drops_made_up_segments() {
        let mut nsp = seg(9.0, "So yeah.");
        nsp.no_speech_prob = Some(0.9);
        nsp.avg_logprob = Some(-1.4);
        let segs = vec![
            seg(0.0, "[BLANK_AUDIO]"),
            seg(1.0, "Let's start with the budget."),
            seg(3.0, "Thanks for watching!"),
            seg(5.0, "Субтитры сделал DimaTorzok"),
            seg(7.0, "Thank you."),
            nsp,
            seg(11.0, "♪ ♪"),
            seg(13.0, "Дякую за перегляд!"),
        ];
        let mut r = Report::default();
        let kept: Vec<String> = clean(segs, &mut r).into_iter().map(|s| s.text).collect();
        assert_eq!(kept, vec!["Let's start with the budget.", "Thank you."]);
        assert_eq!(r.dropped.len(), 6);
    }

    #[test]
    fn collapses_loops() {
        assert_eq!(
            collapse_repeats("So I think, I think, I think, I think we should go").as_deref(),
            Some("So I think, we should go")
        );
        assert_eq!(collapse_repeats("no no no").as_deref(), None);
        assert_eq!(collapse_repeats("a b c d e").as_deref(), None);
        assert_eq!(collapse_repeats("ok ok ok ok ok ok").as_deref(), Some("ok"));
        let s = "I'm not sure if I'll be able to do it right now, but";
        assert_eq!(
            collapse_repeats(&format!("{s} {s} {s} right now.")),
            Some(format!("{s} right now."))
        );
        assert_eq!(
            collapse_repeats(&format!("{s} {s} done")),
            Some(format!("{s} done"))
        );
        assert_eq!(collapse_repeats("we can we can do it"), None);
    }

    #[test]
    fn drops_repeated_segments_per_speaker() {
        let mut me = seg(2.0, "We need to test the rollback.");
        me.speaker = Some("me".into());
        let segs = vec![
            seg(0.0, "We need to test the rollback."),
            me,
            seg(4.0, "We need to test the rollback"),
            seg(6.0, "Yes."),
            seg(8.0, "Yes."),
        ];
        let mut r = Report::default();
        let kept = clean(segs, &mut r);
        assert_eq!(kept.len(), 4); // the "them" repeat goes; "me" and short "Yes." stay
        assert_eq!(r.dropped[0].reason, "repeat of the previous segment");
    }
}
