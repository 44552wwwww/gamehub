"""
Generate the starlight UI sound set shipped in src/assets/sounds/original.

Only the starlight series is synthesized here: the harbor files are the PS5
sound set that ships as the default preset, so running this script must not
touch them.

Run: python3 scripts/generate_ui_sounds.py
"""

import os
import wave

import numpy as np

SR = 48000
OUT_DIR = os.path.join(os.path.dirname(__file__), "..", "src", "assets", "sounds", "original")


def env_ad(n: int, attack: float, decay: float, curve: float = 3.0) -> np.ndarray:
    """Attack then exponential decay envelope."""
    t = np.arange(n) / SR
    a = np.clip(t / max(attack, 1e-4), 0.0, 1.0)
    d = np.exp(-np.clip(t - attack, 0.0, None) * curve / max(decay, 1e-4))
    return a * d


def sine(freq: float, n: int, phase: float = 0.0) -> np.ndarray:
    t = np.arange(n) / SR
    return np.sin(2 * np.pi * freq * t + phase)


def glide(f0: float, f1: float, n: int, curve: float = 1.0) -> np.ndarray:
    """Sine with an exponential pitch sweep."""
    x = np.linspace(0.0, 1.0, n) ** curve
    freq = f0 * (f1 / f0) ** x
    phase = 2 * np.pi * np.cumsum(freq) / SR
    return np.sin(phase)


def band_noise(duration: float, lo: float, hi: float, tilt: float = 0.0, seed: int = 7) -> np.ndarray:
    """White noise shaped in the frequency domain into a soft band."""
    n = int(SR * duration)
    rng = np.random.default_rng(seed)
    spec = np.fft.rfft(rng.normal(0.0, 1.0, n))
    freqs = np.fft.rfftfreq(n, 1 / SR)
    mask = np.ones_like(freqs)
    mask *= 1.0 / (1.0 + (lo / np.maximum(freqs, 1.0)) ** 4)
    mask *= 1.0 / (1.0 + (freqs / hi) ** 4)
    if tilt:
        mask *= (np.maximum(freqs, 1.0) / 1000.0) ** tilt
    out = np.fft.irfft(spec * mask, n)
    rms = np.sqrt(np.mean(out ** 2))
    return out / (rms if rms > 1e-9 else 1.0)


def lowpass(signal: np.ndarray, cutoff: float) -> np.ndarray:
    n = len(signal)
    spec = np.fft.rfft(signal)
    freqs = np.fft.rfftfreq(n, 1 / SR)
    spec *= 1.0 / (1.0 + (freqs / cutoff) ** 2)
    return np.fft.irfft(spec, n)


def reverb(signal: np.ndarray, tail: float, damp: float, mix: float, seed: int = 3) -> np.ndarray:
    """Convolution reverb with a decaying, low passed noise impulse."""
    n_ir = int(SR * tail)
    rng = np.random.default_rng(seed)
    ir = rng.normal(0.0, 1.0, n_ir) * np.exp(-np.arange(n_ir) / (SR * tail) * 6.0)
    ir = lowpass(ir, damp)
    ir[0] = 1.0  # keep a touch of direct signal
    ir /= np.max(np.abs(ir)) + 1e-9
    ir *= 0.45  # keep the tail behind the direct sound
    size = len(signal) + n_ir
    wet = np.fft.irfft(np.fft.rfft(signal, size) * np.fft.rfft(ir, size), size)[: len(signal)]
    # Keep the wet path at the same peak as the dry one so long tails cannot
    # pile extra energy on top of the direct sound.
    peak = np.max(np.abs(wet))
    if peak > 1e-9:
        wet *= np.max(np.abs(signal)) / peak
    return signal * (1.0 - mix) + wet * mix


def normalize_loudness(signal: np.ndarray, target_rms: float, ceiling: float = 0.86) -> np.ndarray:
    """Level every sound to a comparable perceived loudness instead of peak."""
    signal = np.nan_to_num(signal)
    rms = np.sqrt(np.mean(signal ** 2))
    if rms < 1e-9:
        return signal
    signal = signal * (target_rms / rms)
    peak = np.max(np.abs(signal))
    if peak > ceiling:
        signal *= ceiling / peak
    return signal


def soft_clip(signal: np.ndarray) -> np.ndarray:
    return np.tanh(signal * 1.1) * 0.95


def limit(signal: np.ndarray, seconds: float, fade: float = 0.02) -> np.ndarray:
    """Cap length and fade the tail so a cut never clicks."""
    n = int(SR * seconds)
    if len(signal) <= n:
        return signal
    out = signal[:n].copy()
    m = int(SR * fade)
    out[-m:] *= np.linspace(1.0, 0.0, m)
    return out


# ------------------------------------------------------------- starlight set

def starlight_move() -> np.ndarray:
    dur = 0.30
    n = int(SR * dur)
    body = sine(1318.5, n) + 0.25 * sine(2637.0, n, 0.5) + 0.1 * sine(3956.0, n, 0.2)
    body *= env_ad(n, 0.003, 0.05, 6.5)
    spark = band_noise(dur, 2000, 9000, 0.2, seed=31) * env_ad(n, 0.002, 0.02, 8.0) * 0.06
    return reverb(body + spark, 0.45, 7000, 0.24, seed=31)


def starlight_game() -> np.ndarray:
    dur = 0.45
    n = int(SR * dur)
    step1 = sine(987.8, n) * env_ad(n, 0.004, 0.07, 5.5)
    second = np.concatenate([np.zeros(int(SR * 0.055)),
                             (sine(1479.98, n) * env_ad(n, 0.004, 0.09, 5.0))[: n - int(SR * 0.055)]]) * 0.8
    shimmer = 0.3 * sine(2959.96, n, 0.3) * env_ad(n, 0.006, 0.06, 5.0)
    return reverb(step1 + second + shimmer, 0.5, 8000, 0.3, seed=33)


def starlight_page() -> np.ndarray:
    """Rising tonal shimmer instead of filtered noise, so it reads as air not hiss."""
    dur = 0.95
    n = int(SR * dur)
    lift = glide(587.33, 1174.66, n, 1.5) * env_ad(n, 0.16, 0.34, 2.2) * 0.55
    lift += 0.3 * glide(1174.66, 2349.32, n, 1.5) * env_ad(n, 0.20, 0.26, 2.4)
    sparkle = 0.16 * sine(3135.96, n, 0.4) * env_ad(n, 0.22, 0.22, 2.6)
    air = band_noise(dur, 2500, 11000, 0.2, seed=35) * env_ad(n, 0.20, 0.30, 2.2) * 0.05
    return reverb(lift + sparkle + air, 0.9, 9000, 0.32, seed=35)


def starlight_confirm() -> np.ndarray:
    dur = 1.0
    n = int(SR * dur)
    bell = sine(1046.5, n) + 0.5 * sine(2093.0, n, 0.2) + 0.22 * sine(3139.5, n, 0.4) + 0.1 * sine(4186.0, n, 0.1)
    bell *= env_ad(n, 0.005, 0.22, 3.2)
    add = np.concatenate([np.zeros(int(SR * 0.06)),
                          (sine(1567.98, n) * env_ad(n, 0.005, 0.18, 3.4))[: n - int(SR * 0.06)]]) * 0.4
    return reverb(bell + add, 0.85, 9500, 0.34, seed=39)


def starlight_back() -> np.ndarray:
    dur = 1.0
    n = int(SR * dur)
    bell = sine(1567.98, n) + 0.45 * sine(1046.5, n, 0.25) + 0.2 * sine(783.99, n, 0.5)
    bell *= env_ad(n, 0.005, 0.18, 3.4)
    tail = np.concatenate([np.zeros(int(SR * 0.055)),
                           (sine(1046.5, n) * env_ad(n, 0.006, 0.2, 3.0))[: n - int(SR * 0.055)]]) * 0.45
    return reverb(bell + tail, 0.8, 8500, 0.32, seed=41)


def starlight_launch() -> np.ndarray:
    dur = 1.85
    n = int(SR * dur)
    arp = np.zeros(n)
    for freq, delay in [(523.25, 0.00), (783.99, 0.16), (1046.5, 0.32)]:
        s = int(SR * delay)
        arp[s:] += sine(freq, n - s) * env_ad(n - s, 0.010, 0.50, 2.2) * 0.5
        arp[s:] += sine(freq * 2, n - s, 0.3) * env_ad(n - s, 0.012, 0.36, 2.6) * 0.18
    pad_tone = glide(261.63, 523.25, n, 1.5) * env_ad(n, 0.2, 0.8, 1.7) * 0.22
    air = band_noise(dur, 2500, 9000, 0.2, seed=43) * env_ad(n, 0.24, 0.7, 1.6) * 0.06
    return reverb(arp + pad_tone + air, 1.2, 9000, 0.38, seed=43)


def starlight_success() -> np.ndarray:
    """Three-note shimmer with tonal partials; the noise bed is only a hint of air."""
    dur = 1.85
    n = int(SR * dur)
    out = np.zeros(n)
    for freq, delay, weight in [(880.0, 0.0, 0.5), (1318.5, 0.11, 0.42), (1760.0, 0.22, 0.34)]:
        s = int(SR * delay)
        seg = sine(freq, n - s) * env_ad(n - s, 0.008, 0.6, 2.0)
        seg += 0.3 * sine(freq * 2, n - s, 0.4) * env_ad(n - s, 0.010, 0.4, 2.4)
        seg += 0.1 * sine(freq * 3, n - s, 0.7) * env_ad(n - s, 0.012, 0.26, 2.8)
        out[s:] += seg * weight
    air = band_noise(dur, 3500, 12000, 0.3, seed=47) * env_ad(n, 0.3, 0.7, 1.4) * 0.04
    return reverb(out + air, 1.3, 10000, 0.4, seed=47)


def starlight_failure() -> np.ndarray:
    dur = 1.3
    n = int(SR * dur)
    body = sine(220.0, n) + 0.5 * sine(207.65, n, 0.4) + 0.2 * sine(440.0, n, 0.7)
    body *= env_ad(n, 0.04, 0.34, 2.6)
    body = lowpass(body, 1500)
    fall = glide(329.63, 220.0, n, 1.2) * env_ad(n, 0.010, 0.42, 2.4) * 0.22
    return reverb(body + fall, 0.9, 2200, 0.26, seed=49)


SOUNDS = {
    "starlight-move": starlight_move,
    "starlight-game": starlight_game,
    "starlight-page": starlight_page,
    "starlight-confirm": starlight_confirm,
    "starlight-back": starlight_back,
    "starlight-launch": starlight_launch,
    "starlight-success": starlight_success,
    "starlight-failure": starlight_failure,
}


def target_rms(duration: float) -> float:
    if duration < 0.5:
        return 0.11
    if duration < 1.2:
        return 0.095
    return 0.085


def write_wav(path: str, signal: np.ndarray) -> None:
    pcm = np.clip(signal, -1.0, 1.0)
    pcm = (pcm * 32767.0).astype(np.int16)
    with wave.open(path, "wb") as f:
        f.setnchannels(1)
        f.setsampwidth(2)
        f.setframerate(SR)
        f.writeframes(pcm.tobytes())


def main() -> None:
    os.makedirs(OUT_DIR, exist_ok=True)
    for name, build in SOUNDS.items():
        audio = soft_clip(build())
        audio = normalize_loudness(audio, target_rms(len(audio) / SR))
        audio = soft_clip(audio * 1.05)
        audio = limit(audio, 1.9)
        path = os.path.join(OUT_DIR, f"{name}.wav")
        write_wav(path, audio)
        print(f"{name}.wav {len(audio) / SR:.2f}s")


if __name__ == "__main__":
    main()
