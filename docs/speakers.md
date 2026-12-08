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
  is at least `SAME_VOICE` (0.6), and moves that voice's mean.
- **A new number takes two utterances.** An utterance like no voice so far stays "Andere" and is
  kept as a candidate (the last six). When another one like it comes (cosine at least `NEW_VOICE`,
  0.55), the two open the next number together. One odd utterance (a codec glitch, a laugh,
  someone far from their microphone) thus never becomes a speaker of its own. The aim is not to
  over-split: one person under several numbers misleads the agent more than an occasional line
  under a similar voice's number, and meeting tools that split freely end up with twice as many
  speakers as people. The price: each speaker's first longer line stays "Andere", the first speaker
  of the meeting's too.
- A number never changes once given: nothing is merged or renumbered afterwards, so "Sprecher 2"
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

- `dictate souffleur speakers x.wav [--truth t.tsv] [--same-voice 0.6] [--new-voice 0.55]
  [--min-seconds 2.0]`:
  the recording cut as the Souffleur cuts the Mac's sound, each utterance labelled, without
  transcription or agent. It prints one line per utterance with the similarity and the time the
  embedding took, the helper's memory, and with `--truth` (`start<TAB>end<TAB>name` per line)
  how many utterances went under another speaker's number ("merged") and how many extra numbers
  a speaker got ("split").
- `scripts/eval-speakers.sh`: renders `eval/speakers.tsv` (an invented sales call, 54 turns, five
  speakers) with five PocketTTS voices (three men, two women; the first use fetches the 450 MB
  voice pack) and runs the above with the truth, once clean and once "as in a call": per speaker
  a device (band limit to 300–3400 Hz or room echo, a level), per utterance Opus at 12–32 kbit/s
  (afconvert), ±5 dB and noise at 18–35 dB SNR.
- `dictate souffleur x.wav`: the whole Souffleur on a recording (transcription, agent); the lines
  and the transcript show "Sprecher N".
- The panel: `npm run dev` in `ui/`, `?view=panel&mock=meeting`.

## Measured (MacBook Pro M5, 32 GB, 2026-12-08)

Synthetic voices only: PocketTTS (neural voices cloned from recordings), German, with pauses
between speakers. "Codec" is the "as in a call" treatment of `eval-speakers.sh` (Opus, band
limit or echo, level, noise). Real calls (crosstalk, a speakerphone, background talk) will do
worse. The thresholds were picked on these recordings, so they are tuned to them.

| Recording | Speakers | Numbers | Lines under another's number | Extra numbers (split) | "Andere" |
|---|---|---|---|---|---|
| 4 voices, clean | 4 | 4 | 0 of 18 | 0 | 6 of 24 |
| 5 voices, clean, 3 renders of `eval/speakers.tsv` | 5 | 5, 5, 5 | 3 of 44, 2 of 44, 1 of 40 | 0 | 13, 11, 16 of ~55 |
| 4 voices, codec | 4 | 3 | 4 of 16 | 0 | 7 of 23 |
| 5 voices, codec, 2 renders | 5 | 4, 4 | 7 of 42, 4 of 34 | 0 | 11, 20 of ~54 |

In total: **no speaker split over two numbers** on any of the seven recordings, never more
numbers than people. 21 of 238 numbered lines (9 %) went under another speaker's number: 4 %
clean, 16 % with the codec, where two similar voices (two men, or two women) end up as one number.
A quarter of the lines stay "Andere": short replies, and each speaker's first longer line.

What the two-utterance rule bought: without it (a new number for every utterance below 0.55)
the codec recordings got one extra number each (a speaker split in two), and at 0.6 three to
four. Lower thresholds merge more and never split; higher ones split. A meeting tool that splits
freely is the opposite trade: one we compared labelled a call of four or five people with ten
speakers.

Cost per utterance: the embedding takes a median of 20 ms on an idle Mac, 50–55 ms while the
machine was busy (a build running), at most about 110 ms, on whatever Core ML picks (CPU, GPU and
Neural Engine measured about the same). Once loaded the helper stays at about 90–105 MB resident,
flat over 400 requests. Loading takes 0.2–0.8 s, about 5 s the first time while Core ML
compiles. The whole Souffleur replay (`dictate souffleur`, 4 voices, before the two-utterance
rule) labelled all 22 long lines right.
