"""Audio: sources (WAV, mic), energy VAD, pluggable STT, voice pipeline."""

from .sources import mic_chunks, read_wav, wav_chunks, write_wav
from .stt import FakeSTT, make_stt, transcribe_pcm
from .tts import SpeechResult, make_tts, speech_payload
from .vad import EnergyVAD, rms_dbfs
from .voice import VoiceEvent, VoicePipeline

__all__ = [
    "EnergyVAD",
    "FakeSTT",
    "SpeechResult",
    "VoiceEvent",
    "VoicePipeline",
    "make_stt",
    "make_tts",
    "speech_payload",
    "transcribe_pcm",
    "mic_chunks",
    "read_wav",
    "rms_dbfs",
    "wav_chunks",
    "write_wav",
]
