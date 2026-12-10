//! The Souffleur before and after a meeting, when the profile asks for it.
//!
//! - **Preparation** (`prepare_prompt`): one agent run with `prepare_model` and the meeting's
//!   read tools writes a briefing (`# title`, then `## section` blocks). It starts from the
//!   panel ("Vorbereiten") or by itself when a meeting starts without one; the meeting's agent
//!   gets it as context instead of looking the meeting up again.
//! - **Follow-up** (`follow_up_prompt`): after the meeting one tool-less run proposes what to
//!   record (a note, a task, a mail draft), as JSON. Nothing is written until the person applies
//!   a proposal; then a short run may use only the one tool the profile names for its kind.

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::Value;

use crate::config::Config;
use crate::meeting::{self, Sink, Update};
use crate::protocol::{MeetingBrief, MeetingBriefSection, MeetingProposal};

const PREPARE_PROMPT: &str = include_str!("meeting-prepare-prompt.txt");
const FOLLOW_UP_PROMPT: &str = include_str!("meeting-follow-up-prompt.txt");
const APPLY_PROMPT: &str = include_str!("meeting-apply-prompt.txt");
const LIVE_CONTEXT_PROMPT: &str = include_str!("meeting-live-context-prompt.txt");
const QUICK_PROMPT: &str = include_str!("meeting-quick-prompt.txt");
const NOTE_PROMPT: &str = include_str!("meeting-note-prompt.txt");
/// The quick briefing's model: the fastest; it reads a record or two and writes a few lines.
const QUICK_MODEL: &str = "haiku";
const QUICK_TIMEOUT: Duration = Duration::from_secs(45);
/// What the quick run answers when the words fit several records.
const CANDIDATES: &str = "CANDIDATES";
/// The line between the briefing and the live context for a meeting on the local model.
const LIVE_MARKER: &str = "=== LIVE CONTEXT ===";
/// The live context's size: with the local model's own prompt it stays under ~9k tokens.
const LIVE_WORDS: usize = 3500;
/// A preparation may read a few sources with a stronger model and thinking on.
const PREPARE_TIMEOUT: Duration = Duration::from_secs(150);
/// Writing the live context too takes a minute or two more.
const PREPARE_LOCAL_TIMEOUT: Duration = Duration::from_secs(300);
const FOLLOW_UP_TIMEOUT: Duration = Duration::from_secs(120);
const APPLY_TIMEOUT: Duration = Duration::from_secs(90);

/// The briefing as the app keeps it, shared with the running meeting.
#[derive(Debug, Default)]
pub struct Slot {
    pub brief: Option<MeetingBrief>,
    /// A meeting's agent has it already (its first turn or a "[Vorbereitung]" message).
    pub given: bool,
    /// Bumped when the briefing is thrown away: a preparation still running then writes nothing.
    pub generation: u64,
    /// Made ahead for a calendar meeting starting then (unix seconds, `agenda.rs`); `None`: asked
    /// for by the person.
    pub planned: Option<f64>,
    /// The person's note on the meeting ("Mit wem? Worum geht's?"): it wins over the calendar and
    /// the records; the live agent has it at the top of its context.
    pub note: String,
    /// The note the briefing in `brief` has worked in.
    pub noted: String,
    /// The full preparation runs (also while a quick briefing or the candidates show).
    pub running: bool,
}

pub type BriefSlot = Arc<Mutex<Slot>>;

impl Slot {
    pub fn ready(&self) -> Option<&MeetingBrief> {
        self.brief.as_ref().filter(|b| b.state == "ready")
    }

    pub fn preparing(&self) -> bool {
        self.running || self.brief.as_ref().is_some_and(|b| b.state == "preparing")
    }

    /// A new meeting: the briefing of the one before goes.
    pub fn clear(&mut self) {
        self.brief = None;
        self.given = false;
        self.generation += 1;
        self.planned = None;
        self.note.clear();
        self.noted.clear();
        self.running = false;
    }

    /// A briefing made ahead for a meeting that began more than half an hour ago and never ran
    /// here: it is not for the meeting starting now.
    pub fn missed(&self, now: f64) -> bool {
        self.planned.is_some_and(|start| now > start + 30.0 * 60.0)
    }

    /// A briefing to keep for the meeting starting now: made just now or ahead for it, not given
    /// to a meeting yet, not failed.
    pub fn keep(&self, now: f64) -> bool {
        !self.given && !self.missed(now) && self.brief.as_ref().is_some_and(|b| b.state != "failed")
    }
}

/// A proposal with what the run that applies it needs (kept here, the page sees only the view).
#[derive(Clone, Debug)]
pub struct Proposal {
    pub view: MeetingProposal,
    pub instructions: String,
}

/// Whether the profile asks for a preparation.
pub fn can_prepare() -> bool {
    !crate::profile::current()
        .souffleur
        .prepare_prompt
        .trim()
        .is_empty()
}

/// What to prepare: `meeting` names it instead of the calendar (a calendar meeting made ahead),
/// `note` is what the person wrote about it (it adds to the calendar and wins over it), `planned`
/// the start of a meeting made ahead, `quick` asks for a quick briefing first (a call starting
/// now, with a note: `quick_prompt`).
#[derive(Clone, Debug, Default)]
pub struct Request {
    pub meeting: Option<String>,
    pub note: String,
    pub planned: Option<f64>,
    pub quick: bool,
}

/// Whether the profile asks for a quick briefing.
pub fn can_quick() -> bool {
    !crate::profile::current()
        .souffleur
        .quick_prompt
        .trim()
        .is_empty()
}

/// Starts the preparation in its own threads: the slot and the sink get every step. With `quick`
/// a quick briefing comes first (or the candidates, when the note fits several records); the full
/// one replaces it when done. A note changed meanwhile is worked in at the end (`fold_note`).
pub fn start_prepare(config: Config, slot: BriefSlot, sink: Sink, request: Request) {
    let generation = {
        let mut slot = slot.lock().unwrap();
        slot.generation += 1;
        slot.brief = Some(preparing(""));
        slot.given = false;
        slot.planned = request.planned;
        slot.note = request.note.trim().to_string();
        slot.noted.clear();
        slot.running = true;
        slot.generation
    };
    sink(Update::Brief(Some(preparing(""))));
    let started = Instant::now();
    let note = request.note.trim().to_string();
    if request.quick && !note.is_empty() && can_quick() {
        let (config, slot, sink, note) = (config.clone(), slot.clone(), sink.clone(), note.clone());
        std::thread::spawn(move || {
            let found = quick(&config, &note);
            let mut s = slot.lock().unwrap();
            // Only while nothing better is there.
            if s.generation != generation || s.ready().is_some_and(|b| !b.quick) {
                return;
            }
            let brief = match found {
                Ok(Quick::Brief(mut brief)) => {
                    eprintln!(
                        "souffleur: quick briefing in {:.1} s",
                        started.elapsed().as_secs_f32()
                    );
                    brief.activity = running_activity(&s);
                    s.given = false;
                    s.noted = note;
                    brief
                }
                Ok(Quick::Candidates(candidates)) => {
                    eprintln!(
                        "souffleur: {} candidates in {:.1} s",
                        candidates.len(),
                        started.elapsed().as_secs_f32()
                    );
                    // The full preparation would guess: it stops; a click starts both again.
                    s.generation += 1;
                    s.running = false;
                    MeetingBrief {
                        state: "choose".into(),
                        candidates,
                        ..MeetingBrief::default()
                    }
                }
                Ok(Quick::Nothing) => return,
                Err(e) => {
                    eprintln!("souffleur: quick briefing: {e:#}");
                    return;
                }
            };
            s.brief = Some(brief.clone());
            drop(s);
            sink(Update::Brief(Some(brief)));
        });
    }
    std::thread::spawn(move || {
        // While a quick briefing shows, what the full one reads goes under it.
        let activity = |activity: &str| {
            let mut s = slot.lock().unwrap();
            if s.generation != generation {
                return;
            }
            let brief = match &mut s.brief {
                Some(b) if b.state == "preparing" => preparing(activity),
                Some(b) => {
                    b.activity = activity.to_string();
                    b.clone()
                }
                None => return,
            };
            s.brief = Some(brief.clone());
            drop(s);
            sink(Update::Brief(Some(brief)));
        };
        let mut brief = prepare(&config, request.meeting.as_deref(), &note, &activity);
        // A note typed while it ran.
        let later = {
            let s = slot.lock().unwrap();
            (s.generation == generation && s.note != note && !s.note.is_empty())
                .then(|| s.note.clone())
        };
        if let Some(later) = &later
            && brief.state == "ready"
        {
            activity(crate::text::pick(
                "Arbeitet die Notiz ein",
                "Working in the note",
            ));
            brief = fold_note(&config, &brief, later);
        }
        let mut s = slot.lock().unwrap();
        if s.generation != generation {
            return;
        }
        s.running = false;
        if brief.state != "ready" && s.ready().is_some() {
            // The quick briefing stays; the full one says why it did not come.
            let mut kept = s.brief.clone().unwrap_or_default();
            kept.activity = brief.activity;
            s.brief = Some(kept.clone());
            drop(s);
            sink(Update::Brief(Some(kept)));
            return;
        }
        s.noted = if brief.state == "ready" {
            later.unwrap_or(note)
        } else {
            String::new()
        };
        s.brief = Some(brief.clone());
        s.given = false;
        drop(s);
        sink(Update::Brief(Some(brief)));
    });
}

/// A note for a meeting whose briefing is there already (made ahead, or before): a short run works
/// it in (no new preparation); one still being made takes it at its end. Nothing to work in: the
/// note is only kept (the live agent has it anyway).
pub fn add_note(config: Config, slot: BriefSlot, sink: Sink, note: &str) {
    let note = note.trim().to_string();
    let (generation, brief) = {
        let mut s = slot.lock().unwrap();
        if note.is_empty() || s.note == note {
            return;
        }
        s.note = note.clone();
        if s.running || s.noted == note {
            return;
        }
        let Some(brief) = s.ready().cloned() else {
            return;
        };
        let mut shown = brief.clone();
        shown.activity = crate::text::pick("Arbeitet die Notiz ein", "Working in the note").into();
        s.brief = Some(shown.clone());
        sink(Update::Brief(Some(shown)));
        (s.generation, brief)
    };
    std::thread::spawn(move || {
        let started = Instant::now();
        let folded = fold_note(&config, &brief, &note);
        eprintln!(
            "souffleur: note worked in in {:.1} s",
            started.elapsed().as_secs_f32()
        );
        let mut s = slot.lock().unwrap();
        if s.generation != generation {
            return;
        }
        let ok = folded.state == "ready";
        let brief = if ok {
            s.given = false;
            s.noted = note;
            folded
        } else {
            let mut kept = brief;
            kept.activity = folded.activity;
            kept
        };
        s.brief = Some(brief.clone());
        drop(s);
        sink(Update::Brief(Some(brief)));
    });
}

/// "Volles Briefing: …" under a quick briefing while the full one runs.
fn running_activity(slot: &Slot) -> String {
    if slot.running {
        crate::text::pick("Volles Briefing folgt", "Full briefing to follow").into()
    } else {
        String::new()
    }
}

/// The briefing again with the note worked in (a tool-less run on the meeting's model); on a
/// problem the briefing as it was, in state "failed" with the reason as its activity.
pub fn fold_note(config: &Config, brief: &MeetingBrief, note: &str) -> MeetingBrief {
    let prompt = crate::prompts::get("note", NOTE_PROMPT)
        .replace("{language}", crate::text::pick("German", "English"))
        .replace("{goal}", crate::text::pick("Dein Ziel", "Your goal"));
    let input = format!(
        "{prompt}\n\n=== BRIEFING ===\n{}\n\n=== NOTE ===\n{note}\n",
        markdown(brief)
    );
    let failed = |why: String| MeetingBrief {
        state: "failed".into(),
        activity: why,
        ..brief.clone()
    };
    match meeting::ask_without_tools(config, input) {
        Ok(text) => match parse_brief(&text) {
            Some(mut folded) => {
                folded.live = brief.live.clone();
                folded
            }
            None => failed(short(&text)),
        },
        Err(e) => failed(short(&format!("{e:#}"))),
    }
}

/// What the quick run found.
#[derive(Debug, PartialEq)]
pub enum Quick {
    Brief(MeetingBrief),
    /// The note fits several records: their names, to click.
    Candidates(Vec<String>),
    Nothing,
}

/// The quick briefing for a call starting now: the fastest model with only `quick_tools`
/// (`quick_prompt` says what to read), about ten seconds.
pub fn quick(config: &Config, note: &str) -> Result<Quick> {
    let souffleur = crate::profile::current().souffleur.clone();
    let binary = meeting::claude_binary().context("Claude Code not found")?;
    let mut system = crate::prompts::get("quick", QUICK_PROMPT)
        .replace("{language}", crate::text::pick("German", "English"))
        .replace(
            "{glance}",
            crate::text::pick("Auf einen Blick", "At a glance"),
        )
        .replace("{candidates}", CANDIDATES);
    system.push_str("\n\nWhat to read:\n");
    system.push_str(souffleur.quick_prompt.trim());
    system.push('\n');
    let mut command = Command::new(&binary);
    command
        .args(["-p", "--output-format", "stream-json", "--verbose"])
        .args(["--no-session-persistence"])
        .args(["--model", QUICK_MODEL])
        .args(["--permission-mode", "dontAsk"])
        .args(["--append-system-prompt", &system])
        .args(["--effort", "low"])
        // ToolSearch keeps the other tools' schemas deferred (they cost seconds otherwise).
        .args(["--tools", "ToolSearch"])
        .arg("--allowedTools")
        .arg("ToolSearch")
        .args(crate::profile::read_only(&souffleur.quick_tools))
        .current_dir(meeting::agent_folder(config));
    let input = format!(
        "{} {}. {} {note}",
        crate::text::pick("Jetzt ist", "It is now"),
        meeting::when(meeting::now()),
        crate::text::pick(
            "Ein Gespräch beginnt jetzt. Notiz:",
            "A call starts now. Note:"
        ),
    );
    let run = run_agent(command, &input, QUICK_TIMEOUT, &mut |_, _| {})?;
    if run.failed {
        bail!("{}", short(&run.text));
    }
    Ok(parse_quick(&run.text))
}

fn parse_quick(text: &str) -> Quick {
    let text = text.trim();
    if let Some(rest) = text.find(CANDIDATES).map(|i| &text[i + CANDIDATES.len()..]) {
        let candidates: Vec<String> = rest
            .lines()
            .filter_map(|l| l.trim().strip_prefix("- "))
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .take(5)
            .collect();
        if candidates.len() > 1 {
            return Quick::Candidates(candidates);
        }
    }
    match parse_brief(text) {
        Some(mut brief) => {
            brief.quick = true;
            Quick::Brief(brief)
        }
        None => Quick::Nothing,
    }
}

fn preparing(activity: &str) -> MeetingBrief {
    MeetingBrief {
        state: "preparing".into(),
        activity: activity.into(),
        ..MeetingBrief::default()
    }
}

/// The preparation, blocking: `activity` hears what it reads. Never fails: a problem is a
/// briefing in state "failed" with the reason. `meeting` names the meeting instead of the
/// calendar (`dictate souffleur --prepare-only --meeting "…"`, to try it for any meeting).
pub fn prepare(
    config: &Config,
    meeting: Option<&str>,
    note: &str,
    activity: &dyn Fn(&str),
) -> MeetingBrief {
    let failed = |why: String| MeetingBrief {
        state: "failed".into(),
        activity: why,
        ..MeetingBrief::default()
    };
    // The preparation runs on Claude even for a meeting on the local model; meanwhile that one
    // loads.
    let local = config.local_meeting();
    if local && let Ok(resolved) = crate::local_model::resolve(config) {
        crate::local_model::warm_up(&resolved);
    }
    let souffleur = crate::profile::current().souffleur.clone();
    // A local model knows nothing but its context: the preparation writes one for it. (Claude
    // gets the briefing and the standing material.)
    let live = local;
    crate::material::refresh(config);
    let material = crate::material::current();
    let Some(binary) = meeting::claude_binary() else {
        return failed(
            crate::text::pick("Claude Code nicht gefunden", "Claude Code not found").into(),
        );
    };
    let mut system = crate::prompts::get("prepare", PREPARE_PROMPT)
        .replace("{language}", crate::text::pick("German", "English"));
    let context = souffleur.context.trim();
    if !context.is_empty() {
        system.push_str("\n\nAbout the person and their sources:\n");
        system.push_str(context);
        system.push('\n');
    }
    if !material.is_empty() {
        system.push_str(
            "\n\nStanding material, already known (the meeting's assistant has it too; do not \
             read its sources again, take from it what this meeting needs):\n",
        );
        system.push_str(&material);
        system.push('\n');
    }
    system.push_str("\n\nWhat to prepare:\n");
    system.push_str(souffleur.prepare_prompt.trim());
    system.push('\n');
    if live {
        system.push_str("\n\n");
        system.push_str(&live_context_prompt(&souffleur.live_context_prompt));
    }
    let mut command = Command::new(&binary);
    command
        .args(["-p", "--output-format", "stream-json", "--verbose"])
        .args(["--no-session-persistence"])
        .args(["--model", config.prepare_model.trim()])
        .args(["--permission-mode", "dontAsk"])
        .args(["--append-system-prompt", &system])
        // Thinking cost half a minute of a minute's briefing (and the person's settings may turn
        // it on whatever MAX_THINKING_TOKENS says); the facts are read, not reasoned out. Low
        // effort skips it. `DICTATE_PREPARE_EFFORT` sets another level.
        .args([
            "--effort",
            &std::env::var("DICTATE_PREPARE_EFFORT").unwrap_or_else(|_| "low".into()),
        ])
        .args(["--tools", &souffleur.builtin_tools()])
        .arg("--allowedTools")
        .args(souffleur.read_tools())
        .current_dir(meeting::agent_folder(config));
    let mut input = format!(
        "{} {}",
        crate::text::pick("Jetzt ist", "It is now"),
        meeting::when(meeting::now())
    );
    if let Some(named) = meeting.map(str::trim).filter(|m| !m.is_empty()) {
        input.push_str(crate::text::pick(
            ". Bereite diesen Termin vor, nicht den aus dem Kalender: ",
            ". Prepare this meeting, not the one in the calendar: ",
        ));
        input.push_str(named);
    }
    let note = note.trim();
    if !note.is_empty() {
        input.push_str(crate::text::pick(
            ".\n\nDie Notiz der Person zu diesem Termin. Sie ergänzt Kalender und Unterlagen und gilt vor ihnen, \
             vor allem ihr Ziel: beginne das Briefing mit „## Dein Ziel“ daraus und richte Fragen und Einwände \
             danach aus. Steht der Termin nicht im Kalender, bereite den vor, den die Notiz nennt:\n",
            ".\n\nThe person's note on this meeting. It adds to the calendar and the records and wins over \
             them, above all their goal: begin the briefing with \"## Your goal\" from it and aim the \
             questions and objections at it. If the meeting is not in the calendar, prepare the one the \
             note names:\n",
        ));
        input.push_str(note);
    }
    let started = Instant::now();
    eprintln!(
        "souffleur: preparing with {} in {}",
        config.prepare_model.trim(),
        meeting::agent_folder(config).display()
    );
    let timeout = if live {
        PREPARE_LOCAL_TIMEOUT
    } else {
        PREPARE_TIMEOUT
    };
    match run_agent(command, &input, timeout, &mut |name, input| {
        activity(&meeting::activity(name, input));
    }) {
        Ok(run) if !run.failed => {
            eprintln!(
                "souffleur: prepared in {:.0} s",
                started.elapsed().as_secs_f32()
            );
            let (text, context) = split_live(&run.text);
            match parse_brief(text) {
                Some(mut brief) => {
                    if live {
                        eprintln!(
                            "souffleur: live context {} words",
                            context.split_whitespace().count()
                        );
                    }
                    brief.live = context.to_string();
                    brief
                }
                None => failed(
                    crate::text::pick(
                        "Kein Termin zum Vorbereiten gefunden",
                        "No meeting to prepare",
                    )
                    .into(),
                ),
            }
        }
        Ok(run) => failed(short(&run.text)),
        Err(e) => {
            eprintln!("souffleur: preparation: {e:#}");
            failed(short(&format!("{e:#}")))
        }
    }
}

/// What the preparation writes for a meeting on the local model, after the briefing.
fn live_context_prompt(profile: &str) -> String {
    let mut prompt = crate::prompts::get("live_context", LIVE_CONTEXT_PROMPT)
        .replace("{marker}", LIVE_MARKER)
        .replace("{language}", crate::text::pick("German", "English"))
        .replace("{words}", &LIVE_WORDS.to_string());
    let profile = profile.trim();
    if !profile.is_empty() {
        prompt.push_str("\nWhat the live context must hold:\n");
        prompt.push_str(profile);
        prompt.push('\n');
    }
    prompt
}

/// The preparation's answer: the briefing, and the live context after its marker ("" without).
fn split_live(text: &str) -> (&str, &str) {
    match text.find(LIVE_MARKER) {
        Some(at) => (&text[..at], text[at + LIVE_MARKER.len()..].trim()),
        None => (text, ""),
    }
}

/// "# title" and "## section" blocks; None for "-" or an answer without sections.
pub fn parse_brief(text: &str) -> Option<MeetingBrief> {
    let mut title = String::new();
    let mut sections: Vec<MeetingBriefSection> = Vec::new();
    for line in text.lines() {
        if let Some(heading) = line.strip_prefix("## ") {
            sections.push(MeetingBriefSection {
                heading: heading.trim().to_string(),
                body: String::new(),
            });
        } else if let Some(t) = line.strip_prefix("# ").filter(|_| sections.is_empty()) {
            title = t.trim().to_string();
        } else if let Some(section) = sections.last_mut() {
            section.body.push_str(line);
            section.body.push('\n');
        }
    }
    for section in &mut sections {
        section.body = section.body.trim().to_string();
    }
    sections.retain(|s| !s.heading.is_empty() && !s.body.is_empty());
    if sections.is_empty() {
        return None;
    }
    Some(MeetingBrief {
        state: "ready".into(),
        title,
        activity: String::new(),
        sections,
        ..MeetingBrief::default()
    })
}

/// The briefing as Markdown again, for the meeting's agent and the transcript.
pub fn markdown(brief: &MeetingBrief) -> String {
    let mut out = String::new();
    if !brief.title.is_empty() {
        out.push_str(&format!("# {}\n\n", brief.title));
    }
    for s in &brief.sections {
        out.push_str(&format!("## {}\n{}\n\n", s.heading, s.body));
    }
    out.trim_end().to_string()
}

/// After the meeting: what to record, from the transcript, the briefing and the key facts.
/// Empty when the profile asks for none or nothing is worth it.
pub fn follow_up(
    config: &Config,
    transcript: &str,
    brief: Option<&MeetingBrief>,
    list: &[String],
) -> Result<Vec<Proposal>> {
    let souffleur = crate::profile::current().souffleur.clone();
    if souffleur.follow_up_prompt.trim().is_empty() || souffleur.follow_up_tools.is_empty() {
        return Ok(Vec::new());
    }
    let kinds: Vec<&str> = souffleur
        .follow_up_tools
        .keys()
        .map(String::as_str)
        .collect();
    let mut input = crate::prompts::get("follow_up", FOLLOW_UP_PROMPT)
        .replace("{language}", crate::text::pick("German", "English"))
        .replace("{kinds}", &kinds.join(", "))
        .replace("{today}", &meeting::when(meeting::now()));
    input.push_str("\n\nWhat to propose:\n");
    input.push_str(souffleur.follow_up_prompt.trim());
    input.push('\n');
    let context = souffleur.context.trim();
    if !context.is_empty() {
        input.push_str("\nAbout the person and their sources:\n");
        input.push_str(context);
        input.push('\n');
    }
    if let Some(brief) = brief {
        input.push_str("\n<briefing>\n");
        input.push_str(&markdown(brief));
        input.push_str("\n</briefing>\n");
    }
    input.push_str("\n<transcript>\n");
    input.push_str(transcript.trim());
    input.push_str("\n</transcript>\n");
    if !list.is_empty() {
        input.push_str("\nKey facts at the end:\n");
        for l in list {
            input.push_str(&format!("- {l}\n"));
        }
    }
    let out = if config.local_meeting() {
        crate::local_model::ask(config, &input, 2500, meeting::LOCAL_FINAL_TIMEOUT)?
    } else {
        let binary = meeting::claude_binary().context("Claude Code not found")?;
        let mut command = Command::new(&binary);
        command
            .args(["-p", "--output-format", "text", "--no-session-persistence"])
            .args(meeting::bare_args())
            .args(["--model", config.claude_model()])
            .current_dir(std::env::temp_dir())
            .env("MAX_THINKING_TOKENS", "0");
        run_text(command, &input, FOLLOW_UP_TIMEOUT)?
    };
    Ok(parse_proposals(&out, &kinds))
}

/// The follow-up's answer: a JSON array (code fences and text around it allowed); only the
/// profile's kinds, ids from 0.
pub fn parse_proposals(answer: &str, kinds: &[&str]) -> Vec<Proposal> {
    let (Some(start), Some(end)) = (answer.find('['), answer.rfind(']')) else {
        return Vec::new();
    };
    if end < start {
        return Vec::new();
    }
    let Ok(items) = serde_json::from_str::<Vec<Value>>(&answer[start..=end]) else {
        return Vec::new();
    };
    let text = |v: &Value, key: &str| v[key].as_str().unwrap_or_default().trim().to_string();
    items
        .iter()
        .filter(|item| kinds.contains(&item["kind"].as_str().unwrap_or_default()))
        .filter(|item| !text(item, "title").is_empty() && !text(item, "instructions").is_empty())
        .enumerate()
        .map(|(id, item)| Proposal {
            view: MeetingProposal {
                id,
                kind: text(item, "kind"),
                title: text(item, "title"),
                body: text(item, "body"),
                state: "open".into(),
                result: String::new(),
            },
            instructions: text(item, "instructions"),
        })
        .collect()
}

/// Applies one proposal: a short run that may use only `tool` (and ToolSearch to load it).
/// The link to what it made, or "" when it gave none.
pub fn apply(config: &Config, tool: &str, proposal: &Proposal) -> Result<String> {
    let binary = meeting::claude_binary().context("Claude Code not found")?;
    let system = crate::prompts::get("apply", APPLY_PROMPT).replace("{tool}", tool);
    let mut command = Command::new(&binary);
    command
        .args(["-p", "--output-format", "stream-json", "--verbose"])
        .args(["--no-session-persistence"])
        // Claude also after a local meeting: the local model gets no tools.
        .args(["--model", config.claude_model()])
        .args(["--permission-mode", "dontAsk"])
        .args(["--append-system-prompt", &system])
        .args(["--tools", "ToolSearch"])
        .args(["--allowedTools", tool, "ToolSearch"])
        .current_dir(meeting::agent_folder(config))
        .env("MAX_THINKING_TOKENS", "0");
    let input = apply_input(proposal);
    let mut used = false;
    let run = run_agent(command, &input, APPLY_TIMEOUT, &mut |name, _| {
        used |= name == tool;
    })?;
    let answer = run.text.trim();
    ensure!(!run.failed, "{}", short(answer));
    if let Some(why) = answer
        .strip_prefix("ERROR:")
        .or_else(|| answer.strip_prefix("FEHLER:"))
    {
        bail!("{}", short(why.trim()));
    }
    ensure!(
        used,
        "{}",
        crate::text::pick("Das Werkzeug wurde nicht benutzt", "The tool was not used")
    );
    Ok(first_link(answer))
}

/// What the apply run gets: the proposal as the panel showed it (kind, title, body), which the
/// person saw and accepted, then the instructions. The body goes along because instructions may
/// point at it ("the summary above") and the values written must be the ones that were shown.
fn apply_input(proposal: &Proposal) -> String {
    let mut input = format!("{}: {}\n", proposal.view.kind, proposal.view.title);
    let body = proposal.view.body.trim();
    if !body.is_empty() {
        input += &format!("\nWhat the person saw and accepted:\n{body}\n");
    }
    input += &format!("\nInstructions:\n{}", proposal.instructions.trim());
    input
}

/// The first https link in a text (Markdown links included).
pub fn first_link(text: &str) -> String {
    text.find("https://")
        .map(|at| {
            text[at..]
                .split(|c: char| c.is_whitespace() || matches!(c, ')' | '>' | '"' | '\'' | ']'))
                .next()
                .unwrap_or_default()
                .trim_end_matches(['.', ','])
                .to_string()
        })
        .unwrap_or_default()
}

fn short(text: &str) -> String {
    let line = text.trim().lines().last().unwrap_or_default();
    line.chars().take(200).collect()
}

pub(crate) struct Run {
    pub(crate) text: String,
    pub(crate) failed: bool,
}

/// `claude -p --output-format stream-json` with `input` on stdin: every tool it calls goes to
/// `tool`, the result's text comes back. Killed after `timeout`.
pub(crate) fn run_agent(
    mut command: Command,
    input: &str,
    timeout: Duration,
    tool: &mut dyn FnMut(&str, &Value),
) -> Result<Run> {
    let mut child = command
        .env("PATH", meeting::agent_path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("start claude")?;
    let mut stdin = child.stdin.take().context("claude stdin")?;
    let input = input.to_string();
    std::thread::spawn(move || {
        let _ = stdin.write_all(input.as_bytes());
    });
    let errors = child.stderr.take().context("claude stderr")?;
    let tail = Arc::new(Mutex::new(String::new()));
    {
        let tail = tail.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(errors).lines().map_while(Result::ok) {
                eprintln!("souffleur agent: {line}");
                *tail.lock().unwrap() = line;
            }
        });
    }
    let output = child.stdout.take().context("claude stdout")?;
    let (lines, events) = std::sync::mpsc::channel::<Value>();
    std::thread::spawn(move || {
        // `DICTATE_AGENT_LOG=<file>`: every event, to see where a run spends its time.
        let started = Instant::now();
        let mut log = std::env::var_os("DICTATE_AGENT_LOG").and_then(|p| {
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(p)
                .ok()
        });
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            if let Some(log) = &mut log {
                let _ = writeln!(log, "{:.1} {line}", started.elapsed().as_secs_f32());
            }
            if let Ok(event) = serde_json::from_str::<Value>(&line)
                && lines.send(event).is_err()
            {
                break;
            }
        }
    });
    let started = Instant::now();
    let mut result: Option<Run> = None;
    loop {
        match events.recv_timeout(Duration::from_millis(200)) {
            Ok(event) => match event["type"].as_str() {
                Some("assistant") => {
                    for item in event["message"]["content"].as_array().into_iter().flatten() {
                        if item["type"] == "tool_use" {
                            let name = item["name"].as_str().unwrap_or_default();
                            eprintln!("souffleur agent: {name}");
                            tool(name, &item["input"]);
                        }
                    }
                }
                Some("result") => {
                    eprintln!("souffleur agent: {}", meeting::usage(&event));
                    result = Some(Run {
                        text: event["result"].as_str().unwrap_or_default().to_string(),
                        failed: event["is_error"].as_bool().unwrap_or(false)
                            || event["subtype"].as_str().is_some_and(|s| s != "success"),
                    });
                }
                _ => {}
            },
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
        }
        if started.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            bail!(
                "{} {} s",
                crate::text::pick("keine Antwort nach", "no answer after"),
                timeout.as_secs()
            );
        }
    }
    let _ = child.wait();
    result.ok_or_else(|| {
        let why = tail.lock().unwrap().clone();
        anyhow!(
            "{}",
            if why.is_empty() {
                "claude: no result".to_string()
            } else {
                why
            }
        )
    })
}

/// `claude -p --output-format text` with `input` on stdin; its answer.
fn run_text(mut command: Command, input: &str, timeout: Duration) -> Result<String> {
    let mut child = command
        .env("PATH", meeting::agent_path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("start claude")?;
    let mut stdin = child.stdin.take().context("claude stdin")?;
    let input = input.to_string();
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
        if started.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            bail!("no answer within {} s", timeout.as_secs());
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The person's note (and everything else said before and in a meeting) must never reach a
    /// tool that writes (a calendar invite, a mail, the CRM, Notion): every run before and during
    /// a meeting gets its tools through the read-only filter (`profile::read_only`), the live
    /// agent and the note's update none at all. Only "Übernehmen" (`apply`) passes one writing
    /// tool, the proposal's own. This fails when a run passes a tool list unfiltered.
    #[test]
    fn no_run_that_sees_the_note_can_write() {
        let sources = [
            ("brief.rs", include_str!("brief.rs")),
            ("meeting/live.rs", include_str!("meeting/live.rs")),
            ("material.rs", include_str!("material.rs")),
            ("agenda.rs", include_str!("agenda.rs")),
            ("meeting.rs", include_str!("meeting.rs")),
        ];
        let mut runs = 0;
        for (file, source) in sources {
            let lines: Vec<&str> = source.lines().collect();
            for (i, line) in lines.iter().enumerate() {
                if !line.contains("\"--allowedTools\"") || line.trim_start().starts_with("if !") {
                    continue;
                }
                // "Übernehmen": the proposal's one tool, after the person's click.
                if line.contains("tool, \"ToolSearch\"") {
                    let before = lines[..i].iter().rev().find(|l| l.contains("fn ")).unwrap();
                    assert!(before.contains("fn apply"), "{file}:{}: {before}", i + 1);
                    continue;
                }
                runs += 1;
                let after = lines[i + 1..(i + 4).min(lines.len())].join("\n");
                assert!(
                    after.contains("read_tools()") || after.contains("read_only("),
                    "{file}:{}: tools not through the read-only filter:\n{after}",
                    i + 1
                );
            }
            for raw in [
                "&souffleur.allowed_tools)",
                "&souffleur.quick_tools)",
                "souffleur.warmup_tools.clone()",
            ] {
                let unfiltered = source
                    .lines()
                    .filter(|l| {
                        l.contains(raw)
                            && !l.contains("read_only(")
                            && !l.trim_start().starts_with('"')
                    })
                    .count();
                assert_eq!(unfiltered, 0, "{file}: {raw}");
            }
        }
        // The preparation, the quick briefing, a lookup, the material, the calendar run.
        assert_eq!(runs, 5);
        // The live agent and the note's update: no tools, no MCP servers, no settings.
        let bare = meeting::bare_args().join(" ");
        assert!(bare.contains("--tools  --strict-mcp-config"), "{bare}");
        assert!(bare.contains(r#"{"mcpServers":{}}"#) && bare.contains("--setting-sources "));
    }

    #[test]
    fn a_quick_answer_is_a_briefing_candidates_or_nothing() {
        let brief = parse_quick("# Rückruf · Example GmbH\n## Auf einen Blick\n- Stage: lead\n");
        match brief {
            Quick::Brief(b) => assert!(b.quick && b.title.contains("Example")),
            other => panic!("{other:?}"),
        }
        assert_eq!(
            parse_quick("CANDIDATES\n- Example GmbH · Würzburg\n- Example AG · Bamberg\n"),
            Quick::Candidates(vec![
                "Example GmbH · Würzburg".into(),
                "Example AG · Bamberg".into()
            ])
        );
        assert_eq!(parse_quick("-"), Quick::Nothing);
    }

    #[test]
    fn the_slot_keeps_a_briefing_for_the_meeting_starting_now() {
        let mut slot = Slot::default();
        assert!(!slot.keep(1000.0));
        slot.brief = Some(preparing(""));
        assert!(slot.keep(1000.0));
        slot.planned = Some(0.0);
        assert!(!slot.keep(1000.0 + 30.0 * 60.0));
        slot.planned = None;
        slot.given = true;
        assert!(!slot.keep(1000.0));
        slot.note = "Ziel".into();
        slot.clear();
        assert!(slot.note.is_empty() && slot.brief.is_none());
    }

    #[test]
    fn a_briefing_is_a_title_and_sections() {
        let brief = parse_brief(
            "Some words first.\n# Kickoff · Example GmbH · 14:00\n\n## At a glance\n- Wholesale, **2 sites**\n\n## Questions\n1. Who decides?\n## Empty\n",
        )
        .unwrap();
        assert_eq!(brief.state, "ready");
        assert_eq!(brief.title, "Kickoff · Example GmbH · 14:00");
        assert_eq!(
            brief
                .sections
                .iter()
                .map(|s| (s.heading.as_str(), s.body.as_str()))
                .collect::<Vec<_>>(),
            [
                ("At a glance", "- Wholesale, **2 sites**"),
                ("Questions", "1. Who decides?")
            ]
        );
        assert!(parse_brief("-").is_none());
        assert!(parse_brief("# Only a title").is_none());
        let again = parse_brief(&markdown(&brief)).unwrap();
        assert_eq!(again, brief);
    }

    #[test]
    fn proposals_come_as_json_of_known_kinds() {
        let answer = "Here you go:\n```json\n[\n {\"kind\": \"Task\", \"title\": \"Send the list\", \"body\": \"Due **2026-12-11**\", \"instructions\": \"Create a task for Anna Beispiel\"},\n {\"kind\": \"Invoice\", \"title\": \"x\", \"body\": \"\", \"instructions\": \"y\"},\n {\"kind\": \"Note\", \"title\": \"\", \"body\": \"\", \"instructions\": \"z\"},\n {\"kind\": \"Note\", \"title\": \"Log the call\", \"body\": \"- Spoke about stock\", \"instructions\": \"Log it on Example GmbH\"}\n]\n```";
        let found = parse_proposals(answer, &["Note", "Task"]);
        assert_eq!(
            found
                .iter()
                .map(|p| (p.view.id, p.view.kind.as_str(), p.view.title.as_str()))
                .collect::<Vec<_>>(),
            [(0, "Task", "Send the list"), (1, "Note", "Log the call")]
        );
        assert_eq!(found[0].view.state, "open");
        assert_eq!(found[1].instructions, "Log it on Example GmbH");
        assert!(parse_proposals("[]", &["Note"]).is_empty());
        assert!(parse_proposals("nothing", &["Note"]).is_empty());
    }

    #[test]
    fn the_live_context_follows_the_briefing() {
        let answer = format!(
            "# Kennenlernen · Example GmbH\n## Auf einen Blick\n- Großhandel\n\n{LIVE_MARKER}\nTermin mit Anna Beispiel (Example GmbH).\n- ERP: Example ERP"
        );
        let (text, live) = split_live(&answer);
        let brief = parse_brief(text).unwrap();
        assert_eq!(brief.sections.len(), 1);
        assert!(!brief.sections[0].body.contains("Anna"));
        assert!(live.starts_with("Termin mit Anna"));
        assert_eq!(split_live("# T\n## A\n- b").1, "");
        let prompt = live_context_prompt("Die Einwände, je eine Zeile.");
        assert!(prompt.contains(LIVE_MARKER) && prompt.ends_with("Die Einwände, je eine Zeile.\n"));
        assert!(!prompt.contains('{'));
    }

    #[test]
    fn the_apply_run_gets_what_the_person_accepted() {
        let answer = "[{\"kind\": \"Note\", \"title\": \"Log the call\", \"body\": \"- Spoke about stock\\n- Anna sends the list\", \"instructions\": \"Log the summary above on Example GmbH\"}]";
        let found = parse_proposals(answer, &["Note"]);
        let input = apply_input(&found[0]);
        assert_eq!(
            input,
            "Note: Log the call\n\nWhat the person saw and accepted:\n- Spoke about stock\n- Anna sends the list\n\nInstructions:\nLog the summary above on Example GmbH"
        );
        let mut bare = found[0].clone();
        bare.view.body = String::new();
        assert!(!apply_input(&bare).contains("accepted"));
    }

    #[test]
    fn the_first_link() {
        assert_eq!(
            first_link("Done: [the task](https://tasks.example.com/9). Anything else?"),
            "https://tasks.example.com/9"
        );
        assert_eq!(
            first_link("Created https://crm.example.com/a/1, ok."),
            "https://crm.example.com/a/1"
        );
        assert_eq!(first_link("Done."), "");
    }
}
