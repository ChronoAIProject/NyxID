use super::transcript::{Segment, Speaker};

#[derive(Default)]
pub(super) struct PlaybackLag {
    watermark_ms: i64,
    lag_ms: i64,
}

impl PlaybackLag {
    pub(super) fn observe(&mut self, watermark_ms: i64, reported_at_ms: i64) {
        if watermark_ms > self.watermark_ms {
            self.watermark_ms = watermark_ms;
            self.lag_ms = reported_at_ms.saturating_sub(watermark_ms).max(0);
        }
    }

    pub(super) fn observe_session(
        &mut self,
        row: &crate::models::assistant_voice_session::VoiceSession,
    ) {
        if let Some(advance) = row.playback_advance.as_ref().filter(|advance| {
            advance.generation == row.generation && advance.watermark_ms == row.playback_ms
        }) {
            self.observe(
                advance.watermark_ms,
                (advance.at - row.created_at).num_milliseconds(),
            );
        } else {
            // Older writers can advance the watermark without its timestamp.
            // Liveness timestamps cannot supply the missing playback evidence.
            self.watermark_ms = row.playback_ms;
            self.lag_ms = 0;
        }
    }

    pub(super) fn milliseconds(&self) -> i64 {
        self.lag_ms
    }
}

pub(super) fn possible_echo(input: &Segment, output: &Segment, playback_lag_ms: i64) -> bool {
    let playback_end_ms = output.end_ms.saturating_add(playback_lag_ms.max(0));
    output.speaker == Speaker::Assistant
        && input.end_ms > output.start_ms
        && (input.start_ms < playback_end_ms
            || (input.start_ms < playback_end_ms.saturating_add(1500)
                && (contains_speech(&output.text, &input.text)
                    || super::hangup_command::forms(&input.text).is_some_and(|forms| {
                        forms.iter().any(|form| contains_speech(&output.text, form))
                    }))))
}

fn contains_speech(output: &str, input: &str) -> bool {
    let command = super::hangup_command::forms(input).is_some();
    let output = normalized(output);
    let input = normalized(input);
    if input.is_empty() {
        return false;
    }
    let compact_output: String = output.chars().filter(|c| !c.is_whitespace()).collect();
    let compact_input: String = input.chars().filter(|c| !c.is_whitespace()).collect();
    if compact_output == compact_input {
        return true;
    }
    if input
        .chars()
        .any(|c| matches!(c as u32, 0x3400..=0x9fff | 0x20000..=0x2fa1f))
    {
        if !command {
            return compact_output.contains(&compact_input);
        }
        // Mandarin permits a command after unspaced speech, but a longer word
        // must not supply one. Retain word ends while allowing ASR spaces inside.
        let mut end = 0;
        output.split_whitespace().any(|word| {
            end += word.len();
            compact_output[..end].ends_with(&compact_input)
        })
    } else {
        format!(" {output} ").contains(&format!(" {input} "))
    }
}

pub(super) fn normalized(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_alphanumeric() || c.is_whitespace() {
                c
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_lag_does_not_grow_during_silence_or_stale_reports() {
        let mut lag = PlaybackLag::default();
        lag.observe(1000, 4000);
        assert_eq!(lag.milliseconds(), 3000);
        lag.observe(1000, 25_000);
        lag.observe(900, 30_000);
        assert_eq!(lag.milliseconds(), 3000);
        lag.observe(30_000, 30_500);
        assert_eq!(lag.milliseconds(), 500);
        lag.observe(31_000, 30_500);
        assert_eq!(lag.milliseconds(), 0);
    }

    #[test]
    fn containment_preserves_command_boundaries_and_non_command_subphrases() {
        assert!(contains_speech("You can say HANG UP.", "hang up"));
        assert!(contains_speech("Try this—hang up.", "hang up"));
        assert!(contains_speech("你可以說掛吧。", "掛吧"));
        assert!(contains_speech("你可以說掛 吧。", "掛吧"));
        assert!(!contains_speech("掛吧台", "掛吧"));
        assert!(contains_speech("你可以继续。", "可以"));
        assert!(contains_speech("HANGUP!", "hang up"));
        assert!(!contains_speech("Try to rehang up there.", "hang up"));
        assert!(!contains_speech("hang upside down", "hang up"));
        assert!(!contains_speech("hang up", "..."));
    }
}
