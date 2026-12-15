"""生成 VibeMotion 长版配乐：174 秒氛围铺底 + 低频脉冲 + 转场涌起。"""
import numpy as np
import wave

SR = 44100
DUR = 174.0
N = int(SR * DUR)
t = np.arange(N) / SR


def env(a, d, s, r, length):
    n = int(SR * length)
    e = np.ones(n)
    ai, di, ri = min(int(SR * a), n), min(int(SR * d), n), min(int(SR * r), n)
    di = min(di, n - ai)
    e[:ai] = np.linspace(0, 1, ai)
    e[ai:ai + di] = np.linspace(1, s, di)
    e[ai + di:n - ri] = s
    e[n - ri:] = np.linspace(s, 0, ri)
    return e


def pad(freqs, length, amp=0.18):
    n = int(SR * length)
    tt = np.arange(n) / SR
    out = np.zeros(n)
    for f in freqs:
        for det, w in ((0.0, 1.0), (0.6, 0.5), (-0.7, 0.5)):
            out += w * np.sin(2 * np.pi * (f + det) * tt)
    lfo = 0.85 + 0.15 * np.sin(2 * np.pi * 0.09 * tt + freqs[0])
    return out * lfo * env(2.2, 1.4, 0.9, 1.8, length) * amp / len(freqs)


def lowpass(x, cutoff=2400):
    spec = np.fft.rfft(x)
    freqs = np.fft.rfftfreq(len(x), 1 / SR)
    spec *= 1 / (1 + (freqs / cutoff) ** 2)
    return np.fft.irfft(spec, len(x))


def riser(length, amp=0.09, seed=0):
    rng = np.random.default_rng(seed)
    n = int(SR * length)
    tt = np.arange(n) / SR
    noise = rng.standard_normal(n)
    spec = np.fft.rfft(noise)
    freqs = np.fft.rfftfreq(n, 1 / SR)
    band = np.exp(-((freqs - 1500) / 1400) ** 2)
    nz = np.fft.irfft(spec * band, n)
    return nz / (np.abs(nz).max() + 1e-9) * (tt / length) ** 2.2 * amp


mix = np.zeros(N)
CH = [
    [110.00, 164.81, 220.00, 261.63, 329.63],
    [87.31, 130.81, 174.61, 220.00, 261.63],
    [130.81, 196.00, 261.63, 329.63, 392.00],
    [98.00, 146.83, 196.00, 246.94, 293.66],
]

# 16 秒一段循环，最后回到 A 小调收束
start = 0.0
i = 0
while start < DUR:
    length = min(16.4, DUR - start)
    seg = pad(CH[i % 4], length, amp=0.22 if i % 2 == 0 else 0.18)
    s = int(SR * start)
    e = min(s + len(seg), N)
    mix[s:e] += seg[: e - s]
    start += 16.0
    i += 1

# 低频脉冲（20–150s）
tt = 20.0
while tt < 150.0:
    n = int(SR * 0.55)
    k = np.arange(n) / SR
    thump = np.sin(2 * np.pi * 52 * k) * np.exp(-k * 9) * 0.15
    s = int(SR * tt)
    mix[s:s + n] += thump[: N - s]
    tt += 1.2

mix += np.sin(2 * np.pi * 1318.5 * t) * (0.5 + 0.5 * np.sin(2 * np.pi * 0.13 * t)) * 0.011

for i, at in enumerate([6, 20, 36, 58, 76, 92, 106, 122, 140, 158]):
    r = riser(0.45, amp=0.085, seed=i)
    s = int(SR * at)
    mix[s:s + len(r)] += r[: N - s]

mix = lowpass(mix, 2600)

fade_in, fade_out = int(SR * 1.0), int(SR * 3.0)
mix[:fade_in] *= np.linspace(0, 1, fade_in)
mix[-fade_out:] *= np.linspace(1, 0, fade_out)

left = mix.copy()
right = np.roll(mix, int(SR * 0.011)) * 0.96
peak = max(np.abs(left).max(), np.abs(right).max())
left, right = left / peak * 0.82, right / peak * 0.82
pcm = (np.stack([left, right], axis=1) * 32767).astype('<i2')

with wave.open('vibemotion/music-long.wav', 'wb') as f:
    f.setnchannels(2)
    f.setsampwidth(2)
    f.setframerate(SR)
    f.writeframes(pcm.tobytes())
print('music-long.wav', f'{len(pcm)/SR:.1f}s')
