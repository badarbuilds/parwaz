//! Voice route pick. The brain already implements STT for Gemini,
//! Groq (OpenAI-compatible), and local Parakeet/Whisper
//! (`brain/src/freefall/audio/stt.py`); what is missing today is the
//! client audio path (core has no `send_audio`, see
//! PHASE1-CONTRACT.md §5) and a microphone capture in the shell.
//!
//! Honest latency, short command (~2 s of speech), after the user
//! stops talking: Windows speech / local Parakeet ≈ 0.3–1.5 s on
//! device; Groq Whisper ≈ 0.5–1.5 s network round trip; Gemini audio
//! ≈ 1–3 s. None of these is "instant" — the fast path is what makes
//! the *action* sub-second once a transcript exists. Brain-planned
//! tasks add model planning on top: seconds, network-bound.

/// Where speech becomes text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SttRoute {
    /// Brain STT `gemini:<model>` — same key as the default planner,
    /// zero extra signup. Needs core `send_audio` + mic capture.
    GeminiAudio,
    /// Brain STT `groq:whisper-large-v3-turbo` — free tier, fastest
    /// hosted STT, but a second key for Badar to create.
    GroqWhisper,
    /// Brain STT `parakeet:v3` on device — private/offline, but needs
    /// the brain's `local-stt` extra (not in the current bundle) plus
    /// a one-time model download. Not a v1 route.
    LocalParakeet,
    /// Windows speech recognition in the shell, transcript sent as
    /// text. No key, works before any provider is configured; the
    /// zero-key v1 route. Accuracy/language packs vary by machine.
    WindowsSpeech,
    Off,
}

impl SttRoute {
    /// The `FREEFALL_STT` spec for brain-side routes; `None` when the
    /// transcript is produced client-side (WindowsSpeech) or off.
    pub fn brain_spec(self) -> Option<&'static str> {
        match self {
            SttRoute::GeminiAudio => Some("gemini:gemini-3.5-flash-lite"),
            SttRoute::GroqWhisper => Some("groq:whisper-large-v3-turbo"),
            SttRoute::LocalParakeet => Some("parakeet:v3"),
            SttRoute::WindowsSpeech => None,
            SttRoute::Off => Some("off"),
        }
    }

    /// Key env the route needs, if any (for Settings prompts).
    pub fn key_env(self) -> Option<&'static str> {
        match self {
            SttRoute::GeminiAudio => Some("GEMINI_API_KEY"),
            SttRoute::GroqWhisper => Some("GROQ_API_KEY"),
            _ => None,
        }
    }
}

/// What the shell knows when picking a route. Booleans only — key
/// values never enter this crate's settings snapshot logs.
#[derive(Debug, Clone, Copy, Default)]
pub struct VoiceAvailability {
    pub gemini_key_saved: bool,
    pub groq_key_saved: bool,
    pub local_parakeet_installed: bool,
    pub windows_speech_available: bool,
    /// Core `send_audio` + mic capture landed (Lane G/I).
    pub client_audio_path_ready: bool,
}

/// Pick: same-key Gemini first once audio can reach the brain; Groq
/// next; Parakeet when installed; Windows speech as the zero-key
/// route that works today. Never picks a route whose key is missing.
pub fn recommend(a: VoiceAvailability) -> SttRoute {
    if a.client_audio_path_ready {
        if a.gemini_key_saved {
            return SttRoute::GeminiAudio;
        }
        if a.groq_key_saved {
            return SttRoute::GroqWhisper;
        }
        if a.local_parakeet_installed {
            return SttRoute::LocalParakeet;
        }
    }
    if a.windows_speech_available {
        return SttRoute::WindowsSpeech;
    }
    // Nothing usable yet: Gemini is the default to prompt for, since
    // its key also unlocks the planner.
    SttRoute::GeminiAudio
}

/// Shell-side capture interface (Lane I / lib.rs implement on
/// Windows). Push-to-talk: `start` on buddy click / hotkey, `stop`
/// returns the final transcript, which the shell sends as
/// `GuiCommand::StartTask { source: TaskSource::Voice, .. }`.
pub trait VoiceCapture {
    fn start(&mut self) -> Result<(), String>;
    /// Stop and return the transcript; empty = nothing heard.
    fn stop(&mut self) -> Result<String, String>;
    fn cancel(&mut self);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_key_today_is_windows_speech() {
        let a = VoiceAvailability {
            windows_speech_available: true,
            ..Default::default()
        };
        assert_eq!(recommend(a), SttRoute::WindowsSpeech);
        assert_eq!(SttRoute::WindowsSpeech.brain_spec(), None);
    }

    #[test]
    fn gemini_key_wins_once_audio_path_ready() {
        let a = VoiceAvailability {
            gemini_key_saved: true,
            groq_key_saved: true,
            windows_speech_available: true,
            client_audio_path_ready: true,
            ..Default::default()
        };
        assert_eq!(recommend(a), SttRoute::GeminiAudio);
        assert_eq!(
            SttRoute::GeminiAudio.brain_spec(),
            Some("gemini:gemini-3.5-flash-lite")
        );
    }

    #[test]
    fn groq_then_parakeet_then_prompt_for_gemini() {
        let base = VoiceAvailability {
            client_audio_path_ready: true,
            ..Default::default()
        };
        assert_eq!(
            recommend(VoiceAvailability {
                groq_key_saved: true,
                ..base
            }),
            SttRoute::GroqWhisper
        );
        assert_eq!(
            recommend(VoiceAvailability {
                local_parakeet_installed: true,
                ..base
            }),
            SttRoute::LocalParakeet
        );
        assert_eq!(recommend(base), SttRoute::GeminiAudio);
    }
}
