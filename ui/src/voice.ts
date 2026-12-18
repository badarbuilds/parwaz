// Microphone capture for voice commands (all-phases integration).
//
// Buddy click -> startVoiceCapture() in the companion window; a second
// click, ~1.6s of silence after speech, or a 30s cap stops it. The audio
// goes to the host as base64 (invoke 'transcribe_audio' {audioBase64,
// mime}, see session.ts) and the transcript is submitted as a task with
// source 'voice'. No big window ever opens for voice.
//
// Honest limits: WebView2 may refuse getUserMedia (permission policy /
// no mic). Every failure is a typed VoiceError the UI shows plainly,
// with the typed command bar (right-click buddy / Ctrl+Space) as the
// fallback. Nothing is recorded before capture starts, and the mic
// stream is stopped the moment capture ends.

export type VoiceErrorKind = 'unsupported' | 'permission' | 'no-mic' | 'empty' | 'failed';

export class VoiceError extends Error {
  readonly kind: VoiceErrorKind;
  constructor(kind: VoiceErrorKind, message: string) {
    super(message);
    this.kind = kind;
  }
}

export interface VoiceCapture {
  /** Stop now and resolve with the recorded audio. */
  stop: () => Promise<{ blob: Blob; mime: string }>;
  /** Abandon the recording (mic off, nothing sent). */
  cancel: () => void;
  /** Resolves when capture ends on its own (silence / cap). */
  done: Promise<{ blob: Blob; mime: string }>;
}

const MAX_MS = 30_000;
const SILENCE_MS = 1_600;
const SPEECH_RMS = 0.015;

function pickMime(): string {
  const candidates = [
    'audio/webm;codecs=opus',
    'audio/webm',
    'audio/ogg;codecs=opus',
    'audio/mp4',
  ];
  for (const c of candidates) {
    if (typeof MediaRecorder !== 'undefined' && MediaRecorder.isTypeSupported(c)) return c;
  }
  return '';
}

export async function startVoiceCapture(
  onLevel?: (level: number) => void,
): Promise<VoiceCapture> {
  if (!navigator.mediaDevices?.getUserMedia || typeof MediaRecorder === 'undefined') {
    throw new VoiceError(
      'unsupported',
      'Microphone capture is not available here. Right-click me to type instead.',
    );
  }
  let stream: MediaStream;
  try {
    stream = await navigator.mediaDevices.getUserMedia({
      audio: { echoCancellation: true, noiseSuppression: true },
    });
  } catch (e) {
    const name = e instanceof Error ? e.name : '';
    if (name === 'NotAllowedError' || name === 'SecurityError') {
      throw new VoiceError(
        'permission',
        'Microphone permission was refused. Allow the mic for Parwaz, or right-click me to type.',
      );
    }
    if (name === 'NotFoundError' || name === 'OverconstrainedError') {
      throw new VoiceError('no-mic', 'No microphone was found. Right-click me to type instead.');
    }
    throw new VoiceError('failed', 'The microphone could not start. Right-click me to type instead.');
  }

  const mime = pickMime();
  const recorder = new MediaRecorder(stream, mime ? { mimeType: mime } : undefined);
  const chunks: Blob[] = [];
  recorder.addEventListener('dataavailable', (e) => {
    if (e.data.size > 0) chunks.push(e.data);
  });

  let audioCtx: AudioContext | null = null;
  let raf = 0;
  let capTimer = 0;
  let settled = false;
  let resolveDone!: (v: { blob: Blob; mime: string }) => void;
  let rejectDone!: (e: unknown) => void;
  const done = new Promise<{ blob: Blob; mime: string }>((res, rej) => {
    resolveDone = res;
    rejectDone = rej;
  });
  // Callers may use stop() instead of done; avoid unhandled rejection.
  done.catch(() => undefined);

  const cleanup = (): void => {
    window.clearTimeout(capTimer);
    cancelAnimationFrame(raf);
    stream.getTracks().forEach((t) => t.stop());
    if (audioCtx) void audioCtx.close().catch(() => undefined);
    audioCtx = null;
  };

  const finish = (cancelled: boolean): void => {
    if (settled) return;
    settled = true;
    const finishUp = (): void => {
      cleanup();
      if (cancelled) {
        rejectDone(new VoiceError('empty', 'Recording cancelled.'));
        return;
      }
      const blob = new Blob(chunks, { type: recorder.mimeType || mime || 'audio/webm' });
      if (blob.size < 800) {
        rejectDone(new VoiceError('empty', 'I did not hear anything. Click me and try again.'));
        return;
      }
      resolveDone({ blob, mime: blob.type });
    };
    if (recorder.state !== 'inactive') {
      recorder.addEventListener('stop', finishUp, { once: true });
      recorder.stop();
    } else {
      finishUp();
    }
  };

  // Silence detection: once speech is heard, ~1.6s quiet ends capture.
  try {
    audioCtx = new AudioContext();
    const source = audioCtx.createMediaStreamSource(stream);
    const analyser = audioCtx.createAnalyser();
    analyser.fftSize = 512;
    source.connect(analyser);
    const buf = new Float32Array(analyser.fftSize);
    let heardSpeech = false;
    let quietSince = 0;
    const tick = (): void => {
      if (settled) return;
      analyser.getFloatTimeDomainData(buf);
      let sum = 0;
      for (const v of buf) sum += v * v;
      const rms = Math.sqrt(sum / buf.length);
      onLevel?.(Math.min(1, rms * 6));
      const now = performance.now();
      if (rms > SPEECH_RMS) {
        heardSpeech = true;
        quietSince = 0;
      } else if (heardSpeech) {
        if (!quietSince) quietSince = now;
        else if (now - quietSince > SILENCE_MS) {
          finish(false);
          return;
        }
      }
      raf = requestAnimationFrame(tick);
    };
    raf = requestAnimationFrame(tick);
  } catch {
    // No analyser (rare): manual stop + cap still work.
  }

  capTimer = window.setTimeout(() => finish(false), MAX_MS);
  recorder.start(250);

  return {
    stop: () => {
      finish(false);
      return done;
    },
    cancel: () => finish(true),
    done,
  };
}

/** Blob -> base64 (no data: prefix), chunked so big clips don't blow up. */
export async function blobToBase64(blob: Blob): Promise<string> {
  const buf = new Uint8Array(await blob.arrayBuffer());
  let binary = '';
  const CHUNK = 0x8000;
  for (let i = 0; i < buf.length; i += CHUNK) {
    binary += String.fromCharCode(...buf.subarray(i, i + CHUNK));
  }
  return btoa(binary);
}
