# Souffleur: telling the speakers apart

The Souffleur hears two sources: the microphone ("Ich") and what the Mac plays (the call). The
second one used to be one "Andere". With the speaker model installed, the people on the Mac's sound
are told apart by voice and labelled **"Sprecher 1", "Sprecher 2", …** in the order they first
speak, in the panel, the saved transcript and the lines the agent gets. There are no names: who
"Sprecher 2" is, the agent works out from what is said (the prompt tells it so).

```
dictate model download wespeaker-coreml     # 7 MB, into the models folder
dictate model list                          # wespeaker-coreml  installed
```

Without the model the lines stay "Andere", as before. Only on a Mac: the model is Core ML, run by
the Swift helper. On Windows and Linux the module is a stand-in and the lines stay "Andere".

## How

- **Per utterance, online.** The Souffleur already cuts the Mac's sound into utterances at pauses
  (`Segmenter`, 0.7 s of quiet). Each final utterance gets one speaker embedding: a 256-number
  vector that is close for the same voice. The model is WeSpeaker's VoxCeleb ResNet34-LM in
  FluidAudio's Core ML build (`wespeaker_v2.mlmodelc`, 8-bit palettized, 7 MB, CC-BY-4.0, see
  `NOTICE.md`). FluidAudio's own `EmbeddingExtractor` runs it in the Swift helper
  (`dictate-ane speakers-serve <bundle>`, a process of its own, `src/platform/macos/speakers.rs`).
  The model sees 10 s windows: a longer utterance is embedded window by window and the results
  averaged, a shorter one is repeated to fill the window (FluidAudio's padding).
- **Clustering in the core** (`core/src/speakers.rs`, platform-free, unit tested). Each voice keeps
  the mean direction of its embeddings. A new utterance goes to the closest voice when the cosine
  is at least `SAME_VOICE` (0.55), and moves that voice's mean. Otherwise it opens the next number.
  A number never changes once given: nothing is merged or renumbered afterwards, so "Sprecher 2"
  in minute 3 is "Sprecher 2" in minute 50. After "Fortsetzen" the voices go on as well
  (`Resume::speakers`).
- **Short utterances** ("Ja.", "Genau.", under `MIN_SECONDS` = 2 s of speech) give poor
  embeddings. They never open a voice or move one. They go to the closest voice when it is at
  least `SHORT_VOICE` (0.25) alike, else they stay "Andere" (not assigned) rather than get a wrong
  number.
- **Live lines** are shown without a number while they are spoken. The number comes with the final
  line (the embedding needs the whole utterance; about 50 ms after the transcription). The panel
  keeps the label of the line before for a live line of the others, so it does not flicker.
- One utterance gets one label. When two people talk without a 0.7 s pause between them, the line
  goes to whoever sounds closer overall.

## Trying it

- `dictate souffleur speakers x.wav [--truth t.tsv] [--same-voice 0.55] [--min-seconds 2.0]`:
  the recording cut as the Souffleur cuts the Mac's sound, each utterance labelled, without
  transcription or agent. It prints one line per utterance with the similarity and the time the
  embedding took, the helper's memory, and with `--truth` (`start<TAB>end<TAB>name` per line)
  how many utterances went under another speaker's number ("merged") and how many extra numbers
  a speaker got ("split").
- `scripts/eval-speakers.sh`: renders `eval/speakers.tsv` (an invented sales call, 54 turns, five
  speakers) with five PocketTTS voices (three men, two women; the first use fetches the 450 MB
  voice pack) and runs the above with the truth.
- `dictate souffleur x.wav`: the whole Souffleur on a recording (transcription, agent); the lines
  and the transcript show "Sprecher N".
- The panel: `npm run dev` in `ui/`, `?view=panel&mock=meeting`.

## Measured (MacBook Pro M5, 32 GB, 2026-12-08)

Synthetic voices only: PocketTTS (neural voices cloned from recordings), German, clean audio,
pauses between speakers. Real calls (codecs, crosstalk, one person on a speakerphone) will do
worse. The thresholds were picked on these two recordings, so they are tuned to them.

| Recording | Utterances | Numbers / speakers | Under another's number | Extra numbers | "Andere" (too short) |
|---|---|---|---|---|---|
| 4 voices (2 women, 2 men), 106 s | 24 | 4 / 4 | 0 of 22 | 0 | 2 |
| 5 voices (2 women, 3 men), 235 s, `eval/speakers.tsv` | 57 | 5 / 5 | 1 of 49 | 0 | 8 |
| the same, rendered again by `eval-speakers.sh` (PocketTTS varies per run), 227 s | 55 | 5 / 5 | 0 of 51 | 0 | 4 |

How the threshold moves it (merged / extra numbers on the two recordings): 0.5: 0/0 and 12/0 (the
two women became one); 0.55–0.6: 0/0 and 1/0; 0.65: 0/0 and 0/1; 0.7: 0/3 and 1/5.

Cost per utterance: the embedding takes a median of 50–55 ms, at most about 100 ms, on the Mac's
CPU/GPU/Neural Engine as Core ML picks (about the same on each). Once loaded the helper stays at
about 90–105 MB resident, flat over 400 requests. Loading takes 0.2–0.8 s, or about 5 s the first
time while Core ML compiles. The whole Souffleur replay (`dictate souffleur`, 4 voices) labelled
all 22 long lines right.
