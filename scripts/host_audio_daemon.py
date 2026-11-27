#!/usr/bin/env python3
"""
Host Real-Time Audio Synthesizer & Voice Siren Bridge for CrowPanel 1.28" ESP32-S3
==================================================================================
Because the Elecrow CrowPanel 1.28" ESP32-S3 Rotary PCB (V1.0 schematic) does not have
a physical piezo buzzer soldered on the PCB, this companion daemon listens to the
ESP32-S3 USB-Serial stream and synthesizes:
  1. Distinct Forward (CW) and Backward (CCW) Rotary Knob mechanical click sounds
  2. Urgent 15m/1h Crash Sirens, Bull Arpeggios, and macOS TTS Voice Announcements
"""

import atexit
import math
import os
import shutil
import struct
import subprocess
import sys
import tempfile
import time

PORT = sys.argv[1] if len(sys.argv) > 1 else "/dev/cu.usbmodem21101"
SAMPLE_RATE = 22050
TMP_DIR = tempfile.mkdtemp(prefix="esp32_synth_")
atexit.register(lambda: shutil.rmtree(TMP_DIR, ignore_errors=True))


def generate_wav(filename: str, tones: list[tuple[float, float, float]]) -> str:
    """Generates a 16-bit mono WAV file from a list of (freq_hz, duration_sec, volume)."""
    path = os.path.join(TMP_DIR, filename)
    samples = bytearray()
    for freq, dur, vol in tones:
        n_samples = int(SAMPLE_RATE * dur)
        for i in range(n_samples):
            t = i / SAMPLE_RATE
            env = min(1.0, i / 60.0, (n_samples - i) / 120.0)
            if freq <= 0:
                val = 0
            else:
                wave = 0.75 * math.sin(2.0 * math.pi * freq * t) + 0.25 * math.sin(
                    4.0 * math.pi * freq * t
                )
                val = int(32767.0 * vol * env * wave)
            samples.extend(struct.pack("<h", max(-32768, min(32767, val))))

    data_size = len(samples)
    with open(path, "wb") as f:
        f.write(b"RIFF")
        f.write(struct.pack("<I", 36 + data_size))
        f.write(b"WAVEfmt ")
        f.write(struct.pack("<IHHIIHH", 16, 1, 1, SAMPLE_RATE, SAMPLE_RATE * 2, 2, 16))
        f.write(b"data")
        f.write(struct.pack("<I", data_size))
        f.write(samples)
    return path


def handle_serial_line(line: str, sounds: dict[str, str]) -> None:
    if "@SFX|CW" in line:
        subprocess.Popen(["afplay", sounds["cw"]])
    elif "@SFX|CCW" in line:
        subprocess.Popen(["afplay", sounds["ccw"]])
    elif "@SFX|CONFIRM" in line:
        subprocess.Popen(["afplay", sounds["confirm"]])
    elif "@SFX|BACK" in line:
        subprocess.Popen(["afplay", sounds["back"]])
    elif "@ANOMALY_AUDIO|" in line:
        payload = line.split("@ANOMALY_AUDIO|", 1)[1]
        parts = payload.split("|")
        kind = parts[0] if len(parts) > 0 else "ALERT"
        sym = parts[1] if len(parts) > 1 else ""
        delta = parts[3] if len(parts) > 3 else ""
        siren = sounds["crash"] if "CRASH" in kind else sounds["bull"]
        subprocess.Popen(["afplay", siren])
        if sym:
            subprocess.Popen(["say", f"Alert! {kind} on {sym}, {delta}"])


def main() -> None:
    sounds = {
        "cw": generate_wav("tick_cw.wav", [(1800, 0.012, 0.45), (2750, 0.016, 0.55)]),
        "ccw": generate_wav("tick_ccw.wav", [(1900, 0.012, 0.45), (1150, 0.018, 0.55)]),
        "confirm": generate_wav("confirm.wav", [(1046, 0.045, 0.5), (1568, 0.070, 0.55)]),
        "back": generate_wav("back.wav", [(1568, 0.045, 0.5), (1046, 0.070, 0.55)]),
        "crash": generate_wav(
            "crash_siren.wav",
            [
                (1420, 0.11, 0.8),
                (680, 0.13, 0.8),
                (1420, 0.11, 0.8),
                (680, 0.13, 0.8),
                (1420, 0.11, 0.8),
                (680, 0.15, 0.8),
            ],
        ),
        "bull": generate_wav(
            "bull_arp.wav",
            [
                (880, 0.075, 0.7),
                (1108, 0.075, 0.7),
                (1318, 0.085, 0.75),
                (1760, 0.18, 0.8),
            ],
        ),
    }

    print(f"ESP32-S3 Live Audio Synthesizer listening on {PORT}")
    while True:
        fd = None
        try:
            fd = os.open(PORT, os.O_RDONLY | os.O_NOCTTY | os.O_NONBLOCK)
            buf = ""
            while True:
                try:
                    chunk = os.read(fd, 4096)
                    if not chunk:
                        time.sleep(0.01)
                        continue
                    buf += chunk.decode("utf-8", errors="replace")
                    while "\n" in buf:
                        line, buf = buf.split("\n", 1)
                        handle_serial_line(line.strip(), sounds)
                except BlockingIOError:
                    time.sleep(0.008)
        except Exception:
            time.sleep(1.0)
        finally:
            if fd is not None:
                try:
                    os.close(fd)
                except OSError:
                    pass


if __name__ == "__main__":
    main()
