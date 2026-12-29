//! Dedicated Translator app state and token-minimized prompts.

use crate::config::LanguagePair;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranslateOutput {
    Voice,
    Text,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranslatePhase {
    Idle,
    PickPair,
    Listening { tap_mode: bool },
    Translating,
    Speaking,
    Error,
}

#[derive(Debug, Clone)]
pub struct TranslatorState {
    pub pair_index: usize,
    pub output: TranslateOutput,
    pub phase: TranslatePhase,
    pub rms: f32,
    pub tick: u32,
    pub last_text: String,
    pub scroll: i32,
    pub error: String,
}

impl TranslatorState {
    pub fn new(speak_output: bool) -> Self {
        Self {
            pair_index: 0,
            output: if speak_output {
                TranslateOutput::Voice
            } else {
                TranslateOutput::Text
            },
            phase: TranslatePhase::Idle,
            rms: 0.0,
            tick: 0,
            last_text: String::new(),
            scroll: 0,
            error: String::new(),
        }
    }

    pub fn pair<'a>(&self, pairs: &'a [LanguagePair]) -> &'a LanguagePair {
        let idx = self.pair_index.min(pairs.len().saturating_sub(1));
        &pairs[idx]
    }

    pub fn cycle_pair(&mut self, delta: i32, len: usize) {
        if len == 0 {
            self.pair_index = 0;
            return;
        }
        let step = delta.signum();
        self.pair_index =
            (self.pair_index as i32 + step).rem_euclid(len as i32) as usize;
    }

    pub fn toggle_output(&mut self) {
        self.output = match self.output {
            TranslateOutput::Voice => TranslateOutput::Text,
            TranslateOutput::Text => TranslateOutput::Voice,
        };
    }

    pub fn is_busy(&self) -> bool {
        matches!(
            self.phase,
            TranslatePhase::Listening { .. }
                | TranslatePhase::Translating
                | TranslatePhase::Speaking
        )
    }
}

/// Token-minimized prompt for Gemini Live native speech-to-speech translation.
pub fn voice_prompt(pair: &LanguagePair) -> String {
    format!(
        "Bidirectional speech translator between {} and {}. \
Detect which language is spoken and speak ONLY the natural, accurate translation in the other language. \
Never answer questions, converse, greet, explain, repeat the source, or add filler. \
Preserve numbers, names, and tone. \
If speech is silent or unintelligible, output nothing.",
        pair.a, pair.b
    )
}

/// Token-minimized prompt for Gemini Flash REST audio-to-text translation.
pub fn text_prompt(pair: &LanguagePair) -> String {
    format!(
        "Bidirectional speech translator between {} and {}. \
Detect which language is spoken and output ONLY the natural, accurate translated text in the other language. \
Never answer questions, converse, greet, explain, transliterate, repeat the source, or add labels or quotes. \
Preserve numbers, names, and tone. \
If speech is silent or unintelligible, return empty output.",
        pair.a, pair.b
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompts_are_concise_and_reference_both_languages() {
        let vi = LanguagePair::new("English", "EN", "Vietnamese", "VI");
        let zh = LanguagePair::new("English", "EN", "Chinese", "ZH");

        let vp = voice_prompt(&vi);
        assert!(vp.contains("English") && vp.contains("Vietnamese"));
        assert!(vp.contains("ONLY"));
        assert!(vp.split_whitespace().count() <= 55);

        let tp = text_prompt(&zh);
        assert!(tp.contains("English") && tp.contains("Chinese"));
        assert!(tp.contains("transliterate"));
        assert!(tp.split_whitespace().count() <= 58);
    }

    #[test]
    fn cycle_pair_wraps_cleanly() {
        let mut st = TranslatorState::new(true);
        st.cycle_pair(-1, 2);
        assert_eq!(st.pair_index, 1);
        st.cycle_pair(1, 2);
        assert_eq!(st.pair_index, 0);
        st.toggle_output();
        assert_eq!(st.output, TranslateOutput::Text);
    }
}
