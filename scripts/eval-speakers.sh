#!/bin/bash
# The Souffleur's "Sprecher 1, 2, …" on a synthetic call: eval/speakers.tsv (speaker letter, tab,
# sentence) spoken by five PocketTTS voices (three men, two women; `dictate-ane tts-serve german`,
# the first use fetches the 450 MB pack), joined with pauses of 0.8–1.6 s into one recording,
# then `dictate souffleur speakers --truth`: one line per utterance, the time per embedding, and
# how often two voices got one number or one voice several. Twice: clean, and "as in a call"
# (per speaker a device: band limit to 300–3400 Hz or room echo, a level; per utterance Opus at
# 12–32 kbit/s through afconvert, ±5 dB and noise at 18–35 dB SNR). Needs a Mac, the
# speaker model (`dictate model download wespeaker-coreml`) and Python 3 (Command Line Tools).
#
#   scripts/eval-speakers.sh [--same-voice 0.6] [--new-voice 0.55] [--min-seconds 2.0]
#   DICTATE_SPEAKERS_VOICES="A=juergen B=vera C=michael D=lola E=paul"   other voices
#   DICTATE_SPEAKERS_DIR=/tmp/x                                        keep the recording there
set -euo pipefail
cd "$(dirname "$0")/.."

dictate=target/release/dictate
helper=ane/.build/release/dictate-ane
[ -x "$dictate" ] || cargo build --release
[ -x "$helper" ] || swift build -c release --package-path ane
dir=${DICTATE_SPEAKERS_DIR:-$(mktemp -d)}
mkdir -p "$dir"
voices=${DICTATE_SPEAKERS_VOICES:-"A=juergen B=vera C=michael D=lola E=paul"}

if [ ! -f "$dir/call.wav" ]; then
  echo "rendering eval/speakers.tsv into $dir ($voices)" >&2
  # shellcheck disable=SC2086
  python3 -I - "$helper" eval/speakers.tsv "$dir" $voices <<'PY'
import json, math, os, random, struct, subprocess, sys
helper, dialog, out, *pairs = sys.argv[1:]
voices = dict(p.split("=") for p in pairs)
tts = subprocess.Popen([helper, "tts-serve", "german"], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
ready = tts.stdout.readline().decode().strip()
if not ready.startswith("ready"):
    sys.exit("tts-serve: " + ready)

def read(path):
    """Mono 16-bit WAV (also afconvert's extensible header): samples in -1..1, rate."""
    raw = open(path, "rb").read()
    rate = struct.unpack("<I", raw[24:28])[0]
    at = raw.index(b"data")
    n = struct.unpack("<I", raw[at + 4:at + 8])[0] // 2
    return [x / 32768 for x in struct.unpack("<%dh" % n, raw[at + 8:at + 8 + 2 * n])], rate

def write(path, x, rate):
    data = struct.pack("<%dh" % len(x), *[int(max(-1, min(1, s)) * 32767) for s in x])
    fmt = struct.pack("<HHIIHH", 1, 1, rate, rate * 2, 2, 16)
    with open(path, "wb") as f:
        f.write(b"RIFF" + struct.pack("<I", 36 + len(data)) + b"WAVEfmt " + struct.pack("<I", 16) + fmt)
        f.write(b"data" + struct.pack("<I", len(data)) + data)

def lowpass(x, fc, rate):
    a, y, o = math.exp(-2 * math.pi * fc / rate), 0.0, []
    for s in x:
        y = (1 - a) * s + a * y
        o.append(y)
    return o

def as_in_a_call(x, rate, device):
    clip, coded = out + "/clip.wav", out + "/clip.caf"
    write(clip, x, rate)
    kbit = random.choice([12, 16, 20, 24, 32])
    subprocess.run(["afconvert", "-f", "caff", "-d", "opus", "-b", str(kbit * 1000), clip, coded], check=True)
    subprocess.run(["afconvert", "-f", "WAVE", "-d", "LEI16@%d" % rate, "-c", "1", coded, clip], check=True)
    os.remove(coded)
    y, _ = read(clip)
    if device["band"]:
        y = lowpass(lowpass([a - b for a, b in zip(y, lowpass(y, 300, rate))], 3400, rate), 3400, rate)
    if device["echo"]:
        z = list(y)
        for delay, g in [(0.023, 0.35), (0.041, 0.25), (0.067, 0.18), (0.11, 0.1)]:
            k = int(delay * rate)
            for j in range(k, len(y)):
                z[j] += g * y[j - k]
        y = z
    gain = 10 ** ((device["level"] + random.uniform(-5, 5)) / 20)
    rms = (sum(s * s for s in y) / max(len(y), 1)) ** 0.5 * gain
    noise = rms / 10 ** (random.uniform(18, 35) / 20)
    return [s * gain + random.gauss(0, noise) for s in y]

random.seed(3)
devices = {v: dict(band=random.random() < 0.5, echo=random.random() < 0.5, level=random.uniform(-8, 2))
           for v in sorted(voices.values())}
clean, call, t, truth = [], [], 0.0, []
for line in open(dialog, encoding="utf-8"):
    who, text = line.rstrip("\n").split("\t")
    tts.stdin.write(("speak %s %s\n" % (voices[who], json.dumps(text))).encode())
    tts.stdin.flush()
    head = tts.stdout.readline().decode().strip()
    if not head.startswith("ok "):
        sys.exit("tts-serve: " + head)
    with open(out + "/clip.wav", "wb") as f:
        f.write(tts.stdout.read(int(head[3:])))
    # PocketTTS: 24 kHz mono; kept at that rate (dictate resamples it as the Souffleur does).
    x, rate = read(out + "/clip.wav")
    y = as_in_a_call(x, rate, devices[voices[who]])
    truth.append("%.2f\t%.2f\t%s" % (t, t + len(x) / rate, voices[who]))
    gap = [0.0] * int(random.uniform(0.8, 1.6) * rate)
    clean += x + gap
    call += y[:len(x)] + [0.0] * (len(x) - len(y)) + gap
    t += (len(x) + len(gap)) / rate
os.remove(out + "/clip.wav")
write(out + "/call.wav", clean, rate)
write(out + "/call-codec.wav", call, rate)
open(out + "/call.truth.tsv", "w").write("\n".join(truth) + "\n")
print("%s: %.0f s, %d utterances; devices %s" % (out, t, len(truth), devices), file=sys.stderr)
PY
fi
for take in call call-codec; do
  echo "== $take" >&2
  "$dictate" souffleur speakers "$dir/$take.wav" --truth "$dir/call.truth.tsv" "$@"
done
