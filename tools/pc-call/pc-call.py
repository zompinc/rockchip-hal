"""A call without a phone: the PC plays a 1 kHz tone into the board's
earpiece stream and records its microphone, which makes the board record
a call. Afterwards, check a recording's right channel for breaks in the
tone.

  python pc-call.py play SECONDS
  python pc-call.py check FILE.WAV
"""
import sys
import wave

import numpy as np
import sounddevice as sd

RATE = 48_000
TONE = 1000.0


def device(name, inward):
    for i, d in enumerate(sd.query_devices()):
        api = sd.query_hostapis(d["hostapi"])["name"]
        channels = d["max_input_channels"] if inward else d["max_output_channels"]
        if name in d["name"] and "Call Recorder" in d["name"] and api == "Windows WASAPI" and channels:
            return i
    raise SystemExit(f"no WASAPI {name} (Call Recorder)")


def play(seconds):
    n = int(seconds * RATE)
    t = np.arange(n) / RATE
    tone = (0.3 * np.sin(2 * np.pi * TONE * t)).astype(np.float32)
    out, inn = device("Headphones", False), device("Microphone", True)
    heard = sd.playrec(tone, RATE, channels=1, device=(inn, out), blocking=True)
    print(f"played {seconds} s, recorded {len(heard)} samples")


def check(path):
    with wave.open(path) as w:
        assert w.getframerate() == RATE and w.getnchannels() == 2, "stereo 48 kHz"
        data = np.frombuffer(w.readframes(w.getnframes()), dtype="<i2").reshape(-1, 2)
    right = data[:, 1].astype(np.float64)
    loud = np.abs(right) > 1000
    if not loud.any():
        raise SystemExit("no tone in the right channel")
    first, last = np.argmax(loud), len(loud) - np.argmax(loud[::-1])
    # Trim the edges, where the tone starts and stops.
    x = right[first + RATE // 10 : last - RATE // 10]
    # A pure tone satisfies x[n] = 2 cos(w) x[n-1] - x[n-2]; a break does not.
    c = 2 * np.cos(2 * np.pi * TONE / RATE)
    residual = np.abs(x[2:] - c * x[1:-1] + x[:-2])
    amplitude = np.percentile(np.abs(x), 99)
    bad = np.flatnonzero(residual > 0.05 * amplitude)
    # One break shows as a few neighbouring samples: count clusters.
    breaks = [] if len(bad) == 0 else [bad[0]] + [b for a, b in zip(bad, bad[1:]) if b - a > 8]
    seconds = len(x) / RATE
    print(f"{path}: {seconds:.1f} s of tone, amplitude {amplitude:.0f}, {len(breaks)} breaks")
    for b in breaks[:40]:
        at = (first + RATE // 10 + b) / RATE
        print(f"  break at {at:7.3f} s")


if __name__ == "__main__":
    {"play": lambda: play(float(sys.argv[2])), "check": lambda: check(sys.argv[2])}[sys.argv[1]]()
