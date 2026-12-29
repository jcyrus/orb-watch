pub mod adpcm;
pub mod ble_relay;
pub mod gemini_live;
pub mod gemini_rest;
pub mod groq;
pub mod vad;

#[derive(Debug)]
pub enum AiEvent {
    /// Raw 24 kHz mono S16_LE audio chunk to stream to the speaker.
    AudioOut24k(Vec<u8>),
    /// Incremental or full transcript text to display on the OLED.
    TranscriptDelta(String),
    /// Model finished speaking this turn.
    TurnComplete,
    /// Recoverable error message to surface on screen.
    Error(String),
}
