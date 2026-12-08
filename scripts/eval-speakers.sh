#!/bin/bash
# The Souffleur's "Sprecher 1, 2, …" on a synthetic call: eval/speakers.tsv (speaker letter, tab,
# sentence) spoken by five PocketTTS voices (three men, two women; `dictate-ane tts-serve german`,
# the first use fetches the 450 MB pack), joined with pauses of 0.8–1.6 s into one recording,
# then `dictate souffleur speakers --truth`: one line per utterance, the time per embedding, and
# how often two voices got one number or one voice several. Needs a Mac, the
# speaker model (`dictate model download wespeaker-coreml`) and Python 3 (Command Line Tools).
#
#   scripts/eval-speakers.sh [--same-voice 0.55] [--min-seconds 2.0]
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
import json, os, random, subprocess, sys, wave
helper, dialog, out, *pairs = sys.argv[1:]
voices = dict(p.split("=") for p in pairs)
tts = subprocess.Popen([helper, "tts-serve", "german"], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
ready = tts.stdout.readline().decode().strip()
if not ready.startswith("ready"):
    sys.exit("tts-serve: " + ready)
random.seed(3)
pcm, t, truth = [], 0.0, []
for line in open(dialog, encoding="utf-8"):
    who, text = line.rstrip("\n").split("\t")
    tts.stdin.write(("speak %s %s\n" % (voices[who], json.dumps(text))).encode())
    tts.stdin.flush()
    head = tts.stdout.readline().decode().strip()
    if not head.startswith("ok "):
        sys.exit("tts-serve: " + head)
    data = tts.stdout.read(int(head[3:]))
    with open(out + "/clip.wav", "wb") as f:
        f.write(data)
    # PocketTTS: 24 kHz mono 16-bit; kept at that rate (dictate resamples it as the Souffleur does).
    w = wave.open(out + "/clip.wav")
    rate, n = w.getframerate(), w.getnframes()
    pcm.append(w.readframes(n))
    truth.append("%.2f\t%.2f\t%s" % (t, t + n / rate, voices[who]))
    t += n / rate
    gap = int(random.uniform(0.8, 1.6) * rate)
    pcm.append(b"\0\0" * gap)
    t += gap / rate
o = wave.open(out + "/call.wav", "wb")
o.setnchannels(1); o.setsampwidth(2); o.setframerate(rate)
o.writeframes(b"".join(pcm))
o.close()
os.remove(out + "/clip.wav")
open(out + "/call.truth.tsv", "w").write("\n".join(truth) + "\n")
print("%s/call.wav: %.0f s, %d utterances" % (out, t, len(truth)), file=sys.stderr)
PY
fi
"$dictate" souffleur speakers "$dir/call.wav" --truth "$dir/call.truth.tsv" "$@"
