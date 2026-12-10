//! Souffleur: Dictate listens along in a meeting and an agent looks things up while people talk.
//!
//! Two sources: the microphone ("Ich", its own choice, `meeting_microphone`) and what the Mac plays
//! ("Andere", the people in a call: `dictate-ane system-audio`, a Core Audio tap). The people on the
//! Mac's sound are told apart by voice when the speaker model is installed (`dictate model download
//! wespeaker-coreml`): "Sprecher 1", "Sprecher 2", … in the order they first speak, one embedding
//! per utterance, clustered online (`core/src/speakers.rs`; a new number takes two utterances
//! alike, so one odd line never becomes a speaker). Each source is
//! cut into utterances at pauses ([`Segmenter`]); every utterance is transcribed by our own speech
//! model instance (the dictation one stays free), shown live while it is spoken and final after
//! the pause. Final lines go, batched, to one long-running Claude Code session
//! (`claude -p --input-format stream-json`, prompt `meeting-prompt.txt`), which answers with short
//! cards ("## title" + a few lines) or "-" when there is nothing worth showing. The transcript and
//! the cards are saved as Markdown in `meetings/` (never the audio).

use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::{Value, json};

use crate::asr::{self, Asr};
use crate::audio::{Clip, MODEL_RATE, Recorder, resample};
use crate::brief::{self, BriefSlot};
use crate::config::Config;
use crate::platform::speakers::Embedder;
use crate::protocol::{MeetingBrief, MeetingCard, MeetingLine, MeetingStatus};
use crate::replace::Corrector;
use crate::speakers::Speakers;

mod live;
mod local;
pub(crate) use live::bare_args;

const PROMPT: &str = include_str!("meeting-prompt.txt");
/// After the meeting: "Das Wichtigste" once more, over the whole transcript.
const FINAL_PROMPT: &str = include_str!("meeting-final-prompt.txt");
const SUMMARY_PROMPT: &str = include_str!("meeting-summary-prompt.txt");

/// Whether the meeting that ends next writes minutes (`meeting_summary`): read when it ends, so a
/// switch flipped during the meeting counts.
static WRITE_SUMMARY: AtomicBool = AtomicBool::new(false);

pub fn set_write_summary(on: bool) {
    WRITE_SUMMARY.store(on, Ordering::SeqCst);
}
/// How long the final pass may take before the meeting's list stays as it was.
const FINAL_TIMEOUT: Duration = Duration::from_secs(120);
/// The same on the local model, which reads a whole transcript at a few hundred tokens a second.
pub(crate) const LOCAL_FINAL_TIMEOUT: Duration = Duration::from_secs(300);
const TICK: Duration = Duration::from_millis(100);
const STATUS_EVERY: Duration = Duration::from_millis(250);
const LIVE_EVERY: Duration = Duration::from_millis(900);
/// Lines go to the agent once it is free and someone paused this long (or a question was asked,
/// or a lot was said) …
const FEED_PAUSE: Duration = Duration::from_millis(1200);
const FEED_WORDS: usize = 40;
/// … but a few words ("So", "Genau", "Um") wait for more or for a longer pause: every turn
/// re-reads the agent's whole context, half the turns of a real meeting were such scraps.
const FEED_MIN_WORDS: usize = 12;
const FEED_LONG_PAUSE: Duration = Duration::from_secs(5);

/// Whether the unsent lines go to the agent now (it is free).
fn feed_now(words: usize, asked: bool, paused: Duration) -> bool {
    asked
        || words >= FEED_WORDS
        || (paused >= FEED_PAUSE && words >= FEED_MIN_WORDS)
        || paused >= FEED_LONG_PAUSE
}

// The profile's `souffleur.allowed_tools` run without asking: the meeting is live, a permission
// check per lookup costs seconds. Everything else is refused (`--permission-mode dontAsk`), so
// read-only holds whatever the model does when the profile lists only read tools (`search_*`,
// `get_*`, `list_*`, `read_*` of each server rather than the whole `mcp__<server>`): people in
// the meeting speak into the agent's input. The prompt asks for read-only too.
#[derive(Debug)]
pub enum Update {
    Line(MeetingLine),
    Card(MeetingCard),
    Status(MeetingStatus),
    /// "Das Wichtigste": the agent's new list of the meeting's key facts.
    Highlights(Vec<String>),
    /// The briefing (preparation), new or changed; None: thrown away.
    Brief(Option<MeetingBrief>),
    /// After the meeting: what the agent proposes to record (replaces any before).
    Proposals(Vec<brief::Proposal>),
    /// After the meeting: its minutes (Markdown), also saved beside the transcript.
    Summary(String),
    /// A proposal was applied (`ok`, the link) or failed (the reason).
    Applied {
        id: usize,
        ok: bool,
        result: String,
    },
    /// The meeting stopped: the reason when it was not asked to, and what "Fortsetzen" needs.
    Ended {
        problem: Option<String>,
        resume: Option<Resume>,
    },
}

/// What a stopped meeting needs to go on ("Fortsetzen"): its transcript, the agent's
/// conversation, the key facts and how far the numbering of lines and cards got.
#[derive(Clone, Debug)]
pub struct Resume {
    pub transcript: PathBuf,
    /// Claude Code's session id: `--resume` brings back everything the agent knew.
    pub session: Option<String>,
    pub highlights: Vec<String>,
    pub lines: usize,
    pub cards: usize,
    pub started: f64,
    /// The voices told apart so far: "Sprecher 2" stays the same person after "Fortsetzen".
    pub speakers: Option<Speakers>,
}

pub type Sink = Arc<dyn Fn(Update) + Send + Sync>;

pub struct Setup {
    pub config: Config,
    pub replacements: PathBuf,
    /// Where the transcripts go (`meetings/` in the data folder).
    pub folder: PathBuf,
    /// `dictate souffleur <wav>`: this recording plays as "Andere" in real time instead of the
    /// microphone and the Mac's sound; the meeting ends after it.
    pub replay: Option<PathBuf>,
    /// "Fortsetzen": the meeting before goes on (same transcript, same agent).
    pub resume: Option<Resume>,
    /// The briefing, made before or while the meeting starts; the agent gets it once it is ready.
    pub brief: BriefSlot,
}

/// A running meeting; dropping it stops it.
pub struct Handle {
    stop: Arc<AtomicBool>,
    asks: Sender<String>,
}

impl Handle {
    /// A question typed in the panel.
    pub fn ask(&self, text: String) {
        let _ = self.asks.send(text);
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn folder() -> PathBuf {
    asr::data_dir().join("meetings")
}

// ---------------------------------------------------------------------------------------------
// Saved meetings (`dictate souffleur list` / `show`)

/// A transcript in `meetings/`, as `dictate souffleur list` shows it.
#[derive(Debug, PartialEq)]
pub struct Saved {
    pub path: PathBuf,
    /// "2026-11-03 13-28" (the file name: when it started).
    pub name: String,
    pub lines: usize,
    pub answers: usize,
    /// Clock times of the first and last line ("13:28"), if any.
    pub span: Option<(String, String)>,
    /// The first answer's title: what it was about, roughly.
    pub topic: String,
}

/// The saved meetings, newest first.
pub fn saved(folder: &Path) -> Vec<Saved> {
    let mut out: Vec<Saved> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "md"))
        .filter_map(|path| {
            let text = std::fs::read_to_string(&path).ok()?;
            let name = path.file_stem()?.to_string_lossy().into_owned();
            Some(summarize(path, name, &text))
        })
        .collect();
    out.sort_by(|a, b| b.name.cmp(&a.name));
    out
}

fn summarize(path: PathBuf, name: String, text: &str) -> Saved {
    let mut times = Vec::new();
    let mut answers = 0;
    let mut topic = String::new();
    for l in text.lines() {
        if let Some(rest) = l.strip_prefix("**") {
            // "**13:28 Andere:** …"
            if let Some(time) = rest.get(..5).filter(|t| t.as_bytes().get(2) == Some(&b':')) {
                times.push(time.to_string());
            }
        } else if let Some(rest) = l.strip_prefix("> **Souffleur ") {
            answers += 1;
            if topic.is_empty() {
                topic = rest
                    .split_once(":**")
                    .map_or("", |(_, t)| t)
                    .trim()
                    .to_string();
            }
        }
    }
    Saved {
        path,
        name,
        lines: times.len(),
        answers,
        span: times
            .first()
            .map(|f| (f.clone(), times.last().unwrap().clone())),
        topic,
    }
}

/// Only what the Souffleur said: its answers (with the questions typed to it) and "Das Wichtigste".
pub fn answers_only(text: &str) -> String {
    let mut out = String::new();
    let mut in_highlights = false;
    for l in text.lines() {
        if l.starts_with("# ") {
            out.push_str(l);
            out.push_str("\n\n");
        } else if let Some(heading) = l.strip_prefix("## ") {
            in_highlights = is_highlights(heading);
            if in_highlights {
                out.push_str(l);
                out.push('\n');
            }
        } else if l.starts_with('>') || (in_highlights && !l.trim().is_empty()) {
            out.push_str(l);
            out.push('\n');
        } else if l.is_empty() && !out.ends_with("\n\n") && !out.is_empty() {
            out.push('\n');
        }
    }
    out.trim_end().to_string() + "\n"
}

pub fn start(setup: Setup, sink: Sink) -> Handle {
    let stop = Arc::new(AtomicBool::new(false));
    let (asks, asked) = mpsc::channel();
    {
        let stop = stop.clone();
        std::thread::spawn(move || {
            let (problem, resume) = match run(setup, sink.clone(), asked, &stop) {
                Ok(resume) => (None, resume),
                Err(e) => {
                    eprintln!("souffleur: {e:#}");
                    (Some(format!("{e:#}")), None)
                }
            };
            sink(Update::Ended { problem, resume });
        });
    }
    Handle { stop, asks }
}

/// Unix seconds with fraction.
pub(crate) fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------------------------
// Cutting a stream into utterances

/// 20 ms frames; speech = louder than the source's own noise floor by a margin.
const FRAME_MS: u32 = 20;
const PRE_ROLL_FRAMES: usize = 15; // 300 ms kept before the speech starts
const START_FRAMES: usize = 3; // 60 ms of speech opens an utterance
const END_FRAMES: usize = 35; // 700 ms of quiet closes it
const TAIL_FRAMES: usize = 12; // 240 ms kept after the last speech
const MIN_SPEECH_FRAMES: usize = 15; // shorter is a click or a cough
const SOFT_MAX_SECONDS: f32 = 20.0; // past this the next short pause closes it
const HARD_MAX_SECONDS: f32 = 30.0;

pub struct Segment {
    /// 16 kHz mono.
    pub samples: Vec<f32>,
    /// Unix seconds when it began and ended.
    pub start: f64,
    pub end: f64,
    pub speech_seconds: f32,
}

struct Open {
    samples: Vec<f32>,
    start_sample: u64,
    speech_frames: usize,
    quiet_frames: usize,
    /// Length of `samples` at the last speech frame.
    last_speech_len: usize,
}

pub struct Segmenter {
    rate: u32,
    frame: usize,
    /// Unix time of sample 0.
    base: f64,
    consumed: u64,
    carry: Vec<f32>,
    floor_db: f32,
    pre: VecDeque<Vec<f32>>,
    run: usize,
    open: Option<Open>,
    levels: VecDeque<f32>,
}

impl Segmenter {
    pub fn new(rate: u32, base: f64) -> Self {
        Segmenter {
            rate,
            frame: (rate * FRAME_MS / 1000) as usize,
            base,
            consumed: 0,
            carry: Vec::new(),
            floor_db: -60.0,
            pre: VecDeque::new(),
            run: 0,
            open: None,
            levels: VecDeque::new(),
        }
    }

    /// Level of the last 300 ms (dBFS), for the meter.
    pub fn level_db(&self) -> f32 {
        let n = self.levels.len().max(1) as f32;
        let mean = self
            .levels
            .iter()
            .map(|db| 10f32.powf(db / 10.0))
            .sum::<f32>()
            / n;
        if mean > 0.0 {
            10.0 * mean.log10()
        } else {
            -120.0
        }
    }

    fn time_of(&self, sample: u64) -> f64 {
        self.base + sample as f64 / self.rate as f64
    }

    /// Feeds samples; returns the utterances that ended in them.
    pub fn push(&mut self, samples: &[f32]) -> Vec<Segment> {
        let mut done = Vec::new();
        self.carry.extend_from_slice(samples);
        let frames = self.carry.len() / self.frame;
        let all = std::mem::take(&mut self.carry);
        for chunk in all.chunks(self.frame).take(frames) {
            if let Some(segment) = self.step(chunk) {
                done.push(segment);
            }
        }
        self.carry = all[frames * self.frame..].to_vec();
        done
    }

    fn step(&mut self, frame: &[f32]) -> Option<Segment> {
        let mean = frame.iter().map(|s| s * s).sum::<f32>() / frame.len() as f32;
        let db = if mean > 0.0 {
            10.0 * mean.log10()
        } else {
            -120.0
        };
        self.levels.push_back(db);
        if self.levels.len() > 15 {
            self.levels.pop_front();
        }
        // The floor follows quiet at once and loudness slowly (2.5 dB/s, 0.1 dB/s during speech),
        // so a long stretch of speech never becomes the floor.
        let threshold = (self.floor_db + 12.0).max(-55.0);
        let speech = db > threshold;
        self.floor_db = if db < self.floor_db {
            db.max(-90.0)
        } else {
            (self.floor_db + if speech { 0.002 } else { 0.05 }).min(-20.0)
        };
        let start_sample = self.consumed;
        self.consumed += frame.len() as u64;
        self.run = if speech { self.run + 1 } else { 0 };

        let Some(open) = &mut self.open else {
            self.pre.push_back(frame.to_vec());
            if self.pre.len() > PRE_ROLL_FRAMES + START_FRAMES {
                self.pre.pop_front();
            }
            if self.run >= START_FRAMES {
                let pre: Vec<f32> = self.pre.drain(..).flatten().collect();
                let start = start_sample + frame.len() as u64 - pre.len() as u64;
                self.open = Some(Open {
                    last_speech_len: pre.len(),
                    samples: pre,
                    start_sample: start,
                    speech_frames: self.run,
                    quiet_frames: 0,
                });
            }
            return None;
        };
        open.samples.extend_from_slice(frame);
        if speech {
            open.speech_frames += 1;
            open.quiet_frames = 0;
            open.last_speech_len = open.samples.len();
        } else {
            open.quiet_frames += 1;
        }
        let seconds = open.samples.len() as f32 / self.rate as f32;
        let close = open.quiet_frames >= END_FRAMES
            || (seconds >= SOFT_MAX_SECONDS && open.quiet_frames >= 5)
            || seconds >= HARD_MAX_SECONDS;
        if !close {
            return None;
        }
        let mut open = self.open.take()?;
        let keep = (open.last_speech_len + TAIL_FRAMES * self.frame).min(open.samples.len());
        open.samples.truncate(keep);
        if open.speech_frames < MIN_SPEECH_FRAMES {
            return None;
        }
        let start = self.time_of(open.start_sample);
        Some(Segment {
            end: start + open.samples.len() as f64 / self.rate as f64,
            start,
            speech_seconds: (open.speech_frames as u32 * FRAME_MS) as f32 / 1000.0,
            samples: open.samples,
        })
    }

    /// The utterance being spoken, when it has at least `min_speech` of speech: its start and
    /// samples so far.
    pub fn open(&self, min_speech: f32) -> Option<(f64, &[f32])> {
        let open = self.open.as_ref()?;
        let speech = (open.speech_frames as u32 * FRAME_MS) as f32 / 1000.0;
        (speech >= min_speech).then(|| (self.time_of(open.start_sample), &open.samples[..]))
    }

    /// Whatever is open, closed now (the meeting ends).
    pub fn flush(&mut self) -> Option<Segment> {
        let open = self.open.take()?;
        if open.speech_frames < MIN_SPEECH_FRAMES {
            return None;
        }
        let start = self.time_of(open.start_sample);
        Some(Segment {
            end: start + open.samples.len() as f64 / self.rate as f64,
            start,
            speech_seconds: (open.speech_frames as u32 * FRAME_MS) as f32 / 1000.0,
            samples: open.samples,
        })
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }
}

// ---------------------------------------------------------------------------------------------
// Text helpers

fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Without headphones the microphone hears the speakers too: a microphone line whose words were
/// mostly just said by the others is that echo.
pub fn is_echo(mic: &str, others: &[&str]) -> bool {
    let mine = words(mic);
    if mine.is_empty() {
        return false;
    }
    let theirs: std::collections::HashSet<String> = others.iter().flat_map(|t| words(t)).collect();
    if theirs.is_empty() {
        return false;
    }
    let found = mine.iter().filter(|w| theirs.contains(*w)).count();
    found as f32 >= 0.6 * mine.len() as f32 && (mine.len() >= 2 || found == mine.len())
}

/// What Parakeet makes of a short noise.
fn is_noise(text: &str, speech_seconds: f32) -> bool {
    let w = words(text);
    if w.is_empty() {
        return true;
    }
    let joined = w.join(" ");
    speech_seconds < 1.2
        && matches!(
            joined.as_str(),
            "thank you" | "thanks" | "danke" | "vielen dank" | "you" | "bye" | "mm" | "hmm"
        )
}

/// The agent's answer as cards: "## title" starts one; "-" or nothing = no card.
pub fn cards(answer: &str) -> Vec<(String, String)> {
    let answer = answer.trim();
    if answer.is_empty()
        || answer
            .trim_matches(|c: char| c == '-' || c.is_whitespace())
            .is_empty()
    {
        return Vec::new();
    }
    let mut out: Vec<(String, String)> = Vec::new();
    let mut title: Option<String> = None;
    let mut body = String::new();
    let mut flush = |title: &mut Option<String>, body: &mut String| {
        let text = body.trim().to_string();
        // A bare "## " with nothing under it (a small model writes one now and then) is no card.
        let title = title.take().unwrap_or_default();
        if !title.is_empty() || !text.is_empty() {
            out.push((title, text));
        }
        body.clear();
    };
    for line in answer.lines() {
        let trimmed = line.trim_start();
        // A heading without a title ("##") ends the card before it too.
        let trimmed = if matches!(trimmed.trim_end(), "#" | "##" | "###") {
            "## "
        } else {
            trimmed
        };
        if let Some(heading) = trimmed
            .strip_prefix("## ")
            .or_else(|| trimmed.strip_prefix("### "))
            .or_else(|| trimmed.strip_prefix("# "))
        {
            flush(&mut title, &mut body);
            title = Some(heading.trim().trim_matches('*').trim().to_string());
        } else {
            body.push_str(line);
            body.push('\n');
        }
    }
    flush(&mut title, &mut body);
    out
}

/// The section of an answer that is not a card but the list pinned above them: the agent writes
/// it under the heading of the UI language (`highlights_heading`); both are read, so meetings
/// saved in the other language (and every one saved before English) still work.
pub const HIGHLIGHTS: &str = "Das Wichtigste";
pub const HIGHLIGHTS_EN: &str = "Key facts";

/// The heading the prompt asks for and saved meetings get, in the UI language.
pub fn highlights_heading() -> &'static str {
    crate::text::pick(HIGHLIGHTS, HIGHLIGHTS_EN)
}

fn is_highlights(title: &str) -> bool {
    let title = title.trim_end_matches(':').trim();
    title == HIGHLIGHTS || title.eq_ignore_ascii_case(HIGHLIGHTS_EN)
}

/// Takes "## Das Wichtigste" out of an answer's cards: the cards, and its bullets when it has it.
pub fn highlights(found: Vec<(String, String)>) -> (Vec<(String, String)>, Option<Vec<String>>) {
    let mut list = None;
    let cards = found
        .into_iter()
        .filter(|(title, body)| {
            if !is_highlights(title) {
                return true;
            }
            list = Some(
                body.lines()
                    .map(|l| {
                        let l = l.trim();
                        ["- ", "* ", "• "]
                            .iter()
                            .find_map(|p| l.strip_prefix(p))
                            .unwrap_or(l)
                            .trim()
                            .to_string()
                    })
                    .filter(|l| !l.is_empty())
                    .collect(),
            );
            false
        })
        .collect();
    (cards, list)
}

/// What the panel says the agent is doing, from the tool it calls.
pub fn activity(tool: &str, input: &Value) -> String {
    use crate::text::pick;
    let server = tool
        .strip_prefix("mcp__")
        .map(|rest| rest.split("__").next().unwrap_or(rest));
    match server {
        Some("crm") => pick("Sucht im CRM", "Searching the CRM").into(),
        Some("notion") => pick("Sucht in Notion", "Searching Notion").into(),
        Some(s) if s.to_lowercase().contains("slack") => {
            pick("Sucht in Slack", "Searching Slack").into()
        }
        Some(s) if s.to_lowercase().contains("gmail") => {
            pick("Sucht in Gmail", "Searching Gmail").into()
        }
        Some(s) if s.to_lowercase().contains("calendar") => {
            pick("Schaut in den Kalender", "Checking the calendar").into()
        }
        Some(s) if s.contains("Google") || s == "drive" || s == "docs" || s == "sheets" => {
            pick("Sucht in Drive", "Searching Drive").into()
        }
        Some(s) => format!(
            "{} {}",
            pick("Fragt", "Asking"),
            s.replace("claude_ai_", "").replace('_', " ")
        ),
        None => match tool {
            "Bash" => {
                let command = input["command"].as_str().unwrap_or_default().trim();
                if command.starts_with("gh ") || command.starts_with("git ") {
                    pick("Schaut auf GitHub", "Checking GitHub").into()
                } else {
                    let first = command.split_whitespace().next().unwrap_or("…");
                    pick(format!("Führt {first} aus"), format!("Running {first}"))
                }
            }
            "WebSearch" | "WebFetch" => pick("Sucht im Web", "Searching the web").into(),
            "Read" | "Grep" | "Glob" => pick("Liest Dateien", "Reading files").into(),
            "ToolSearch" => pick("Sucht das passende Werkzeug", "Finding the right tool").into(),
            "Agent" | "Task" => pick("Fragt einen Helfer", "Asking a helper").into(),
            other => pick(format!("Benutzt {other}"), format!("Using {other}")),
        },
    }
}

/// "11:31" in local time.
fn clock(unix: f64) -> String {
    let (_, _, _, h, m) = local(unix);
    format!("{h:02}:{m:02}")
}

fn local(unix: f64) -> (i32, u32, u32, u32, u32) {
    crate::platform::local_time(unix)
}

/// "Ich", "Sprecher 2" (one of the others, told apart by voice) or "Andere".
pub fn who_label(who: &str, speaker: Option<usize>) -> String {
    match (who, speaker) {
        ("me", _) => "Ich".into(),
        (_, Some(n)) => format!("Sprecher {n}"),
        _ => "Andere".into(),
    }
}

/// The transcript's second line: what the labels mean.
fn legend(speakers: bool) -> &'static str {
    if speakers {
        "Mitschrift des Souffleurs (Dictate). Ich = Mikrofon, Sprecher 1, 2, … = die Stimmen im Ton \
         des Macs, nach Klang unterschieden (ohne Namen; Andere = nicht zugeordnet)."
    } else {
        "Mitschrift des Souffleurs (Dictate). Ich = Mikrofon, Andere = Ton des Macs."
    }
}

// ---------------------------------------------------------------------------------------------
// The transcript file

struct Transcript {
    file: Option<File>,
    path: PathBuf,
}

impl Transcript {
    fn create(folder: &Path, started: f64, speakers: bool) -> Self {
        let (y, mo, d, h, mi) = local(started);
        let path = folder.join(format!("{y}-{mo:02}-{d:02} {h:02}-{mi:02}.md"));
        let file = std::fs::create_dir_all(folder)
            .and_then(|_| File::create(&path))
            .map_err(|e| eprintln!("souffleur: transcript {}: {e}", path.display()))
            .ok();
        let mut t = Transcript {
            file,
            path: path.clone(),
        };
        t.write(&format!(
            "# Meeting {d:02}.{mo:02}.{y} {h:02}:{mi:02}\n\n{}\n\n",
            legend(speakers)
        ));
        if t.file.is_some() {
            eprintln!("souffleur: transcript {}", path.display());
        }
        t
    }

    /// "Fortsetzen": the transcript of the meeting before, without its closing key facts (they
    /// come again at the new end), a note when it went on, and more lines after it.
    fn reopen(path: &Path, at: f64) -> Self {
        // The tidy pass of the part before rewrites the file: it finishes first.
        if let Some(tidying) = TIDYING.lock().unwrap().take() {
            let _ = tidying.join();
        }
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let file = std::fs::write(path, without_closing_highlights(&text))
            .and_then(|_| std::fs::OpenOptions::new().append(true).open(path))
            .map_err(|e| eprintln!("souffleur: transcript {}: {e}", path.display()))
            .ok();
        let mut t = Transcript {
            file,
            path: path.to_path_buf(),
        };
        t.write(&format!(
            "*{} {}*\n\n",
            crate::text::pick("Fortgesetzt", "Resumed"),
            clock(at)
        ));
        eprintln!("souffleur: transcript {} (resumed)", path.display());
        t
    }

    fn write(&mut self, text: &str) {
        if let Some(f) = &mut self.file {
            let _ = f.write_all(text.as_bytes());
        }
    }

    fn line(&mut self, line: &MeetingLine) {
        self.write(&format!(
            "**{} {}:** {}\n\n",
            clock(line.at),
            who_label(&line.who, line.speaker),
            line.text
        ));
    }

    fn card(&mut self, card: &MeetingCard) {
        let mut text = String::new();
        if let Some(q) = &card.question {
            text.push_str(&format!("> **Frage {}:** {q}\n>\n", clock(card.at)));
        }
        let title = if card.title.is_empty() {
            String::new()
        } else {
            format!(" {}", card.title)
        };
        text.push_str(&format!("> **Souffleur {}:**{title}\n", clock(card.at)));
        for l in card.body.lines() {
            text.push_str(&format!("> {l}\n"));
        }
        text.push('\n');
        self.write(&text);
    }

    /// The briefing, where the agent got it.
    fn brief(&mut self, brief: &MeetingBrief) {
        let mut text = format!(
            "> **{}:** {}\n>\n",
            crate::text::pick("Vorbereitung", "Briefing"),
            brief.title
        );
        for s in &brief.sections {
            text.push_str(&format!("> ### {}\n", s.heading));
            for l in s.body.lines() {
                text.push_str(&format!("> {l}\n"));
            }
            text.push_str(">\n");
        }
        text.push('\n');
        self.write(&text);
    }

    /// The person's note on the meeting ("Mit wem? Worum geht's?"): kept with the meeting, here
    /// in its transcript on this computer and nowhere else.
    fn note(&mut self, note: &str) {
        let note = note.trim();
        if note.is_empty() {
            return;
        }
        let mut text = format!("> **{}:** ", crate::text::pick("Notiz", "Note"));
        text.push_str(&note.replace('\n', "\n> "));
        text.push_str("\n\n");
        self.write(&text);
    }

    /// At the end of the file: the last "Das Wichtigste".
    fn highlights(&mut self, list: &[String]) {
        if list.is_empty() {
            return;
        }
        let mut text = format!("## {}\n\n", highlights_heading());
        for l in list {
            text.push_str(&format!("- {l}\n"));
        }
        text.push('\n');
        self.write(&text);
    }
}

/// The transcript without the "Das Wichtigste" written at its end (nothing follows it there).
fn without_closing_highlights(text: &str) -> &str {
    let heading = format!("## {}\n", highlights_heading());
    match text.rfind(&heading) {
        Some(at) if (at == 0 || text[..at].ends_with('\n')) && !text[at..].contains("\n**") => {
            &text[..at]
        }
        _ => text,
    }
}

/// The tidy pass of the meeting that ended last, while it runs ("Fortsetzen" waits for it).
static TIDYING: Mutex<Option<std::thread::JoinHandle<()>>> = Mutex::new(None);

/// The transcript's lines ("**12:03 Andere:** …") with self-corrections and false starts taken
/// out by Gemma ("Korrigieren", deletions only and checked as when dictating), all lines in one
/// batch after the meeting. The raw transcript stays in `.roh/` beside it. Without Gemma (not
/// downloaded) the transcript stays as it is: Apple's model is too slow for hundreds of lines.
fn tidy_transcript(path: &Path, model: &str) {
    if !crate::correct::live_ready() {
        crate::correct::prepare(model);
    }
    if !crate::correct::live_ready() {
        eprintln!(
            "souffleur: transcript not tidied: no Gemma (`dictate model download gemma-4-e4b`)"
        );
        return;
    }
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    let started = Instant::now();
    let (out, tidied) = tidy_lines(&text, |lines| {
        crate::correct::correct(&lines.join("\n"))
            .0
            .split('\n')
            .map(String::from)
            .collect()
    });
    if tidied == 0 {
        eprintln!("souffleur: transcript tidy: nothing to take out");
        return;
    }
    let raw = path.parent().map(|d| d.join(".roh")).unwrap_or_default();
    let saved = std::fs::create_dir_all(&raw)
        .and_then(|_| std::fs::copy(path, raw.join(path.file_name().unwrap_or_default())))
        .and_then(|_| std::fs::write(path.with_extension("md.tmp"), &out))
        .and_then(|_| std::fs::rename(path.with_extension("md.tmp"), path));
    match saved {
        Ok(()) => eprintln!(
            "souffleur: transcript tidied in {:.1} s, {tidied} lines changed (raw in .roh/)",
            started.elapsed().as_secs_f32()
        ),
        Err(e) => eprintln!("souffleur: transcript tidy: {e}"),
    }
}

/// `text` with the speech of its "**12:03 Who:** …" lines replaced by `clean(speech)` (one call,
/// same order), and how many changed. Cards, questions and "Das Wichtigste" stay as they are.
fn tidy_lines(text: &str, clean: impl FnOnce(&[String]) -> Vec<String>) -> (String, usize) {
    let spoken = |l: &str| {
        l.starts_with("**")
            .then(|| l.find(":** "))
            .flatten()
            .map(|at| at + ":** ".len())
    };
    let speech: Vec<String> = text
        .lines()
        .filter_map(|l| spoken(l).map(|at| l[at..].to_string()))
        .collect();
    if speech.is_empty() {
        return (text.to_string(), 0);
    }
    let cleaned = clean(&speech);
    if cleaned.len() != speech.len() {
        return (text.to_string(), 0);
    }
    let mut next = cleaned.into_iter();
    let mut changed = 0;
    let mut out = String::with_capacity(text.len());
    for l in text.split_inclusive('\n') {
        let body = l.trim_end_matches('\n');
        match spoken(body) {
            Some(at) => {
                let new = next.next().unwrap_or_default();
                if new != body[at..] {
                    changed += 1;
                }
                out.push_str(&body[..at]);
                out.push_str(&new);
                out.push_str(&l[body.len()..]);
            }
            None => out.push_str(l),
        }
    }
    (out, changed)
}

// ---------------------------------------------------------------------------------------------
// The agent

enum Turn {
    Warmup,
    /// The briefing handed over mid-meeting: context, no card.
    Brief,
    Listen,
    Ask {
        card: usize,
        question: String,
        at: f64,
    },
}

struct Shared {
    sink: Sink,
    status: Mutex<MeetingStatus>,
    turns: Mutex<VecDeque<Turn>>,
    cards: AtomicUsize,
    transcript: Mutex<Transcript>,
    draft: Mutex<Draft>,
    /// "Das Wichtigste" as the agent last gave it.
    highlights: Mutex<Vec<String>>,
    /// The meeting is ending: the agent's exit is no problem.
    stopping: AtomicBool,
    /// The agent's Claude Code session, for "Fortsetzen".
    session: Mutex<Option<String>>,
    config: Config,
    /// The briefing the agent has (for a lookup's context).
    brief: Mutex<Option<MeetingBrief>>,
    /// The person's note on the meeting (for a lookup's context).
    note: Mutex<String>,
    /// The cards shown so far, one line each, for a conversation that takes over.
    shown: Mutex<Vec<String>>,
}

impl Shared {
    fn status(&self, change: impl FnOnce(&mut MeetingStatus)) {
        let status = {
            let mut s = self.status.lock().unwrap();
            change(&mut s);
            s.clone()
        };
        (self.sink)(Update::Status(status));
    }

    fn card(&self, card: MeetingCard) {
        if !card.pending && !(card.title.is_empty() && card.body.is_empty()) {
            self.transcript.lock().unwrap().card(&card);
            let first = card.body.lines().next().unwrap_or_default().trim();
            let line = match (card.title.trim(), &card.question) {
                (_, Some(q)) => format!("[Frage] {q}: {first}"),
                ("", _) => first.to_string(),
                (title, _) => format!("{title}: {first}"),
            };
            self.shown.lock().unwrap().push(line);
        }
        (self.sink)(Update::Card(card));
    }

    fn highlights(&self, list: Vec<String>) {
        *self.highlights.lock().unwrap() = list.clone();
        (self.sink)(Update::Highlights(list));
    }

    fn busy(&self) -> bool {
        !self.turns.lock().unwrap().is_empty()
    }
}

/// Claude Code: `DICTATE_CLAUDE`, its usual install places, else the PATH. Also the spoken
/// conversation's agent (`voice.rs`).
pub fn claude_binary() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("DICTATE_CLAUDE") {
        return Some(path.into());
    }
    dictate_core::locate::claude(&dictate_core::locate::Env::current())
        .into_iter()
        .find(|p| p.is_file())
}

/// The PATH for an agent: started from Finder the app has a bare one; `gh`, `git` and friends
/// live in these places.
pub fn agent_path() -> std::ffi::OsString {
    let home = dirs::home_dir().unwrap_or_default();
    let mut dirs = vec![home.join(".local/bin")];
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    if !cfg!(windows) {
        dirs.extend(
            [
                "/opt/homebrew/bin",
                "/usr/local/bin",
                "/usr/bin",
                "/bin",
                "/usr/sbin",
                "/sbin",
            ]
            .map(PathBuf::from),
        );
    }
    std::env::join_paths(dirs).unwrap_or_default()
}

pub(crate) fn agent_folder(config: &Config) -> PathBuf {
    crate::profile::current().agent_folder(&config.meeting_folder)
}

/// `meeting-prompt.txt` (or the profile's `meeting` prompt) in the UI language (the answers' language, the heading of the key facts),
/// then what the profile says about the user and their sources, then the user's own
/// instructions.
pub fn prompt(config: &Config) -> String {
    let (language, suggestion) =
        crate::text::pick(("German", "Vorschlag"), ("English", "Suggestion"));
    let mut prompt = crate::prompts::get("meeting", PROMPT)
        .replace("{language}", language)
        .replace("{highlights}", highlights_heading())
        .replace("{suggestion}", suggestion);
    let context = crate::profile::current()
        .souffleur
        .context
        .trim()
        .to_string();
    if !context.is_empty() {
        prompt.push_str("\n\nAbout the person and their sources:\n");
        prompt.push_str(&context);
        prompt.push('\n');
    }
    let extra = config.meeting_instructions.trim();
    if !extra.is_empty() {
        prompt.push_str("\n\nMore instructions from the user:\n");
        prompt.push_str(extra);
        prompt.push('\n');
    }
    prompt
}

/// The meeting's agent: Claude Code with the profile's tools, or the local model without any.
enum Agent {
    Claude(ClaudeAgent),
    Local(local::LocalAgent),
}

impl Agent {
    fn send(&mut self, text: &str) -> Result<()> {
        match self {
            Agent::Claude(agent) => agent.send(text),
            Agent::Local(agent) => agent.send(text),
        }
    }

    /// The briefing, ready while the meeting runs, for the local model: a new context. (A
    /// Claude agent gets it in the system prompt of a fresh conversation, see `run`.)
    fn brief(&mut self, brief: &MeetingBrief) -> Result<()> {
        match self {
            Agent::Claude(_) => Ok(()),
            Agent::Local(agent) => agent.turn(&local_start(), Some(live_context(brief))),
        }
    }
}

/// What the local model knows of a briefing: the live context the preparation wrote for it, else
/// the briefing itself.
fn live_context(brief: &MeetingBrief) -> String {
    if brief.live.trim().is_empty() {
        brief::markdown(brief)
    } else {
        brief.live.trim().to_string()
    }
}

/// The local model's first message: it only loads the prompt.
fn local_start() -> String {
    format!(
        "{} {}. {}",
        crate::text::pick(
            "Das Meeting beginnt gleich, jetzt ist",
            "The meeting starts now, it is"
        ),
        when(now()),
        crate::text::pick("Antworte nur mit -", "Answer only with -")
    )
}

struct ClaudeAgent {
    child: Child,
    input: ChildStdin,
    /// Set when a fresh conversation took over: its end is no problem then.
    retired: Arc<AtomicBool>,
}

impl ClaudeAgent {
    /// A new agent with `system` as its whole system prompt (see `live.rs`), or with `session`
    /// the one of the meeting before ("Fortsetzen").
    fn start(
        config: &Config,
        shared: Arc<Shared>,
        session: Option<&str>,
        system: &str,
    ) -> Result<Self> {
        let binary = claude_binary().ok_or_else(|| {
            anyhow!(
                "{}",
                crate::text::pick(
                    "Claude Code nicht gefunden (~/.local/bin/claude)",
                    "Claude Code not found (~/.local/bin/claude)"
                )
            )
        })?;
        let mut command = Command::new(&binary);
        command
            .args([
                "-p",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
            ])
            .args(["--verbose", "--include-partial-messages"])
            .args(["--model", config.claude_model()])
            .args(["--system-prompt", system])
            .args(live::bare_args());
        if let Some(session) = session {
            command.args(["--resume", session]);
        }
        command
            .current_dir(live::folder())
            .env("PATH", agent_path())
            // Thinking costs seconds before every answer; a meeting needs speed.
            .env(
                "MAX_THINKING_TOKENS",
                std::env::var("DICTATE_MEETING_THINKING").unwrap_or_else(|_| "0".into()),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command
            .spawn()
            .with_context(|| format!("start {}", binary.display()))?;
        let input = child.stdin.take().context("claude stdin")?;
        let output = child.stdout.take().context("claude stdout")?;
        let errors = child.stderr.take().context("claude stderr")?;
        let tail = Arc::new(Mutex::new(VecDeque::<String>::new()));
        {
            let tail = tail.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(errors).lines().map_while(Result::ok) {
                    eprintln!("souffleur agent: {line}");
                    let mut tail = tail.lock().unwrap();
                    tail.push_back(line);
                    if tail.len() > 3 {
                        tail.pop_front();
                    }
                }
            });
        }
        let retired = Arc::new(AtomicBool::new(false));
        {
            let retired = retired.clone();
            std::thread::spawn(move || read_agent(output, shared, tail, retired));
        }
        eprintln!(
            "souffleur: agent {} ({}), system prompt {} characters",
            binary.display(),
            config.claude_model(),
            system.len()
        );
        Ok(ClaudeAgent {
            child,
            input,
            retired,
        })
    }

    fn send(&mut self, text: &str) -> Result<()> {
        let message = json!({"type": "user", "message": {"role": "user", "content": text}});
        writeln!(self.input, "{message}")?;
        self.input.flush()?;
        Ok(())
    }
}

impl Drop for ClaudeAgent {
    fn drop(&mut self) {
        self.retired.store(true, Ordering::SeqCst);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn read_agent(
    output: impl Read,
    shared: Arc<Shared>,
    tail: Arc<Mutex<VecDeque<String>>>,
    retired: Arc<AtomicBool>,
) {
    for line in BufReader::new(output).lines().map_while(Result::ok) {
        let Ok(event) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if let Some(id) = event["session_id"].as_str() {
            let mut session = shared.session.lock().unwrap();
            if session.as_deref() != Some(id) {
                *session = Some(id.to_string());
            }
        }
        match event["type"].as_str() {
            // Partial messages: the answer shows while it is written.
            Some("stream_event") => {
                let inner = &event["event"];
                match inner["type"].as_str() {
                    Some("message_start") => shared.draft.lock().unwrap().text.clear(),
                    Some("content_block_delta") if inner["delta"]["type"] == "text_delta" => {
                        let text = inner["delta"]["text"].as_str().unwrap_or_default();
                        draft(&shared, text);
                    }
                    _ => {}
                }
            }
            Some("assistant") => {
                let content = event["message"]["content"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                for item in content {
                    if item["type"] == "tool_use" {
                        let name = item["name"].as_str().unwrap_or_default();
                        let what = activity(name, &item["input"]);
                        eprintln!("souffleur agent: {name}");
                        shared.status(|s| {
                            s.agent = "thinking".into();
                            s.activity = what;
                        });
                    }
                }
            }
            Some("result") => finish_turn(&shared, &event),
            _ => {}
        }
    }
    if shared.stopping.load(Ordering::SeqCst) || retired.load(Ordering::SeqCst) {
        return;
    }
    let why = tail
        .lock()
        .unwrap()
        .back()
        .cloned()
        .unwrap_or_else(|| "ohne Meldung".into());
    shared.status(|s| {
        s.agent = "problem".into();
        s.activity = String::new();
        s.problem = format!(
            "{}: {why}",
            crate::text::pick("Agent beendet", "Agent ended")
        );
    });
}

/// The turn's answer so far: cards as they are written ("## …" first, so a "-" never shows).
struct Draft {
    text: String,
    /// The cards shown for this turn so far, in order.
    ids: Vec<usize>,
}

/// The typed question the running turn answers, if it is one.
fn asked(shared: &Shared) -> Option<(usize, String, f64)> {
    match shared.turns.lock().unwrap().front() {
        Some(Turn::Ask { card, question, at }) => Some((*card, question.clone(), *at)),
        _ => None,
    }
}

fn draft(shared: &Shared, delta: &str) {
    let warmup = matches!(
        shared.turns.lock().unwrap().front(),
        Some(Turn::Warmup) | Some(Turn::Brief) | None
    );
    let ask = asked(shared);
    let mut draft = shared.draft.lock().unwrap();
    draft.text.push_str(delta);
    if warmup || !draft.text.trim_start().starts_with('#') {
        return;
    }
    let (mut found, _) = highlights(cards(&draft.text));
    // "## Das Wi…" while it is being written is no card either.
    if found.last().is_some_and(|(title, body)| {
        body.is_empty()
            && [HIGHLIGHTS, HIGHLIGHTS_EN]
                .iter()
                .any(|h| h.starts_with(title.as_str()))
    }) {
        found.pop();
    }
    for (i, (title, body)) in found.into_iter().enumerate() {
        let id = match draft.ids.get(i) {
            Some(id) => *id,
            None => {
                let id = match (&ask, i) {
                    (Some((card, _, _)), 0) => *card,
                    _ => shared.cards.fetch_add(1, Ordering::SeqCst),
                };
                draft.ids.push(id);
                id
            }
        };
        let question = ask
            .as_ref()
            .filter(|(card, _, _)| *card == id)
            .map(|(_, q, _)| q.clone());
        (shared.sink)(Update::Card(MeetingCard {
            id,
            at: ask
                .as_ref()
                .filter(|_| question.is_some())
                .map_or_else(now, |a| a.2),
            title,
            body,
            question,
            pending: true,
        }));
    }
}

/// A result event's tokens and cost for the log: "in 1200 + cache 30000 read / 0 written, out 80,
/// $0.0123" (Claude Code reports the cost of the whole session so far in a long-running one).
pub(crate) fn usage(event: &Value) -> String {
    let u = &event["usage"];
    let n = |key: &str| u[key].as_u64().unwrap_or_default();
    format!(
        "in {} + cache {} read / {} written, out {}, ${:.4}",
        n("input_tokens"),
        n("cache_read_input_tokens"),
        n("cache_creation_input_tokens"),
        n("output_tokens"),
        event["total_cost_usd"].as_f64().unwrap_or_default()
    )
}

fn finish_turn(shared: &Arc<Shared>, event: &Value) {
    let turn = shared.turns.lock().unwrap().pop_front();
    let shown = std::mem::take(&mut shared.draft.lock().unwrap().ids);
    shared.draft.lock().unwrap().text.clear();
    let text = event["result"].as_str().unwrap_or_default();
    let failed = event["is_error"].as_bool().unwrap_or(false)
        || event["subtype"].as_str().is_some_and(|s| s != "success");
    eprintln!(
        "souffleur agent: turn {:.1} s, {}, {}",
        event["duration_ms"].as_f64().unwrap_or_default() / 1000.0,
        if failed { "failed" } else { "ok" },
        usage(event)
    );
    let at = now();
    let mut ids = shown.into_iter();
    let next_id = |ids: &mut std::vec::IntoIter<usize>| {
        ids.next()
            .unwrap_or_else(|| shared.cards.fetch_add(1, Ordering::SeqCst))
    };
    let (mut found, mut list) = if failed {
        (Vec::new(), None)
    } else {
        highlights(cards(text))
    };
    let mut question = None;
    let mut first_at = at;
    match turn {
        // The warm-up's card is the meeting from the calendar; key facts come from the meeting.
        Some(Turn::Warmup) => list = None,
        Some(Turn::Brief) | None => {
            found.clear();
            list = None;
        }
        Some(Turn::Listen) => {}
        Some(Turn::Ask {
            card,
            question: q,
            at: asked,
        }) if !failed && text.trim().starts_with(live::LOOKUP) => {
            // It needs the sources: a run with the tools answers into the same card.
            eprintln!("souffleur: the question needs a lookup");
            live::lookup(shared.clone(), card, q, asked);
            found.clear();
            list = None;
        }
        Some(Turn::Ask {
            card,
            question: q,
            at: asked,
        }) => {
            if failed {
                found = vec![(String::new(), format!("Fehler: {}", text.trim()))];
            } else if found.is_empty() {
                found = vec![(String::new(), "Nichts dazu gefunden.".into())];
            }
            // The question's card is the first; drafts already used it.
            ids = std::iter::once(card)
                .chain(ids.filter(|id| *id != card))
                .collect::<Vec<_>>()
                .into_iter();
            question = Some(q);
            first_at = asked;
        }
    }
    for (i, (title, body)) in found.into_iter().enumerate() {
        shared.card(MeetingCard {
            id: next_id(&mut ids),
            at: if i == 0 { first_at } else { at },
            title,
            body,
            question: if i == 0 { question.take() } else { None },
            pending: false,
        });
    }
    if let Some(list) = list {
        shared.highlights(list);
    }
    // Drafts the final answer no longer has (written before a lookup changed its mind) go.
    for id in ids {
        (shared.sink)(Update::Card(MeetingCard {
            id,
            at,
            title: String::new(),
            body: String::new(),
            question: None,
            pending: false,
        }));
    }
    let busy = shared.busy();
    shared.status(|s| {
        if failed {
            s.problem = text.trim().chars().take(200).collect();
        } else if s.agent != "problem" {
            s.problem.clear();
        }
        s.agent = if busy { "thinking" } else { "listening" }.into();
        s.activity = String::new();
    });
}

/// A recording standing in for the Mac's sound, delivered as fast as it would play.
struct Replay {
    samples: Vec<f32>,
    rate: u32,
    pos: usize,
    started: Instant,
}

enum Others {
    Tap(crate::platform::system_audio::SystemAudio),
    Replay(Replay),
}

impl Others {
    fn take(&mut self) -> Vec<f32> {
        match self {
            Others::Tap(t) => t.take(),
            Others::Replay(r) => {
                let due = ((r.started.elapsed().as_secs_f64() * r.rate as f64) as usize)
                    .min(r.samples.len());
                let out = r.samples[r.pos..due].to_vec();
                r.pos = due;
                out
            }
        }
    }

    fn ended(&mut self) -> bool {
        match self {
            Others::Tap(t) => t.ended(),
            Others::Replay(r) => r.pos >= r.samples.len(),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The meeting loop

/// One source: its segmenter and the line the utterance being spoken shows as.
struct Source {
    who: &'static str,
    cut: Segmenter,
    line: Option<usize>,
    live_at: Instant,
    live_text: String,
    /// The others' voices, when the speaker model runs.
    voices: Option<Voices>,
}

/// Telling the others apart: the embedding model (the Swift helper) and the voices so far.
struct Voices {
    embedder: Embedder,
    speakers: Speakers,
}

impl Voices {
    /// The speaker model, if it is installed and starts; `None` = the lines stay "Andere".
    fn load(speakers: Option<Speakers>) -> Option<Self> {
        let bundle = crate::speakers::bundle();
        if !crate::speakers::installed(&bundle) {
            eprintln!(
                "souffleur: no speaker model, the others stay \"Andere\" (`dictate model download {}`)",
                crate::speakers::MODEL
            );
            return None;
        }
        match Embedder::load(&bundle) {
            Ok(embedder) => Some(Voices {
                embedder,
                speakers: speakers.unwrap_or_default(),
            }),
            Err(e) => {
                eprintln!("souffleur: speaker model: {e:#}");
                None
            }
        }
    }

    /// The speaker of one final utterance (16 kHz), `None` when the model fails on it.
    fn speaker(&mut self, samples: &[f32], speech_seconds: f32) -> Option<usize> {
        let started = Instant::now();
        let embedding = self
            .embedder
            .embed(samples)
            .map_err(|e| eprintln!("souffleur: speaker: {e:#}"))
            .ok()?;
        let assigned = self.speakers.assign(&embedding, speech_seconds)?;
        if assigned.new {
            eprintln!(
                "souffleur: new voice, Sprecher {} ({:.1} s of speech, {} ms)",
                assigned.speaker,
                speech_seconds,
                started.elapsed().as_millis()
            );
        }
        Some(assigned.speaker)
    }
}

impl Source {
    fn new(who: &'static str, rate: u32, base: f64) -> Self {
        Source {
            who,
            cut: Segmenter::new(rate, base),
            line: None,
            live_at: Instant::now(),
            live_text: String::new(),
            voices: None,
        }
    }
}

struct Lines {
    next: usize,
    /// Final lines not yet sent to the agent.
    unsent: Vec<String>,
    last_final: Instant,
    /// Recent final lines of the others, for the echo check: (end, text).
    others: VecDeque<(f64, String)>,
    /// Everything sent to the agent: (when, text), for a conversation that takes over.
    log: Vec<(f64, String)>,
}

fn to_model(samples: &[f32], rate: u32) -> Vec<f32> {
    resample(samples.to_vec(), rate, MODEL_RATE).unwrap_or_default()
}

/// The Claude agent's rolling window: see `live.rs`.
struct Window {
    summary: String,
    /// `log[..summarized]` is in the summary.
    summarized: usize,
    /// A summary being written: up to which line, and its answer.
    writing: Option<(usize, Receiver<Result<String>>)>,
    /// When the current conversation started.
    since: Instant,
    /// A briefing came: take over as soon as the agent is free.
    brief: bool,
    /// A summary is ready: take over as soon as the agent is free.
    due: bool,
}

impl Window {
    /// One step of the main loop: takes a finished summary, starts one when it is time;
    /// `Some(lines)` when a fresh conversation should take over now, with those lines (all
    /// after the summary) word for word.
    fn step(&mut self, config: &Config, log: &[(f64, String)], busy: bool) -> Option<Vec<String>> {
        if let Some((upto, answer)) = &self.writing {
            match answer.try_recv() {
                Ok(Ok(summary)) => {
                    self.summary = summary;
                    self.summarized = *upto;
                    self.writing = None;
                    self.due = true;
                }
                Ok(Err(e)) => {
                    eprintln!("souffleur: summary: {e:#}");
                    self.writing = None;
                    // Try again a little later.
                    self.since = Instant::now();
                }
                Err(_) => {}
            }
        }
        if self.writing.is_none() && !self.due && self.since.elapsed() >= live::rotate_every() {
            let cut = now() - live::window().as_secs_f64();
            let upto = log.partition_point(|(at, _)| *at < cut);
            if upto > self.summarized {
                let lines: Vec<String> = log[self.summarized..upto]
                    .iter()
                    .map(|(_, t)| t.clone())
                    .collect();
                let (send, receive) = mpsc::channel();
                let config = config.clone();
                let summary = self.summary.clone();
                std::thread::spawn(move || {
                    let started = Instant::now();
                    let result = live::summarize(&config, &summary, &lines);
                    eprintln!(
                        "souffleur: summary of {} messages in {:.1} s",
                        lines.len(),
                        started.elapsed().as_secs_f32()
                    );
                    let _ = send.send(result);
                });
                self.writing = Some((upto, receive));
            }
        }
        if !(self.due || self.brief) || self.writing.is_some() || busy {
            return None;
        }
        self.due = false;
        self.brief = false;
        self.since = Instant::now();
        Some(
            log[self.summarized.min(log.len())..]
                .iter()
                .map(|(_, t)| t.clone())
                .collect(),
        )
    }
}

fn run(
    setup: Setup,
    sink: Sink,
    asked: Receiver<String>,
    stop: &AtomicBool,
) -> Result<Option<Resume>> {
    // A local model: which one, and loading it now; a server that does not answer ends the
    // meeting at once with a sentence that says how to fix it.
    let config = crate::local_model::resolve(&setup.config)?;
    crate::local_model::warm_up(&config);
    crate::material::refresh(&config);
    let resume = setup.resume;
    let started = resume.as_ref().map_or_else(now, |r| r.started);
    let shared = Arc::new(Shared {
        sink: sink.clone(),
        status: Mutex::new(MeetingStatus {
            agent: "starting".into(),
            system_audio: if config.meeting_system_audio {
                "on"
            } else {
                "off"
            }
            .into(),
            ..MeetingStatus::default()
        }),
        turns: Mutex::new(VecDeque::new()),
        cards: AtomicUsize::new(resume.as_ref().map_or(0, |r| r.cards)),
        transcript: Mutex::new(match &resume {
            Some(r) => Transcript::reopen(&r.transcript, now()),
            None => Transcript::create(
                &setup.folder,
                started,
                (config.meeting_system_audio || setup.replay.is_some())
                    && crate::speakers::installed(&crate::speakers::bundle()),
            ),
        }),
        draft: Mutex::new(Draft {
            text: String::new(),
            ids: Vec::new(),
        }),
        highlights: Mutex::new(
            resume
                .as_ref()
                .map(|r| r.highlights.clone())
                .unwrap_or_default(),
        ),
        stopping: AtomicBool::new(false),
        session: Mutex::new(resume.as_ref().and_then(|r| r.session.clone())),
        config: config.clone(),
        brief: Mutex::new(None),
        note: Mutex::new(String::new()),
        shown: Mutex::new(Vec::new()),
    });
    shared.status(|_| {});

    // The agent first: it takes a few seconds to connect its tools, the audio is quick. Going
    // on, it is the agent of before, which knows the meeting so far.
    let session = shared.session.lock().unwrap().clone();
    let mut agent = if config.local_meeting() {
        // No Claude Code: the briefing's live context is all the local model knows.
        let ready = {
            let mut slot = setup.brief.lock().unwrap();
            let ready = slot.ready().cloned();
            if ready.is_some() {
                slot.given = true;
            }
            ready
        };
        if let Some(b) = &ready {
            shared.transcript.lock().unwrap().brief(b);
        }
        let agent =
            local::LocalAgent::start(&config, shared.clone(), ready.as_ref().map(live_context));
        shared.turns.lock().unwrap().push_back(Turn::Warmup);
        agent.send(&local_start())?;
        Some(Agent::Local(agent))
    } else {
        // Claude, lean (`live.rs`): the briefing is in its system prompt, so it comes first.
        let ready = {
            let mut slot = setup.brief.lock().unwrap();
            let ready = slot.ready().cloned();
            if ready.is_some() {
                slot.given = true;
            }
            ready
        };
        if let Some(b) = &ready
            && session.is_none()
        {
            shared.transcript.lock().unwrap().brief(b);
        }
        *shared.brief.lock().unwrap() = ready.clone();
        let note = setup.brief.lock().unwrap().note.clone();
        let system = live::system_prompt(&config, ready.as_ref(), &note);
        if session.is_none() {
            shared.transcript.lock().unwrap().note(&note);
        }
        *shared.note.lock().unwrap() = note;
        match ClaudeAgent::start(&config, shared.clone(), session.as_deref(), &system) {
            Ok(mut agent) => {
                if session.is_none() {
                    // Loads the system prompt into the cache before anyone speaks.
                    shared.turns.lock().unwrap().push_back(Turn::Warmup);
                    agent.send(&local_start())?;
                }
                Some(Agent::Claude(agent))
            }
            Err(e) => {
                shared.status(|s| {
                    s.agent = "problem".into();
                    s.problem = format!("{e:#}");
                });
                None
            }
        }
    };

    let (model_dir, fallback) = asr::resolve(&config.model);
    if let Some(note) = fallback {
        eprintln!("souffleur: {note}");
    }
    let mut asr = Asr::load(&model_dir)?;
    asr.set_language(&config.language);
    let vocabulary = config.meeting_vocabulary();
    asr.set_boost(
        &vocabulary,
        config.boost_vocabulary.then_some(config.boost_weight),
    );
    let corrector = Corrector::load(&setup.replacements, &vocabulary);

    let replay = setup.replay.is_some();
    let mut system = None;
    let mut others = None;
    let recorder = match &setup.replay {
        Some(path) => {
            let clip = crate::audio::read_wav(path)?;
            let mut source = Source::new("others", clip.rate, now());
            source.voices = Voices::load(resume.as_ref().and_then(|r| r.speakers.clone()));
            others = Some(source);
            system = Some(Others::Replay(Replay {
                samples: clip.samples,
                rate: clip.rate,
                pos: 0,
                started: Instant::now(),
            }));
            None
        }
        None => {
            let (recorder, name) = Recorder::start_named(&config.meeting_microphone)?;
            eprintln!("souffleur: microphone {name}");
            Some(recorder)
        }
    };
    let rate = recorder.as_ref().map_or(MODEL_RATE, |r| r.take().rate);
    let mut mic = Source::new("me", rate, now());
    if config.meeting_system_audio && !replay {
        match crate::platform::system_audio::SystemAudio::start() {
            Ok(s) => {
                let mut source = Source::new("others", s.rate, now());
                source.voices = Voices::load(resume.as_ref().and_then(|r| r.speakers.clone()));
                others = Some(source);
                system = Some(Others::Tap(s));
            }
            Err(e) => {
                eprintln!("souffleur: system audio: {e:#}");
                shared.status(|s| {
                    s.system_audio = "problem".into();
                    s.problem =
                        format!("{}: {e:#}", crate::text::pick("Systemton", "System audio"));
                });
            }
        }
    }

    let mut lines = Lines {
        next: resume.as_ref().map_or(0, |r| r.lines),
        unsent: Vec::new(),
        last_final: Instant::now(),
        others: VecDeque::new(),
        log: Vec::new(),
    };
    // The Claude agent's rolling window (`live.rs`): the summary of log[..summarized], one being
    // written (its end index and the answer), and when the conversation started.
    let mut window = Window {
        summary: String::new(),
        summarized: 0,
        writing: None,
        since: Instant::now(),
        brief: false,
        due: false,
    };
    let mut status_at = Instant::now();
    let mut system_heard = false;
    let mut silent_since = Instant::now();
    // A replay ends once the recording is through and the agent has answered it.
    let mut replayed: Option<Instant> = None;
    while !stop.load(Ordering::SeqCst) {
        std::thread::sleep(TICK);
        if let Some(recorder) = &recorder {
            let clip: Clip = recorder.take();
            for segment in mic.cut.push(&clip.samples) {
                finish(&mut mic, segment, &mut asr, &corrector, &shared, &mut lines);
            }
        }
        if let (Some(sys), Some(src)) = (&mut system, &mut others) {
            let samples = sys.take();
            if samples.iter().any(|s| *s != 0.0) {
                system_heard = true;
            }
            for segment in src.cut.push(&samples) {
                finish(src, segment, &mut asr, &corrector, &shared, &mut lines);
            }
            if sys.ended() {
                system = None;
                if replay {
                    if let Some(segment) = src.cut.flush() {
                        finish(src, segment, &mut asr, &corrector, &shared, &mut lines);
                    }
                    replayed = Some(Instant::now());
                    // The rest goes now, not after a pause.
                    lines.last_final = Instant::now() - FEED_LONG_PAUSE;
                } else {
                    shared.status(|s| s.system_audio = "problem".into());
                }
            }
        }
        if let Some(at) = replayed
            && ((lines.unsent.is_empty() && !shared.busy()) || at.elapsed().as_secs() > 120)
        {
            break;
        }
        for src in [Some(&mut mic), others.as_mut()].into_iter().flatten() {
            live(src, &mut asr, &corrector, &shared, &mut lines);
        }

        // Questions typed in the panel go at once (they queue behind a running turn).
        while let Ok(question) = asked.try_recv() {
            let Some(agent) = &mut agent else { break };
            let card = shared.cards.fetch_add(1, Ordering::SeqCst);
            let at = now();
            shared.card(MeetingCard {
                id: card,
                at,
                title: String::new(),
                body: String::new(),
                question: Some(question.clone()),
                pending: true,
            });
            let mut message = std::mem::take(&mut lines.unsent).join("\n");
            if !message.is_empty() {
                message.push_str("\n\n");
            }
            message.push_str(&format!("[Frage] {question}"));
            lines.log.push((now(), message.clone()));
            shared
                .turns
                .lock()
                .unwrap()
                .push_back(Turn::Ask { card, question, at });
            agent.send(&message)?;
            shared.status(|s| s.agent = "thinking".into());
        }

        // A briefing that got ready while the meeting runs: once, when the agent is free.
        if let Some(agent) = &mut agent
            && !shared.busy()
        {
            let ready = {
                let mut slot = setup.brief.lock().unwrap();
                match slot.ready().cloned() {
                    Some(b) if !slot.given => {
                        slot.given = true;
                        Some(b)
                    }
                    _ => None,
                }
            };
            if let Some(b) = ready {
                shared.transcript.lock().unwrap().brief(&b);
                *shared.brief.lock().unwrap() = Some(b.clone());
                if matches!(agent, Agent::Local(_)) {
                    shared.turns.lock().unwrap().push_back(Turn::Brief);
                    agent.brief(&b)?;
                } else {
                    // A fresh conversation with the briefing in its system prompt.
                    window.brief = true;
                }
            }
        }

        // The Claude agent's window: past `rotate_every`, the lines older than `window` go into
        // the summary (in the background), then a fresh conversation takes over.
        if matches!(agent, Some(Agent::Claude(_)))
            && let Some(next) = window.step(&config, &lines.log, shared.busy())
        {
            let note = setup.brief.lock().unwrap().note.clone();
            let system = live::system_prompt(&config, shared.brief.lock().unwrap().as_ref(), &note);
            *shared.note.lock().unwrap() = note;
            match ClaudeAgent::start(&config, shared.clone(), None, &system) {
                Ok(mut fresh) => {
                    let recap = live::recap(
                        started,
                        &window.summary,
                        &shared.highlights.lock().unwrap(),
                        &shared.shown.lock().unwrap(),
                        &next,
                    );
                    let with = match shared.brief.lock().unwrap().as_ref() {
                        Some(b) if b.quick => "quick briefing",
                        Some(_) => "briefing",
                        None => "no briefing",
                    };
                    eprintln!(
                        "souffleur: a fresh conversation takes over at {:.1} s ({} characters of \
                         recap, {with})",
                        now() - started,
                        recap.len()
                    );
                    shared.turns.lock().unwrap().push_back(Turn::Brief);
                    fresh.send(&recap)?;
                    // The old one goes now; its end is no problem.
                    agent = Some(Agent::Claude(fresh));
                }
                Err(e) => eprintln!("souffleur: fresh conversation: {e:#}"),
            }
        }

        // Said lines go once the agent is free and someone paused (or asked something).
        if let Some(agent) = &mut agent
            && !lines.unsent.is_empty()
            && !shared.busy()
        {
            let words: usize = lines
                .unsent
                .iter()
                .map(|l| l.split_whitespace().count())
                .sum();
            let asked = lines
                .unsent
                .last()
                .is_some_and(|l| l.trim_end().ends_with('?'));
            if feed_now(words, asked, lines.last_final.elapsed()) {
                let message = std::mem::take(&mut lines.unsent).join("\n");
                lines.log.push((now(), message.clone()));
                shared.turns.lock().unwrap().push_back(Turn::Listen);
                agent.send(&message)?;
                shared.status(|s| s.agent = "thinking".into());
            }
        }

        if status_at.elapsed() >= STATUS_EVERY {
            status_at = Instant::now();
            if system_heard {
                silent_since = Instant::now();
            }
            let mic_db = mic.cut.level_db();
            let system_db = others.as_ref().map(|o| o.cut.level_db());
            let silent =
                system.is_some() && !system_heard && silent_since.elapsed().as_secs() >= 20;
            shared.status(|s| {
                s.mic_db = Some(mic_db);
                s.system_db = system_db;
                if system.is_some() {
                    s.system_audio = if silent { "silent" } else { "on" }.into();
                }
            });
        }
    }

    // Ending, at once: the panel says so while the last words and the final pass take their time.
    shared.status(|s| {
        s.ending = true;
        s.activity = crate::text::pick("Wird beendet", "Ending").into();
        s.mic_db = None;
        s.system_db = None;
    });
    // The last words still count.
    if let Some(segment) = mic.cut.flush() {
        finish(&mut mic, segment, &mut asr, &corrector, &shared, &mut lines);
    }
    if let Some(src) = &mut others
        && let Some(segment) = src.cut.flush()
    {
        finish(src, segment, &mut asr, &corrector, &shared, &mut lines);
    }
    shared.stopping.store(true, Ordering::SeqCst);
    drop(agent);
    shared.status(|s| {
        s.agent = "off".into();
        s.activity = String::new();
        s.mic_db = None;
        s.system_db = None;
    });
    let mut list = shared.highlights.lock().unwrap().clone();
    let path = shared.transcript.lock().unwrap().path.clone();
    let said = lines.next > resume.as_ref().map_or(0, |r| r.lines);
    if said {
        shared.status(|s| {
            s.agent = "thinking".into();
            s.activity =
                crate::text::pick("Das Wichtigste zum Schluss", "Key facts at the end").into();
        });
        let transcript = std::fs::read_to_string(&path).unwrap_or_default();
        match final_highlights(&config, &transcript, &list) {
            Ok(Some(last)) => {
                list = last;
                shared.highlights(list.clone());
            }
            Ok(None) => eprintln!("souffleur: nothing to keep at the end"),
            Err(e) => eprintln!("souffleur: key facts at the end: {e:#}"),
        }
        if WRITE_SUMMARY.load(Ordering::SeqCst) {
            shared.status(|s| {
                s.activity = crate::text::pick("Protokoll", "Minutes").into();
            });
            match summary(&config, &transcript) {
                Ok(Some(text)) => {
                    match save_summary(&path, &text) {
                        Ok(saved) => eprintln!("souffleur: minutes in {}", saved.display()),
                        Err(e) => eprintln!("souffleur: minutes not saved: {e:#}"),
                    }
                    sink(Update::Summary(text));
                }
                Ok(None) => eprintln!("souffleur: no minutes, nothing worth writing down"),
                Err(e) => eprintln!("souffleur: minutes: {e:#}"),
            }
        }
        let souffleur = crate::profile::current().souffleur.clone();
        if !souffleur.follow_up_prompt.trim().is_empty() && !souffleur.follow_up_tools.is_empty() {
            shared.status(|s| {
                s.activity = crate::text::pick("Nachbereitung", "Follow-up").into();
            });
            let given = setup.brief.lock().unwrap().ready().cloned();
            match brief::follow_up(&config, &transcript, given.as_ref(), &list) {
                Ok(proposals) => {
                    eprintln!("souffleur: {} proposals", proposals.len());
                    sink(Update::Proposals(proposals));
                }
                Err(e) => eprintln!("souffleur: follow-up: {e:#}"),
            }
        }
        shared.status(|s| {
            s.agent = "off".into();
            s.activity = String::new();
        });
    }
    let (path, written) = {
        let mut transcript = shared.transcript.lock().unwrap();
        transcript.highlights(&list);
        let written = transcript.file.take().is_some();
        (transcript.path.clone(), written)
    };
    eprintln!("souffleur: ended after {:.0} min", (now() - started) / 60.0);
    // Self-corrections out of the saved transcript, once, now that nothing is listening.
    let model = config.correct_model.clone();
    let tidy_path = path.clone();
    let tidying = std::thread::Builder::new()
        .name("souffleur-tidy".into())
        .spawn(move || tidy_transcript(&tidy_path, &model));
    if let Ok(t) = tidying {
        if replay {
            // Replays (`dictate souffleur x.wav`) end the process right after: wait for it there.
            let _ = t.join();
        } else {
            *TIDYING.lock().unwrap() = Some(t);
        }
    }
    let session = shared.session.lock().unwrap().clone();
    Ok(written.then(|| Resume {
        transcript: path,
        session,
        highlights: list,
        lines: lines.next,
        cards: shared.cards.load(Ordering::SeqCst),
        started,
        speakers: others
            .and_then(|o| o.voices)
            .map(|v| v.speakers)
            .or_else(|| resume.and_then(|r| r.speakers)),
    }))
}

/// `dictate souffleur speakers <wav>`: the recording cut into utterances as the Souffleur cuts
/// the Mac's sound, each labelled "Sprecher N" by the speaker model, not in real time and without
/// transcription or agent. Prints one line per utterance with the time the embedding took; with
/// `truth` (`start<TAB>end<TAB>speaker` per line) also how often two people got one number
/// ("merged") and one person several ("split").
pub fn label_recording(file: &Path, truth: Option<&Path>, mut speakers: Speakers) -> Result<()> {
    let bundle = crate::speakers::bundle();
    ensure!(
        crate::speakers::installed(&bundle),
        "no speaker model: dictate model download {}",
        crate::speakers::MODEL
    );
    let truth = match truth {
        Some(path) => crate::speakers::parse_truth(&std::fs::read_to_string(path)?),
        None => Vec::new(),
    };
    let clip = crate::audio::read_wav(file)?;
    let started = Instant::now();
    let mut embedder = Embedder::load(&bundle)?;
    eprintln!(
        "speaker model loaded in {} ms",
        started.elapsed().as_millis()
    );
    let mut cut = Segmenter::new(clip.rate, 0.0);
    let mut segments = Vec::new();
    for chunk in clip.samples.chunks((clip.rate / 10) as usize) {
        segments.extend(cut.push(chunk));
    }
    segments.extend(cut.flush());
    let (mut times, mut pairs, mut unlabelled) = (Vec::new(), Vec::new(), 0);
    for segment in &segments {
        let samples = to_model(&segment.samples, clip.rate);
        let t = Instant::now();
        let embedding = embedder.embed(&samples)?;
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        times.push(ms);
        let real = crate::speakers::who_spoke(&truth, segment.start, segment.end);
        let Some(assigned) = speakers.assign(&embedding, segment.speech_seconds) else {
            println!(
                "{:7.1}–{:<7.1} {:>4.1} s speech  Andere            {ms:4.0} ms{}",
                segment.start,
                segment.end,
                segment.speech_seconds,
                real.map(|r| format!("  ({r})")).unwrap_or_default()
            );
            unlabelled += 1;
            continue;
        };
        if let Some(real) = real {
            pairs.push((real.to_string(), assigned.speaker));
        }
        println!(
            "{:7.1}–{:<7.1} {:>4.1} s speech  Sprecher {:<2} {:>5} {:4.0} ms{}",
            segment.start,
            segment.end,
            segment.speech_seconds,
            assigned.speaker,
            if assigned.new {
                "new".to_string()
            } else {
                format!("{:.2}", assigned.similarity)
            },
            ms,
            real.map(|r| format!("  ({r})")).unwrap_or_default()
        );
    }
    times.sort_by(f64::total_cmp);
    if let (Some(median), Some(max)) = (times.get(times.len() / 2), times.last()) {
        println!(
            "{} utterances ({unlabelled} \"Andere\": too short or a first odd one), {} voices; embedding median {median:.0} ms, max {max:.0} ms; helper {} MB",
            segments.len(),
            speakers.count(),
            embedder
                .memory_mb()
                .map_or("?".into(), |m| format!("{m:.0}"))
        );
    }
    if !pairs.is_empty() {
        let score = crate::speakers::score(&pairs);
        println!(
            "against the truth: {} speakers, {} numbers; of {} numbered utterances {} under another's number, {} extra numbers",
            score.speakers, score.labels, score.utterances, score.merged, score.split
        );
    }
    Ok(())
}

/// Now, for the agent: "Donnerstag, 12.11.2026, 11:05 (UTC+01:00)".
pub(crate) fn when(unix: f64) -> String {
    let (y, mo, d, h, mi) = local(unix);
    let days = days_from_civil(y, mo, d);
    let weekday = crate::text::pick(
        [
            "Donnerstag",
            "Freitag",
            "Samstag",
            "Sonntag",
            "Montag",
            "Dienstag",
            "Mittwoch",
        ],
        [
            "Thursday",
            "Friday",
            "Saturday",
            "Sunday",
            "Monday",
            "Tuesday",
            "Wednesday",
        ],
    )[days.rem_euclid(7) as usize];
    // The local clock minus UTC, to the minute.
    let local_secs = days * 86400 + i64::from(h) * 3600 + i64::from(mi) * 60;
    let offset = (local_secs - (unix as i64 - (unix as i64).rem_euclid(60))) / 60;
    let sign = if offset < 0 { '-' } else { '+' };
    format!(
        "{weekday}, {d:02}.{mo:02}.{y}, {h:02}:{mi:02} (UTC{sign}{:02}:{:02})",
        offset.abs() / 60,
        offset.abs() % 60
    )
}

/// Days since 1970-01-01 (a Thursday) of a date in the proleptic Gregorian calendar.
fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = i64::from(y) - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// The final "Das Wichtigste" over the whole transcript (lines, cards, the list so far): one
/// `claude -p` without tools. `None` when the agent finds nothing worth keeping.
fn final_highlights(
    config: &Config,
    transcript: &str,
    list: &[String],
) -> Result<Option<Vec<String>>> {
    let language = crate::text::pick("German", "English");
    let mut input = crate::prompts::get("meeting_final", FINAL_PROMPT)
        .replace("{language}", language)
        .replace("{highlights}", highlights_heading());
    input.push_str("\n<transcript>\n");
    input.push_str(transcript.trim());
    input.push_str("\n</transcript>\n");
    if !list.is_empty() {
        input.push_str("\nPinned during the meeting:\n");
        for l in list {
            input.push_str(&format!("- {l}\n"));
        }
    }
    let out = ask_without_tools(config, input)?;
    Ok(final_list(&out))
}

/// One `claude -p` without tools on `input` (the final passes), or the local model when the
/// meeting ran on it: its answer, at most FINAL_TIMEOUT (LOCAL_FINAL_TIMEOUT locally).
pub(crate) fn ask_without_tools(config: &Config, input: String) -> Result<String> {
    if config.local_meeting() {
        return crate::local_model::ask(config, &input, 1500, LOCAL_FINAL_TIMEOUT);
    }
    let binary = claude_binary().context("Claude Code not found")?;
    let mut child = Command::new(&binary)
        .args(["-p", "--output-format", "text", "--no-session-persistence"])
        .args(live::bare_args())
        .args(["--model", config.claude_model()])
        .current_dir(live::folder())
        .env("PATH", agent_path())
        .env("MAX_THINKING_TOKENS", "0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("start {}", binary.display()))?;
    let mut stdin = child.stdin.take().context("claude stdin")?;
    std::thread::spawn(move || {
        let _ = stdin.write_all(input.as_bytes());
    });
    let mut stdout = child.stdout.take().context("claude stdout")?;
    let reader = std::thread::spawn(move || {
        let mut out = String::new();
        let _ = stdout.read_to_string(&mut out);
        out
    });
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if started.elapsed() > FINAL_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            bail!("no answer within {} s", FINAL_TIMEOUT.as_secs());
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    let out = reader.join().unwrap_or_default();
    ensure!(
        status.success(),
        "claude: {}",
        out.lines().last().unwrap_or("failed")
    );
    Ok(out)
}

/// The minutes of the meeting (`meeting-summary-prompt.txt`); None when it had nothing to keep.
fn summary(config: &Config, transcript: &str) -> Result<Option<String>> {
    let (title, topics, decisions, tasks, open) = crate::text::pick(
        ("Protokoll", "Themen", "Entscheidungen", "Aufgaben", "Offen"),
        ("Minutes", "Topics", "Decisions", "Tasks", "Open"),
    );
    let mut input = crate::prompts::get("summary", SUMMARY_PROMPT)
        .replace("{language}", crate::text::pick("German", "English"))
        .replace("{title}", title)
        .replace("{topics}", topics)
        .replace("{decisions}", decisions)
        .replace("{tasks}", tasks)
        .replace("{open}", open);
    input.push_str("\n<transcript>\n");
    input.push_str(without_closing_highlights(transcript).trim());
    input.push_str("\n</transcript>\n");
    Ok(summary_text(&ask_without_tools(config, input)?))
}

/// The summary pass's answer, trimmed; None for "-" or nothing.
fn summary_text(answer: &str) -> Option<String> {
    let text = answer.trim();
    (!text.is_empty() && text != "-").then(|| text.to_string())
}

/// Where a meeting's minutes go: `Protokolle/` beside its transcript, same name (the folder is
/// not listed as meetings).
pub fn summary_path(transcript: &Path) -> PathBuf {
    let dir = transcript.parent().unwrap_or(Path::new("."));
    dir.join(crate::text::pick("Protokolle", "Minutes"))
        .join(transcript.file_name().unwrap_or_default())
}

fn save_summary(transcript: &Path, text: &str) -> Result<PathBuf> {
    let path = summary_path(transcript);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let name = transcript
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    std::fs::write(&path, format!("# {name}\n\n{}\n", text.trim()))?;
    Ok(path)
}

/// The final pass's answer: the list under the heading, `None` for "-" or no list.
fn final_list(answer: &str) -> Option<Vec<String>> {
    highlights(cards(answer)).1.filter(|l| !l.is_empty())
}

/// Refreshes the line of the utterance being spoken.
fn live(
    src: &mut Source,
    asr: &mut Asr,
    corrector: &Corrector,
    shared: &Shared,
    lines: &mut Lines,
) {
    if src.live_at.elapsed() < LIVE_EVERY {
        return;
    }
    let rate = src.cut.rate();
    let Some((start, samples)) = src.cut.open(0.8) else {
        return;
    };
    src.live_at = Instant::now();
    let text = match asr.transcribe_live(to_model(samples, rate)) {
        Ok(text) => crate::correct::drop_filler_words(&corrector.apply(&text)),
        Err(e) => {
            eprintln!("souffleur: live: {e:#}");
            return;
        }
    };
    if text.is_empty() || text == src.live_text {
        return;
    }
    src.live_text = text.clone();
    let id = *src.line.get_or_insert_with(|| {
        lines.next += 1;
        lines.next - 1
    });
    (shared.sink)(Update::Line(MeetingLine {
        id,
        who: src.who.into(),
        speaker: None,
        at: start,
        text,
        live: true,
    }));
}

/// An utterance ended: its final line, unless it is noise or the speakers' echo.
fn finish(
    src: &mut Source,
    segment: Segment,
    asr: &mut Asr,
    corrector: &Corrector,
    shared: &Shared,
    lines: &mut Lines,
) {
    let line = src.line.take();
    src.live_text.clear();
    let samples = to_model(&segment.samples, src.cut.rate());
    let text = match asr.transcribe(samples.clone()) {
        Ok(text) => crate::correct::drop_filler_words(&corrector.apply(&text)),
        Err(e) => {
            eprintln!("souffleur: transcribe: {e:#}");
            String::new()
        }
    };
    while lines
        .others
        .front()
        .is_some_and(|(end, _)| *end < segment.start - 5.0)
    {
        lines.others.pop_front();
    }
    let echo = src.who == "me" && {
        let recent: Vec<&str> = lines.others.iter().map(|(_, t)| t.as_str()).collect();
        is_echo(&text, &recent)
    };
    if echo {
        eprintln!("souffleur: dropped an echo of the speakers");
    }
    if is_noise(&text, segment.speech_seconds) || echo {
        // A line shown live goes away again (empty text = removed).
        if let Some(id) = line {
            (shared.sink)(Update::Line(MeetingLine {
                id,
                who: src.who.into(),
                speaker: None,
                at: segment.start,
                text: String::new(),
                live: false,
            }));
        }
        return;
    }
    let id = line.unwrap_or_else(|| {
        lines.next += 1;
        lines.next - 1
    });
    let speaker = src
        .voices
        .as_mut()
        .and_then(|v| v.speaker(&samples, segment.speech_seconds));
    let line = MeetingLine {
        id,
        who: src.who.into(),
        speaker,
        at: segment.start,
        text: text.clone(),
        live: false,
    };
    shared.transcript.lock().unwrap().line(&line);
    (shared.sink)(Update::Line(line));
    if src.who == "others" {
        lines.others.push_back((segment.end, text.clone()));
    }
    lines.unsent.push(format!(
        "[{} {}] {text}",
        who_label(src.who, speaker),
        clock(segment.start)
    ));
    lines.last_final = Instant::now();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minutes_go_beside_the_transcript_and_are_not_a_meeting() {
        assert_eq!(summary_text("  -  "), None);
        assert_eq!(summary_text(""), None);
        assert_eq!(
            summary_text("\n## Themen\n**Budget** war offen.\n").as_deref(),
            Some("## Themen\n**Budget** war offen.")
        );
        let dir = std::env::temp_dir().join(format!("dictate-minutes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let transcript = dir.join("2026-12-08 1000.md");
        std::fs::write(&transcript, "# Meeting\n\n**10:00 Ich:** Hallo.\n").unwrap();
        let saved = save_summary(&transcript, "## Themen\n**Budget** war offen.").unwrap();
        assert_eq!(saved, summary_path(&transcript));
        assert_eq!(saved.file_name(), transcript.file_name());
        let text = std::fs::read_to_string(&saved).unwrap();
        assert!(text.starts_with("# 2026-12-08 1000\n\n## Themen"));
        assert_eq!(saved_names(&dir), ["2026-12-08 1000"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn saved_names(dir: &Path) -> Vec<String> {
        saved(dir).into_iter().map(|s| s.name).collect()
    }

    #[test]
    fn tidying_a_transcript_touches_only_spoken_lines() {
        let text = "# Meeting 03.11.2026 15:18\n\n**15:18 Andere:** Wir treffen uns um drei, nein, um fünf.\n\n> **Souffleur 15:18:** Termin\n> um drei, nein\n\n**15:19 Ich:** Gut so.\n\n## Das Wichtigste\n\n- um drei, nein\n";
        let (out, changed) = tidy_lines(text, |lines| {
            assert_eq!(
                lines,
                ["Wir treffen uns um drei, nein, um fünf.", "Gut so."]
            );
            vec!["Wir treffen uns um fünf.".into(), "Gut so.".into()]
        });
        assert_eq!(changed, 1);
        assert_eq!(
            out,
            text.replace(
                "**15:18 Andere:** Wir treffen uns um drei, nein, um fünf.",
                "**15:18 Andere:** Wir treffen uns um fünf."
            )
        );
        // A clean that loses lines changes nothing.
        assert_eq!(tidy_lines(text, |_| vec![]).1, 0);
    }

    fn tone(seconds: f32, amplitude: f32, rate: u32) -> Vec<f32> {
        (0..(seconds * rate as f32) as usize)
            .map(|i| amplitude * (i as f32 * 220.0 * std::f32::consts::TAU / rate as f32).sin())
            .collect()
    }

    fn noise(seconds: f32, amplitude: f32, rate: u32) -> Vec<f32> {
        // Deterministic hiss.
        let mut x: u32 = 12345;
        (0..(seconds * rate as f32) as usize)
            .map(|_| {
                x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
                amplitude * ((x >> 16) as f32 / 32768.0 - 1.0)
            })
            .collect()
    }

    #[test]
    fn das_wichtigste_is_no_card() {
        let answer = "## Nordlicht AG: Stand\n- Phase PoC\n\n## Das Wichtigste\n- Termin **5.11., 16 Uhr**\n* Kontakt: Vogt\n\n";
        let (cards, list) = highlights(cards(answer));
        assert_eq!(
            cards,
            vec![("Nordlicht AG: Stand".into(), "- Phase PoC".into())]
        );
        assert_eq!(
            list,
            Some(vec![
                "Termin **5.11., 16 Uhr**".into(),
                "Kontakt: Vogt".into()
            ])
        );
        let (cards, list) = highlights(super::cards("## Nur eine Karte\nText"));
        assert_eq!(cards.len(), 1);
        assert_eq!(list, None);
        // Only the list, no card: a turn that just updates it.
        let (cards, list) = highlights(super::cards("## Das Wichtigste:\n- A"));
        assert!(cards.is_empty());
        assert_eq!(list, Some(vec!["A".into()]));
    }

    #[test]
    fn key_facts_in_english_too() {
        let (cards, list) = highlights(cards(
            "## Northwind: status\n- PoC\n\n## Key facts\n- Next call **Nov 5**\n",
        ));
        assert_eq!(cards.len(), 1);
        assert_eq!(list, Some(vec!["Next call **Nov 5**".into()]));
        let (cards, list) = highlights(super::cards("## Key Facts:\n- A"));
        assert!(cards.is_empty());
        assert_eq!(list, Some(vec!["A".into()]));
        let saved = "# Meeting\n\n**13:29 Andere:** Hallo\n\n## Key facts\n\n- A\n";
        assert!(answers_only(saved).ends_with("## Key facts\n\n- A\n"));
    }

    const SAVED: &str = "# Meeting 03.11.2026 13:28\n\nMitschrift des Souffleurs (Dictate). Ich = Mikrofon, Andere = Ton des Macs.\n\n\
**13:29 Andere:** Wir wollten über Nordlicht sprechen.\n\n\
> **Souffleur 13:29:** Nordlicht AG: Stand\n> - PoC Prognosen\n\n\
**13:31 Ich:** Wer ist Ansprechpartner?\n\n\
> **Frage 13:31:** was ist die mail\n>\n> **Souffleur 13:31:** Mail Vogt\n> - j.vogt@nordlicht.example\n\n\
## Das Wichtigste\n\n- Termin 5.11.\n\n";

    #[test]
    fn summarizes_a_saved_meeting() {
        let s = summarize(PathBuf::from("x.md"), "2026-11-03 13-28".into(), SAVED);
        assert_eq!(s.lines, 2);
        assert_eq!(s.answers, 2);
        assert_eq!(s.span, Some(("13:29".into(), "13:31".into())));
        assert_eq!(s.topic, "Nordlicht AG: Stand");
    }

    #[test]
    fn answers_only_drops_the_transcript() {
        let out = answers_only(SAVED);
        assert!(out.starts_with("# Meeting 03.11.2026 13:28\n\n> **Souffleur 13:29:**"));
        assert!(!out.contains("Andere:"));
        assert!(!out.contains("Ich:"));
        assert!(out.contains("> **Frage 13:31:** was ist die mail"));
        assert!(out.ends_with("## Das Wichtigste\n\n- Termin 5.11.\n"));
        assert!(!out.contains("\n\n\n"));
    }

    #[test]
    fn cuts_utterances_at_pauses() {
        let rate = 48_000;
        let mut cut = Segmenter::new(rate, 1000.0);
        let mut audio = noise(1.0, 0.001, rate);
        audio.extend(tone(1.5, 0.2, rate));
        audio.extend(noise(1.0, 0.001, rate));
        audio.extend(tone(0.8, 0.2, rate));
        audio.extend(noise(1.0, 0.001, rate));
        let mut segments = Vec::new();
        // In uneven pieces, like the microphone delivers them.
        for piece in audio.chunks(4801) {
            segments.extend(cut.push(piece));
        }
        assert_eq!(segments.len(), 2);
        let first = &segments[0];
        assert!((first.start - 1000.7).abs() < 0.05, "start {}", first.start);
        let length = first.end - first.start;
        assert!((1.7..2.2).contains(&length), "length {length}");
        assert!((first.speech_seconds - 1.5).abs() < 0.1);
        assert!((segments[1].start - (1000.0 + 3.5 - 0.3)).abs() < 0.05);
        assert!(cut.level_db() < -55.0);
    }

    #[test]
    fn clicks_are_no_utterance_and_silence_is_quiet() {
        let rate = 16_000;
        let mut cut = Segmenter::new(rate, 0.0);
        let mut audio = vec![0.0; rate as usize];
        audio.extend(tone(0.1, 0.5, rate));
        audio.extend(vec![0.0; rate as usize * 2]);
        assert!(cut.push(&audio).is_empty());
        assert!(cut.flush().is_none());
        assert_eq!(cut.level_db(), -120.0);
    }

    #[test]
    fn long_speech_is_cut_and_open_shows_it() {
        let rate = 16_000;
        let mut cut = Segmenter::new(rate, 0.0);
        let mut found = cut.push(&tone(2.0, 0.2, rate));
        assert!(found.is_empty());
        let (start, samples) = cut.open(1.0).unwrap();
        assert!(start < 0.1 && samples.len() > rate as usize);
        found.extend(cut.push(&tone(29.0, 0.2, rate)));
        assert_eq!(found.len(), 1, "hard cut at 30 s");
        assert!(cut.flush().is_some(), "the rest is closed at the end");
    }

    #[test]
    fn labels_for_me_the_speakers_and_the_others() {
        assert_eq!(who_label("me", None), "Ich");
        assert_eq!(who_label("me", Some(2)), "Ich");
        assert_eq!(who_label("others", Some(3)), "Sprecher 3");
        assert_eq!(who_label("others", None), "Andere");
    }

    /// The header says what the labels mean; lines carry the speaker's number, and the saved
    /// meeting reads back as before (`list` counts the lines whatever the label).
    #[test]
    fn transcript_with_speakers() {
        let dir = std::env::temp_dir().join(format!("dictate-speakers-md-{}", std::process::id()));
        let mut t = Transcript::create(&dir, 1_793_526_480.0, true);
        let line = |id, who: &str, speaker| MeetingLine {
            id,
            who: who.into(),
            speaker,
            at: 1_793_526_490.0,
            text: "Hallo zusammen.".into(),
            live: false,
        };
        t.line(&line(0, "others", Some(1)));
        t.line(&line(1, "me", None));
        t.line(&line(2, "others", None));
        let path = t.path.clone();
        drop(t);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("Sprecher 1, 2, … = die Stimmen im Ton des Macs"));
        assert!(text.contains(" Sprecher 1:** Hallo zusammen."));
        assert!(text.contains(" Ich:** Hallo zusammen."));
        assert!(text.contains(" Andere:** Hallo zusammen."));
        let saved = saved(&dir);
        assert_eq!(saved[0].lines, 3);
        let (_, tidied) = tidy_lines(&text, |l| {
            l.iter().map(|x| x.replace("Hallo ", "")).collect()
        });
        assert_eq!(tidied, 3, "tidying finds the speakers' lines too");
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(!legend(false).contains("Sprecher"));
    }

    #[test]
    fn echo_of_the_speakers() {
        assert!(is_echo(
            "wie weit ist Nordlicht mit dem Pilot",
            &["Wie weit ist eigentlich Nordlicht mit dem Pilot?"]
        ));
        assert!(!is_echo(
            "das schauen wir uns morgen an",
            &["Wie weit ist eigentlich Nordlicht mit dem Pilot?"]
        ));
        assert!(!is_echo("ja", &["nein"]));
        assert!(is_echo("Pilot", &["der Pilot"]));
        assert!(!is_echo("hallo", &[]));
    }

    #[test]
    fn noise_words() {
        assert!(is_noise("Thank you.", 0.5));
        assert!(!is_noise("Thank you.", 2.0));
        assert!(is_noise("…", 3.0));
        assert!(!is_noise("Nordlicht", 0.5));
    }

    #[test]
    fn answers_become_cards() {
        assert!(cards("-").is_empty());
        assert!(cards("  -\n").is_empty());
        assert!(cards("").is_empty());
        let found = cards(
            "## Nordlicht: Pilot läuft\n- seit 12.10.\n- [CRM](https://x)\n\n## **Offene Aufgabe**\nAngebot schicken\n",
        );
        assert_eq!(
            found,
            vec![
                (
                    "Nordlicht: Pilot läuft".to_string(),
                    "- seit 12.10.\n- [CRM](https://x)".to_string()
                ),
                ("Offene Aufgabe".to_string(), "Angebot schicken".to_string()),
            ]
        );
        assert_eq!(
            cards("## Das Wichtigste\n- a\n\n## \n"),
            vec![("Das Wichtigste".to_string(), "- a".to_string())]
        );
        assert_eq!(
            cards("Kein Treffer in Notion."),
            vec![(String::new(), "Kein Treffer in Notion.".to_string())]
        );
    }

    #[test]
    fn activities() {
        assert_eq!(
            activity("mcp__crm__get_account", &Value::Null),
            "Sucht im CRM"
        );
        assert_eq!(
            activity("mcp__claude_ai_Slack__slack_search_public", &Value::Null),
            "Sucht in Slack"
        );
        assert_eq!(
            activity("mcp__claude_ai_Google_Drive__search_files", &Value::Null),
            "Sucht in Drive"
        );
        assert_eq!(
            activity("Bash", &json!({"command": "gh pr list -R x"})),
            "Schaut auf GitHub"
        );
        assert_eq!(activity("Grep", &Value::Null), "Liest Dateien");
    }

    #[test]
    fn prompt_says_read_only_and_takes_extra_instructions() {
        let mut config = Config::default();
        assert!(prompt(&config).contains("READ ONLY"));
        assert!(prompt(&config).contains("Two sources feed it"));
        // In the UI language (German in tests), every placeholder filled.
        assert!(prompt(&config).contains("Answer format (German, Markdown)"));
        assert!(prompt(&config).contains("\n## Das Wichtigste\n"));
        assert!(
            !prompt(&config).contains("{highlights}") && !prompt(&config).contains("{language}")
        );
        config.meeting_instructions = "Antworte auf Englisch.".into();
        assert!(prompt(&config).ends_with("Antworte auf Englisch.\n"));
        assert!(
            !prompt(&config).contains("SOLISTIQ"),
            "the built-in profile is neutral"
        );
    }

    #[test]
    fn scraps_wait_for_more_words_or_a_longer_pause() {
        let pause = Duration::from_millis(1500);
        assert!(!feed_now(3, false, pause), "\"So\" alone waits");
        assert!(feed_now(3, true, Duration::ZERO), "a question goes at once");
        assert!(feed_now(15, false, pause));
        assert!(
            !feed_now(15, false, Duration::from_millis(500)),
            "still talking"
        );
        assert!(feed_now(45, false, Duration::ZERO), "a lot said");
        assert!(
            feed_now(3, false, Duration::from_secs(6)),
            "nothing more came"
        );
    }

    #[test]
    fn going_on_takes_the_closing_key_facts_off_the_transcript() {
        let head = "# Meeting 12.11.2026 11:05\n\n**11:05 Andere:** Hallo.\n\n";
        let text = format!("{head}## Das Wichtigste\n\n- Angebot bis **Freitag**\n\n");
        assert_eq!(without_closing_highlights(&text), head);
        assert_eq!(without_closing_highlights(head), head);
        // A card titled like the list, with lines after it, stays.
        let card = format!("{head}## Das Wichtigste\n\n**11:06 Ich:** Weiter.\n\n");
        assert_eq!(without_closing_highlights(&card), card);
    }

    #[test]
    fn the_agent_knows_the_day_and_the_offset() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2026, 11, 12), 20769);
        // 2026-11-12 10:05 UTC: the 12th in every time zone from UTC-10 to UTC+13.
        assert!(when(1_794_477_900.0).starts_with("Donnerstag, 12.11.2026, "));
        assert_eq!(days_from_civil(2024, 2, 29), 19782);
        let at = 1_762_941_900.0; // 2025-11-12 10:05 UTC
        let (_, _, _, h, _) = local(at);
        let text = when(at);
        assert!(text.contains(&format!("{h:02}:05 (UTC")), "{text}");
    }

    #[test]
    fn the_last_key_facts_come_from_the_final_answer() {
        assert_eq!(
            final_list(
                "## Das Wichtigste\n- Lieferung am Donnerstag\n- Angebot bis Freitag (Kai)\n"
            ),
            Some(vec![
                "Lieferung am Donnerstag".to_string(),
                "Angebot bis Freitag (Kai)".to_string()
            ])
        );
        assert_eq!(
            final_list("## Key facts\n- Pilot starts in May\n")
                .unwrap()
                .len(),
            1
        );
        assert_eq!(final_list("-"), None);
        assert_eq!(final_list("## Das Wichtigste\n"), None);
        assert!(
            !FINAL_PROMPT
                .replace("{highlights}", "x")
                .replace("{language}", "y")
                .contains('{')
        );
    }
}
