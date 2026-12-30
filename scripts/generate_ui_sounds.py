"""
Generate the original UI sound sets shipped in src/assets/sounds/original.

Two sets, eight actions each, all synthesized from scratch so the app stays
license-free and fully offline:
  harbor-*     warm, low, damped space (mist harbor)
  starlight-*  bright, airy, long shimmering tails (star ripple)

Style target: soft attacks, no harsh transients, gentle reverb tail, close to
the restrained feedback used by Steam Big Picture and PS5 system sounds.

Run: python3 scripts/generate_ui_sounds.py
"""

import os
import wave

import numpy as np

SR = 48000
OUT_DIR = os.path.join(os.path.dirname(__file__), "..", "src", "assets", "sounds", "original")


def t_axis(duration: float) -> np.ndarray:
    return np.arange(int(SR * duration)) / SR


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
    return np.fft.irfft(spec * mask, n)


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
    return signal * (1.0 - mix) + wet * mix


def pad(signal: np.ndarray, seconds: float) -> np.ndarray:
    n = int(SR * seconds)
    return np.concatenate([signal, np.zeros(n)])


def normalize(signal: np.ndarray, peak: float = 0.72) -> np.ndarray:
    signal = np.nan_to_num(signal)
    m = np.max(np.abs(signal))
    return signal if m < 1e-9 else signal / m * peak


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


def shape(signal: np.ndarray, series: str) -> np.ndarray:
    """Keep the harbor set warm and the starlight set open."""
    return lowpass(signal, 3600) if series == 'harbor' else signal


def soft_clip(signal: np.ndarray) -> np.ndarray:
    return np.tanh(signal * 1.1) * 0.95


# ---------------------------------------------------------------- harbor set

def harbor_move() -> np.ndarray:
    dur = 0.26
    n = int(SR * dur)
    body = sine(196.0, n) + 0.35 * sine(392.0, n) + 0.12 * sine(588.0, n, 0.4)
    body *= env_ad(n, 0.004, 0.085, 5.0)
    air = band_noise(dur, 400, 2400, -0.6, seed=11) * env_ad(n, 0.002, 0.03, 6.0) * 0.18
    return reverb(body + air, 0.30, 2600, 0.22, seed=11)


def harbor_game() -> np.ndarray:
    dur = 0.36
    n = int(SR * dur)
    pluck = glide(330.0, 296.0, n, 0.6) + 0.4 * glide(660.0, 592.0, n, 0.6)
    pluck *= env_ad(n, 0.005, 0.14, 4.0)
    rub = band_noise(dur, 300, 1800, -0.5, seed=13) * env_ad(n, 0.004, 0.06, 5.0) * 0.14
    return reverb(pluck + rub, 0.34, 2400, 0.25, seed=13)


def harbor_page() -> np.ndarray:
    dur = 0.95
    n = int(SR * dur)
    swell = band_noise(dur, 220, 1400, -0.7, seed=17) * env_ad(n, 0.22, 0.38, 2.6)
    bed = sine(98.0, n) * env_ad(n, 0.16, 0.30, 2.4) * 0.45
    bed += 0.2 * sine(147.0, n, 0.7) * env_ad(n, 0.20, 0.26, 2.6)
    return reverb(swell * 0.55 + bed, 0.55, 2200, 0.3, seed=17)


def harbor_confirm() -> np.ndarray:
    dur = 0.75
    n = int(SR * dur)
    bell = sine(330.0, n) + 0.45 * sine(495.0, n, 0.2) + 0.18 * sine(990.0, n, 0.5)
    bell *= env_ad(n, 0.006, 0.20, 3.4)
    shift = int(SR * 0.055)
    second = np.concatenate([np.zeros(shift), bell[: n - shift]]) * 0.55
    second = np.concatenate([second])  # second note sits a fifth above
    second_freq = sine(495.0, n) * env_ad(n, 0.006, 0.16, 3.6) * 0.35
    second_freq = np.concatenate([np.zeros(shift), second_freq[: n - shift]])
    return reverb(bell + second_freq, 0.55, 2600, 0.3, seed=19)


def harbor_back() -> np.ndarray:
    dur = 0.65
    n = int(SR * dur)
    bell = sine(495.0, n) + 0.4 * sine(371.0, n, 0.3) + 0.15 * sine(247.0, n, 0.6)
    bell *= env_ad(n, 0.006, 0.16, 3.8)
    shift = int(SR * 0.05)
    low = np.concatenate([np.zeros(shift), (sine(330.0, n) * env_ad(n, 0.008, 0.13, 4.0))[: n - shift]]) * 0.45
    return reverb(bell + low, 0.50, 2400, 0.3, seed=21)


def harbor_launch() -> np.ndarray:
    dur = 1.5
    n = int(SR * dur)
    bed = sine(65.0, n) * env_ad(n, 0.18, 0.8, 1.8) * 0.55
    bed += 0.3 * sine(98.0, n, 0.9) * env_ad(n, 0.24, 0.7, 1.6)
    rise = glide(165.0, 330.0, n, 1.4) * env_ad(n, 0.30, 0.55, 2.0) * 0.5
    rise += 0.25 * glide(330.0, 660.0, n, 1.4) * env_ad(n, 0.34, 0.45, 2.2)
    air = band_noise(dur, 300, 2200, -0.5, seed=23) * env_ad(n, 0.30, 0.5, 1.8) * 0.12
    return reverb(bed + rise + air, 0.9, 2200, 0.34, seed=23)


def harbor_success() -> np.ndarray:
    dur = 1.7
    n = int(SR * dur)
    chord = sum(w * sine(f, n, p) for f, w, p in
                [(262.0, 1.0, 0.0), (330.0, 0.7, 0.3), (392.0, 0.55, 0.6), (524.0, 0.3, 0.2)])
    chord *= env_ad(n, 0.045, 0.55, 2.2)
    glow = 0.25 * sine(130.5, n) * env_ad(n, 0.08, 0.5, 2.0)
    return reverb(chord + glow, 1.1, 2400, 0.36, seed=27)


def harbor_failure() -> np.ndarray:
    dur = 0.9
    n = int(SR * dur)
    body = sine(110.0, n) + 0.6 * sine(116.5, n, 0.5) + 0.2 * sine(220.0, n, 0.2)
    body = lowpass(body, 520) * env_ad(n, 0.02, 0.28, 3.0)
    thud = band_noise(dur, 60, 400, -0.8, seed=29) * env_ad(n, 0.008, 0.10, 4.0) * 0.2
    return reverb(body + thud, 0.55, 1200, 0.2, seed=29)


# ------------------------------------------------------------- starlight set

def starlight_move() -> np.ndarray:
    dur = 0.30
    n = int(SR * dur)
    body = sine(1318.5, n) + 0.25 * sine(2637.0, n, 0.5) + 0.1 * sine(3956.0, n, 0.2)
    body *= env_ad(n, 0.003, 0.05, 6.5)
    spark = band_noise(dur, 2000, 9000, 0.2, seed=31) * env_ad(n, 0.002, 0.02, 8.0) * 0.10
    return reverb(body + spark, 0.45, 7000, 0.24, seed=31)


def starlight_game() -> np.ndarray:
    dur = 0.45
    n = int(SR * dur)
    step1 = sine(987.8, n) * env_ad(n, 0.004, 0.07, 5.5)
    step2 = np.concatenate([np.zeros(int(SR * 0.055)), (sine(1479.98, n) * env_ad(n, 0.004, 0.09, 5.0))[: n - int(SR * 0.055)]]) * 0.8
    shimmer = 0.3 * sine(2959.96, n, 0.3) * env_ad(n, 0.006, 0.06, 5.0)
    return reverb(step1 + step2 + shimmer, 0.5, 8000, 0.3, seed=33)


def starlight_page() -> np.ndarray:
    dur = 1.25
    n = int(SR * dur)
    t = np.arange(n) / SR
    # three air bands crossfading upward for a rising, weightless sweep
    up1 = np.exp(-((t - 0.18) ** 2) / (2 * 0.16 ** 2))
    up2 = np.exp(-((t - 0.42) ** 2) / (2 * 0.20 ** 2))
    up3 = np.exp(-((t - 0.68) ** 2) / (2 * 0.24 ** 2))
    air = (band_noise(dur, 500, 3000, -0.3, seed=35) * up1 * 0.5
           + band_noise(dur, 1200, 6000, 0.1, seed=36) * up2 * 0.45
           + band_noise(dur, 3000, 12000, 0.3, seed=37) * up3 * 0.4)
    air *= 0.9
    tone = glide(523.0, 1046.0, n, 1.6) * env_ad(n, 0.14, 0.42, 2.0) * 0.22
    return reverb(air + tone, 0.9, 9000, 0.32, seed=35)


def starlight_confirm() -> np.ndarray:
    dur = 1.0
    n = int(SR * dur)
    bell = sine(1046.5, n) + 0.5 * sine(2093.0, n, 0.2) + 0.22 * sine(3139.5, n, 0.4) + 0.1 * sine(4186.0, n, 0.1)
    bell *= env_ad(n, 0.005, 0.22, 3.2)
    add = np.concatenate([np.zeros(int(SR * 0.06)), (sine(1567.98, n) * env_ad(n, 0.005, 0.18, 3.4))[: n - int(SR * 0.06)]]) * 0.4
    return reverb(bell + add, 0.85, 9500, 0.34, seed=39)


def starlight_back() -> np.ndarray:
    dur = 1.0
    n = int(SR * dur)
    bell = sine(1567.98, n) + 0.45 * sine(1046.5, n, 0.25) + 0.2 * sine(783.99, n, 0.5)
    bell *= env_ad(n, 0.005, 0.18, 3.4)
    tail = np.concatenate([np.zeros(int(SR * 0.055)), (sine(1046.5, n) * env_ad(n, 0.006, 0.2, 3.0))[: n - int(SR * 0.055)]]) * 0.45
    return reverb(bell + tail, 0.8, 8500, 0.32, seed=41)


def starlight_launch() -> np.ndarray:
    dur = 2.0
    n = int(SR * dur)
    notes = [(523.25, 0.00), (783.99, 0.16), (1046.5, 0.32)]
    arp = np.zeros(n)
    for freq, delay in notes:
        s = int(SR * delay)
        arp[s:] += (sine(freq, n - s) * env_ad(n - s, 0.010, 0.55, 2.2)) * 0.5
        arp[s:] += (sine(freq * 2, n - s, 0.3) * env_ad(n - s, 0.012, 0.40, 2.6)) * 0.18
    pad_tone = glide(261.63, 523.25, n, 1.5) * env_ad(n, 0.2, 0.9, 1.7) * 0.22
    air = band_noise(dur, 600, 6000, 0.1, seed=43) * env_ad(n, 0.24, 0.8, 1.6) * 0.14
    return reverb(arp + pad_tone + air, 1.4, 9000, 0.38, seed=43)


def starlight_success() -> np.ndarray:
    dur = 2.3
    n = int(SR * dur)
    out = np.zeros(n)
    for freq, delay, weight in [(880.0, 0.0, 0.5), (1318.5, 0.11, 0.42), (1760.0, 0.22, 0.34)]:
        s = int(SR * delay)
        seg = sine(freq, n - s) * env_ad(n - s, 0.008, 0.7, 2.0)
        seg += 0.3 * sine(freq * 2, n - s, 0.4) * env_ad(n - s, 0.010, 0.45, 2.4)
        out[s:] += seg * weight
    glow = band_noise(dur, 2000, 12000, 0.4, seed=47) * env_ad(n, 0.3, 0.9, 1.4) * 0.08
    return reverb(out + glow, 1.6, 10000, 0.4, seed=47)


def starlight_failure() -> np.ndarray:
    dur = 1.3
    n = int(SR * dur)
    body = sine(220.0, n) + 0.5 * sine(207.65, n, 0.4) + 0.2 * sine(440.0, n, 0.7)
    body *= env_ad(n, 0.04, 0.34, 2.6)
    body = lowpass(body, 1500)
    fall = glide(329.63, 220.0, n, 1.2) * env_ad(n, 0.010, 0.42, 2.4) * 0.22
    return reverb(body + fall, 0.9, 2200, 0.26, seed=49)


SOUNDS = {
    "harbor-move": harbor_move,
    "harbor-game": harbor_game,
    "harbor-page": harbor_page,
    "harbor-confirm": harbor_confirm,
    "harbor-back": harbor_back,
    "harbor-launch": harbor_launch,
    "harbor-success": harbor_success,
    "harbor-failure": harbor_failure,
    "starlight-move": starlight_move,
    "starlight-game": starlight_game,
    "starlight-page": starlight_page,
    "starlight-confirm": starlight_confirm,
    "starlight-back": starlight_back,
    "starlight-launch": starlight_launch,
    "starlight-success": starlight_success,
    "starlight-failure": starlight_failure,
}


def write_wav(path: str, signal: np.ndarray) -> None:
    pcm = np.clip(signal, -1.0, 1.0)
    pcm = (pcm * 32767.0).astype(np.int16)
    with wave.open(path, "wb") as f:
        f.setnchannels(1)
        f.setsampwidth(2)
        f.setframerate(SR)
        f.writeframes(pcm.tobytes())


def target_rms(duration: float) -> float:
    if duration < 0.5:
        return 0.11
    if duration < 1.2:
        return 0.095
    return 0.085


def main() -> None:
    os.makedirs(OUT_DIR, exist_ok=True)
    for name, build in SOUNDS.items():
        series = name.split('-')[0]
        audio = pad(soft_clip(build()), 0.02)
        audio = shape(audio, series)
        audio = normalize_loudness(audio, target_rms(len(audio) / SR))
        audio = soft_clip(audio * 1.05)
        path = os.path.join(OUT_DIR, f"{name}.wav")
        write_wav(path, audio)
        print(f"{name}.wav {len(audio) / SR:.2f}s")


if __name__ == "__main__":
    main()
