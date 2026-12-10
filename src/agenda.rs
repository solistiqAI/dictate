//! Briefings ahead of time (`meeting_prepare_ahead`): once an hour, a short Claude run with only
//! the profile's calendar tools (`warmup_tools`) lists the meetings of the next hour or so with
//! people from outside; about ten minutes before each, the app prepares its briefing (`brief.rs`)
//! for that meeting, so it is ready when the person starts the Souffleur.

use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::config::Config;
use crate::meeting;

const AGENDA_PROMPT: &str = include_str!("meeting-agenda-prompt.txt");
/// How often the calendar is read, and how far ahead: each meeting is seen at least once before
/// its briefing is due.
const EVERY: Duration = Duration::from_secs(60 * 60);
const AHEAD: f64 = 75.0 * 60.0;
/// The briefing starts this long before the meeting (it takes under a minute).
const LEAD: f64 = 10.0 * 60.0;
const TIMEOUT: Duration = Duration::from_secs(120);
/// Only in working hours (local): no runs at night.
const HOURS: std::ops::Range<u32> = 7..20;

/// A meeting to prepare: when it starts (unix seconds) and what the briefing is told about it.
#[derive(Clone, Debug, PartialEq)]
pub struct Upcoming {
    pub start: f64,
    pub about: String,
}

#[derive(Deserialize)]
struct Event {
    start: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    with: String,
}

/// Runs for ever in its own thread: `prepare` gets each meeting about ten minutes before it starts
/// (once). Reads `config.toml` each minute, so the toggle applies at once.
pub fn watch(prepare: impl Fn(Upcoming)) {
    let mut read: Option<Instant> = None;
    let mut planned: Vec<Upcoming> = Vec::new();
    let mut done: Vec<Upcoming> = Vec::new();
    loop {
        std::thread::sleep(Duration::from_secs(60));
        let config = Config::load(&Config::path()).unwrap_or_default();
        if !config.meeting_prepare_ahead || !crate::brief::can_prepare() {
            read = None;
            planned.clear();
            continue;
        }
        let now = meeting::now();
        let (_, _, _, hour, _) = crate::platform::local_time(now);
        if HOURS.contains(&hour) && read.is_none_or(|at| at.elapsed() >= EVERY) {
            read = Some(Instant::now());
            match upcoming(&config, now) {
                Ok(found) => {
                    eprintln!("souffleur: {} meeting(s) ahead to prepare", found.len());
                    planned = found;
                }
                Err(e) => eprintln!("souffleur: calendar: {e:#}"),
            }
        }
        done.retain(|d| d.start > now - 3600.0);
        for meeting in planned.iter().filter(|m| due(m, now)) {
            if !done.contains(meeting) {
                done.push(meeting.clone());
                prepare(meeting.clone());
            }
        }
    }
}

/// Its briefing is due: less than ten minutes to go, and it has not started yet.
fn due(meeting: &Upcoming, now: f64) -> bool {
    now >= meeting.start - LEAD && now < meeting.start
}

/// The meetings with people from outside that start within the next hour and a quarter.
pub fn upcoming(config: &Config, now: f64) -> Result<Vec<Upcoming>> {
    let souffleur = crate::profile::current().souffleur.clone();
    let binary = meeting::claude_binary().context("Claude Code not found")?;
    let system = crate::prompts::get("agenda", AGENDA_PROMPT)
        .replace("{from}", &clock(now))
        .replace("{to}", &clock(now + AHEAD));
    let mut command = Command::new(&binary);
    command
        .args(["-p", "--output-format", "stream-json", "--verbose"])
        .args(["--no-session-persistence"])
        .args(["--model", config.claude_model()])
        .args(["--permission-mode", "dontAsk"])
        .args(["--append-system-prompt", &system])
        .args(["--effort", "low"])
        // ToolSearch keeps the MCP tools' schemas deferred: without it Claude Code describes
        // every tool of every server in full (a quarter of a million tokens a run).
        .args(["--tools", "ToolSearch"])
        .arg("--allowedTools")
        .arg("ToolSearch")
        .args(crate::profile::read_only(
            if souffleur.warmup_tools.is_empty() {
                &souffleur.allowed_tools
            } else {
                &souffleur.warmup_tools
            },
        ))
        .current_dir(meeting::agent_folder(config));
    let input = format!(
        "{} {}",
        crate::text::pick("Jetzt ist", "It is now"),
        meeting::when(now)
    );
    let run = crate::brief::run_agent(command, &input, TIMEOUT, &mut |_, _| {})?;
    if run.failed {
        bail!("{}", run.text.chars().take(200).collect::<String>());
    }
    parse(&run.text, now)
}

/// The run's answer: the JSON array (also inside a code fence or after a sentence).
fn parse(text: &str, now: f64) -> Result<Vec<Upcoming>> {
    let (Some(open), Some(close)) = (text.find('['), text.rfind(']')) else {
        bail!("no list: {}", text.chars().take(200).collect::<String>());
    };
    let events: Vec<Event> =
        serde_json::from_str(&text[open..=close]).context("the calendar's list")?;
    Ok(events
        .into_iter()
        .filter_map(|e| {
            let start = at_today(&e.start, now)?;
            let mut about = format!("{} {}", e.start.trim(), e.title.trim());
            if !e.with.trim().is_empty() {
                about.push_str(&format!(" ({})", e.with.trim()));
            }
            Some(Upcoming { start, about })
        })
        .filter(|m| m.start > now)
        .collect())
}

/// "HH:MM" today (local) in unix seconds.
fn at_today(hhmm: &str, now: f64) -> Option<f64> {
    let (h, m) = hhmm.trim().split_once(':')?;
    let (h, m): (u32, u32) = (h.trim().parse().ok()?, m.trim().get(..2)?.parse().ok()?);
    if h > 23 || m > 59 {
        return None;
    }
    let (_, _, _, hour, minute) = crate::platform::local_time(now);
    let midnight = (now / 60.0).floor() * 60.0 - f64::from(hour * 3600 + minute * 60);
    Some(midnight + f64::from(h * 3600 + m * 60))
}

/// "HH:MM" (local).
fn clock(unix: f64) -> String {
    let (_, _, _, h, m) = crate::platform::local_time(unix);
    format!("{h:02}:{m:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_list_and_keeps_what_is_ahead() {
        let now = meeting::now();
        let later = clock(now + 30.0 * 60.0);
        let text = format!(
            "Hier die Termine:\n```json\n[{{\"start\": \"{later}\", \"title\": \"Kennenlernen\", \
             \"with\": \"Erika Muster (example.com)\"}}, {{\"start\": \"99:00\", \"title\": \"x\"}}]\n```"
        );
        let found = parse(&text, now).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(
            found[0].about,
            format!("{later} Kennenlernen (Erika Muster (example.com))")
        );
        assert!((found[0].start - (now + 30.0 * 60.0)).abs() < 60.0);
        assert!(parse("[]", now).unwrap().is_empty());
        assert!(parse("nichts", now).is_err());
    }

    #[test]
    fn due_in_the_last_ten_minutes_before_the_start() {
        let m = Upcoming {
            start: 10_000.0,
            about: String::new(),
        };
        assert!(!due(&m, 10_000.0 - LEAD - 1.0));
        assert!(due(&m, 10_000.0 - LEAD));
        assert!(due(&m, 9_999.0));
        assert!(!due(&m, 10_000.0));
    }
}
