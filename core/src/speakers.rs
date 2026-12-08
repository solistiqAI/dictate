//! Telling the people on the computer's sound apart for the Souffleur: "Sprecher 1", "Sprecher 2",
//! … instead of one "Andere". Online, one utterance at a time, as they come: each gets a speaker
//! embedding (a vector that is close for the same voice; on a Mac WeSpeaker ResNet34 in Core ML,
//! run by the Swift helper, `src/platform/macos/speakers.rs`), and [`Speakers`] puts it with the
//! closest voice heard so far or opens a new one. A number, once given, stays with its voice for
//! the whole meeting: nothing is renumbered or merged afterwards.
//!
//! The model ([`MODEL`]) is a small download of its own (`dictate model download wespeaker-coreml`,
//! 7 MB); without it the lines stay "Andere".

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

/// The speaker embedding model's name in `dictate model download` / `model list`.
pub const MODEL: &str = "wespeaker-coreml";

/// FluidAudio's Core ML build of WeSpeaker's VoxCeleb ResNet34-LM (via pyannote; 8-bit palettized
/// weights), CC-BY-4.0, pinned to a revision of the repository (`NOTICE.md`).
const URL: &str = "https://huggingface.co/FluidInference/speaker-diarization-coreml/resolve/7eab74f3463c736418d0eb10296261ae581146c9";
pub const BUNDLE: &str = "wespeaker_v2.mlmodelc";
const FILES: &[&str] = &[
    "coremldata.bin",
    "metadata.json",
    "model.mil",
    "analytics/coremldata.bin",
    // The weights last: the bundle counts as installed once they are there.
    "weights/weight.bin",
];

/// `models/wespeaker-coreml/wespeaker_v2.mlmodelc`.
pub fn bundle() -> PathBuf {
    crate::asr::model_dir(MODEL).join(BUNDLE)
}

pub fn installed(bundle: &Path) -> bool {
    FILES.iter().all(|f| bundle.join(f).exists())
}

/// Fetches the Core ML bundle (curl, like the speech models). Core ML runs on Macs only.
pub fn download() -> Result<PathBuf> {
    if !cfg!(target_os = "macos") {
        bail!("{MODEL} is a Core ML model, which only Macs run");
    }
    let bundle = bundle();
    for file in FILES {
        let target = bundle.join(file);
        if target.exists() {
            continue;
        }
        std::fs::create_dir_all(target.parent().unwrap())?;
        eprintln!("downloading {MODEL}/{BUNDLE}/{file}");
        crate::asr::fetch(&format!("{URL}/{BUNDLE}/{file}"), &target)?;
    }
    Ok(bundle)
}

/// How alike two voices must sound (cosine of the embedding and a voice's mean) to be the same
/// person; below it a new voice opens. Measured on synthetic voices (`docs/speakers.md`): 0.5
/// merged two women's voices, 0.65 began to split one voice in two.
pub const SAME_VOICE: f32 = 0.55;
/// Utterances with less speech than this ("Ja.", "Genau.") give poor embeddings: they never open
/// a voice nor move one's mean. They go to the closest voice when it is at least [`SHORT_VOICE`]
/// alike, else they stay without a number ("Andere").
pub const MIN_SECONDS: f32 = 2.0;
/// Measured: short utterances put with the wrong voice were below 0.18, right ones mostly above.
pub const SHORT_VOICE: f32 = 0.25;

/// One voice: the sum of its (unit length) embeddings, so its mean direction.
#[derive(Clone, Debug)]
struct Voice {
    sum: Vec<f32>,
    utterances: usize,
}

/// The voices of one meeting, numbered from 1 in the order they first spoke.
#[derive(Clone, Debug)]
pub struct Speakers {
    voices: Vec<Voice>,
    pub same_voice: f32,
    pub min_seconds: f32,
    pub short_voice: f32,
}

/// Where an utterance went.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Assigned {
    /// 1, 2, …
    pub speaker: usize,
    /// Cosine to that voice's mean before this utterance joined it (1.0 for a new voice).
    pub similarity: f32,
    pub new: bool,
}

impl Default for Speakers {
    fn default() -> Self {
        Speakers {
            voices: Vec::new(),
            same_voice: SAME_VOICE,
            min_seconds: MIN_SECONDS,
            short_voice: SHORT_VOICE,
        }
    }
}

impl Speakers {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn count(&self) -> usize {
        self.voices.len()
    }

    /// Picks the speaker of one utterance: `embedding` from the model, `speech_seconds` how much
    /// of it was speech. `None` for an embedding that is empty, zero or not finite, and for a
    /// short utterance that sounds like no one heard so far.
    pub fn assign(&mut self, embedding: &[f32], speech_seconds: f32) -> Option<Assigned> {
        let unit = unit(embedding)?;
        let best = self
            .voices
            .iter()
            .enumerate()
            .filter(|(_, v)| v.sum.len() == unit.len())
            .map(|(i, v)| (i, cosine(&unit, &v.sum)))
            .max_by(|a, b| a.1.total_cmp(&b.1));
        if speech_seconds < self.min_seconds {
            return best
                .filter(|(_, similarity)| *similarity >= self.short_voice)
                .map(|(i, similarity)| Assigned {
                    speaker: i + 1,
                    similarity,
                    new: false,
                });
        }
        match best {
            Some((i, similarity)) if similarity >= self.same_voice => {
                let voice = &mut self.voices[i];
                voice.sum.iter_mut().zip(&unit).for_each(|(s, u)| *s += u);
                voice.utterances += 1;
                Some(Assigned {
                    speaker: i + 1,
                    similarity,
                    new: false,
                })
            }
            _ => {
                self.voices.push(Voice {
                    sum: unit,
                    utterances: 1,
                });
                Some(Assigned {
                    speaker: self.voices.len(),
                    similarity: 1.0,
                    new: true,
                })
            }
        }
    }

    /// How many utterances shaped each voice (1-based order).
    pub fn utterances(&self) -> Vec<usize> {
        self.voices.iter().map(|v| v.utterances).collect()
    }
}

fn unit(v: &[f32]) -> Option<Vec<f32>> {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    (!v.is_empty() && norm.is_finite() && norm > 1e-6).then(|| v.iter().map(|x| x / norm).collect())
}

/// Cosine of two vectors of the same length (0 when one is zero).
pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let na = a.iter().map(|x| x * x).sum::<f32>().sqrt();
    let nb = b.iter().map(|x| x * x).sum::<f32>().sqrt();
    if na == 0.0 || nb == 0.0 {
        0.0
    } else {
        dot / (na * nb)
    }
}

// ---------------------------------------------------------------------------------------------
// Scoring against known speakers (`dictate souffleur speakers <wav> --truth <tsv>`)

/// How a labelling compares with who really spoke, per utterance.
#[derive(Debug, PartialEq)]
pub struct Score {
    pub utterances: usize,
    pub speakers: usize,
    pub labels: usize,
    /// Utterances whose label belongs mostly to someone else (two people under one number).
    pub merged: usize,
    /// Extra numbers: labels beyond one per real speaker (one person under several numbers).
    pub split: usize,
}

/// `pairs` = (real speaker, label) per utterance. Each label belongs to the speaker most of its
/// utterances are from; the others are "merged". Each speaker counts its labels beyond the first
/// as "split".
pub fn score(pairs: &[(String, usize)]) -> Score {
    use std::collections::{BTreeMap, BTreeSet};
    let mut by_label: BTreeMap<usize, BTreeMap<&str, usize>> = BTreeMap::new();
    for (who, label) in pairs {
        *by_label
            .entry(*label)
            .or_default()
            .entry(who.as_str())
            .or_default() += 1;
    }
    let mut merged = 0;
    let mut owners: BTreeMap<&str, usize> = BTreeMap::new();
    for counts in by_label.values() {
        let (owner, most) = counts
            .iter()
            .max_by_key(|(_, n)| **n)
            .map(|(w, n)| (*w, *n))
            .unwrap();
        merged += counts.values().sum::<usize>() - most;
        *owners.entry(owner).or_default() += 1;
    }
    let speakers: BTreeSet<&str> = pairs.iter().map(|(w, _)| w.as_str()).collect();
    Score {
        utterances: pairs.len(),
        speakers: speakers.len(),
        labels: by_label.len(),
        merged,
        split: owners.values().map(|n| n - 1).sum(),
    }
}

/// A truth file: `start<TAB>end<TAB>speaker` per line (seconds into the recording); `#` comments.
pub fn parse_truth(text: &str) -> Vec<(f64, f64, String)> {
    text.lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            let mut parts = l.split('\t');
            let start = parts.next()?.trim().parse().ok()?;
            let end = parts.next()?.trim().parse().ok()?;
            let who = parts.next()?.trim().to_string();
            Some((start, end, who))
        })
        .collect()
}

/// Who spoke most of `start..end` according to the truth, if anyone did.
pub fn who_spoke(truth: &[(f64, f64, String)], start: f64, end: f64) -> Option<&str> {
    truth
        .iter()
        .map(|(s, e, w)| (e.min(end) - s.max(start), w))
        .filter(|(overlap, _)| *overlap > 0.0)
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, w)| w.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A voice: a direction, plus a little of another one per utterance (`wobble`).
    fn voice(axis: usize, wobble: usize, amount: f32) -> Vec<f32> {
        let mut v = vec![0.0; 8];
        v[axis] = 1.0;
        v[wobble] += amount;
        v
    }

    #[test]
    fn the_same_voice_keeps_its_number_others_get_the_next() {
        fn s_assign(s: &mut Speakers, e: &[f32], secs: f32) -> usize {
            s.assign(e, secs).unwrap().speaker
        }
        let mut s = Speakers::new();
        assert_eq!(s_assign(&mut s, &voice(0, 4, 0.3), 3.0), 1);
        assert_eq!(s_assign(&mut s, &voice(1, 5, 0.3), 3.0), 2);
        assert_eq!(s_assign(&mut s, &voice(0, 6, 0.4), 3.0), 1);
        assert_eq!(s_assign(&mut s, &voice(2, 7, 0.2), 3.0), 3);
        assert_eq!(s_assign(&mut s, &voice(1, 4, 0.5), 3.0), 2);
        assert_eq!(s.count(), 3);
        assert_eq!(s.utterances(), vec![2, 2, 1]);
    }

    #[test]
    fn a_short_utterance_never_opens_a_voice_nor_moves_one() {
        let mut s = Speakers::new();
        assert!(s.assign(&voice(0, 1, 0.1), 3.0).unwrap().new);
        // "Ja." from someone new: too short to tell, and like no one heard so far.
        assert_eq!(s.assign(&voice(3, 1, 0.1), 0.6), None);
        // A short one somewhat like a known voice (cos 0.3) goes to it, without moving it.
        let short = s
            .assign(&[0.3, 0.0, 0.0, 0.954, 0.0, 0.0, 0.0, 0.0], 0.6)
            .unwrap();
        assert_eq!((short.speaker, short.new), (1, false));
        assert_eq!(s.utterances(), vec![1]);
        // Said at length, the new voice gets its own number.
        assert_eq!(s.assign(&voice(3, 1, 0.1), 2.5).unwrap().speaker, 2);
    }

    #[test]
    fn a_short_first_utterance_gets_no_number() {
        let mut s = Speakers::new();
        assert_eq!(s.assign(&voice(0, 1, 0.1), 0.4), None);
        assert_eq!(s.assign(&voice(0, 1, 0.1), 2.0).unwrap().speaker, 1);
    }

    #[test]
    fn broken_embeddings_get_no_speaker() {
        let mut s = Speakers::new();
        assert_eq!(s.assign(&[], 3.0), None);
        assert_eq!(s.assign(&[0.0; 8], 3.0), None);
        assert_eq!(s.assign(&[f32::NAN; 8], 3.0), None);
        assert_eq!(s.count(), 0);
    }

    #[test]
    fn the_threshold_decides_between_same_and_new() {
        let mut s = Speakers::new();
        s.assign(&[1.0, 0.0], 3.0);
        // cos = 0.6: the same voice; cos = 0.3: another.
        assert_eq!(s.assign(&[0.6, 0.8], 3.0).unwrap().speaker, 1);
        let mut s = Speakers::new();
        s.assign(&[1.0, 0.0], 3.0);
        let other = s.assign(&[0.3, 0.954], 3.0).unwrap();
        assert_eq!((other.speaker, other.new), (2, true));
    }

    #[test]
    fn scoring_counts_merges_and_splits() {
        let pairs: Vec<(String, usize)> = [
            ("anna", 1),
            ("ben", 2),
            ("anna", 1),
            ("cleo", 2), // cleo under ben's number: merged
            ("ben", 2),
            ("anna", 3), // anna under a second number: split
            ("anna", 3),
        ]
        .iter()
        .map(|(w, l)| (w.to_string(), *l))
        .collect();
        assert_eq!(
            score(&pairs),
            Score {
                utterances: 7,
                speakers: 3,
                labels: 3,
                merged: 1,
                split: 1
            }
        );
    }

    #[test]
    fn truth_by_overlap() {
        let truth = parse_truth("# start end who\n0.0\t2.5\tanna\n2.8\t6.0\tben\n\nbad line\n");
        assert_eq!(truth.len(), 2);
        assert_eq!(who_spoke(&truth, 0.2, 2.9), Some("anna"));
        assert_eq!(who_spoke(&truth, 2.0, 5.0), Some("ben"));
        assert_eq!(who_spoke(&truth, 7.0, 8.0), None);
    }

    #[test]
    fn the_model_lives_in_the_models_folder() {
        assert!(bundle().ends_with("models/wespeaker-coreml/wespeaker_v2.mlmodelc"));
        assert_eq!(FILES.last(), Some(&"weights/weight.bin"));
    }
}
