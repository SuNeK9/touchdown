//! `touchdown run --json`: one JSON object per line on stdout, for scripts and CI.

use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{ErrorKind, Write};
use std::sync::Mutex;
use std::time::Instant;
use touchdown_core::referee::season::Record;
use touchdown_core::referee::{Call, Verdict};
use touchdown_core::ui::{Member, Status};
use touchdown_core::{Answer, Event, Outcome, Question, Ui};
use touchdown_models::Cancel;
use touchdown_tui::plain::Plain;

/// Returns whether there is still a reader. One that went away is not our error.
pub fn line(v: &Value) -> bool {
    let mut out = std::io::stdout().lock();
    let done = writeln!(out, "{v}").and_then(|_| out.flush());
    !done.is_err_and(|e| e.kind() == ErrorKind::BrokenPipe)
}

#[derive(Default)]
struct State {
    text: String,
    last: String,
    running: HashMap<u64, (Instant, String, Option<String>)>,
    crew: Vec<String>,
}

#[derive(Default)]
pub struct Json(Mutex<State>, Cancel);

impl Json {
    pub fn new(stop: Cancel) -> Json {
        Json(Default::default(), stop)
    }

    /// The last thing the agent said.
    pub fn answer(&self) -> String {
        self.0.lock().unwrap().last.clone()
    }
}

impl Ui for Json {
    fn event(&self, e: Event) {
        let mut s = self.0.lock().unwrap();
        let line = |v: &Value| {
            if !line(v) {
                self.1.stop();
            }
        };
        match e {
            Event::Text(t) => s.text += &t,
            Event::TextEnd => {
                let text = std::mem::take(&mut s.text).trim().to_string();
                if !text.is_empty() {
                    line(&json!({"type": "text", "text": text}));
                    s.last = text;
                }
            }
            // The answer starts again from its beginning.
            Event::Retry(why) => {
                s.text.clear();
                line(&json!({"type": "notice", "text": why}));
            }
            Event::ToolStart { id, name, path, .. } => {
                s.running.insert(id, (Instant::now(), name, path));
            }
            Event::ToolEnd { id, title, ok, summary, .. } => {
                let (since, name, path) =
                    s.running.remove(&id).unwrap_or((Instant::now(), String::new(), None));
                line(&json!({"type": "tool", "name": name, "title": title, "path": path, "ok": ok,
                             "summary": summary, "seconds": seconds(since)}));
            }
            Event::Crew(all) => {
                s.crew = all.iter().map(|m| m.name.clone()).collect();
                let of =
                    |m: &Member| json!({"type": "agent", "name": m.name, "state": "started", "task": m.task});
                all.iter().for_each(|m| line(&of(m)));
            }
            Event::MemberEnd(i, ok, words) => line(
                &json!({"type": "agent", "name": s.crew.get(i), "state": "ended", "ok": ok, "summary": words}),
            ),
            Event::Notice(n) => line(&json!({"type": "notice", "text": n})),
            _ => {}
        }
    }

    fn ask(&self, q: &Question) -> Answer {
        Plain::new(false, self.1.clone()).ask(q)
    }
}

pub fn seconds(since: Instant) -> f64 {
    (since.elapsed().as_secs_f64() * 1000.0).round() / 1000.0
}

pub fn start(s: &Status, folder: &std::path::Path) {
    line(&json!({"type": "start", "version": env!("CARGO_PKG_VERSION"), "session": s.session,
                 "model": s.model, "folder": folder}));
}

pub fn result(
    r: &Result<Outcome, String>,
    answer: &str,
    s: &Status,
    steps: usize,
    since: Instant,
    files: &[String],
) {
    let outcome = r.as_ref().map_or("error", |o| o.name());
    let cost = s.price_known.then(|| (s.spent * 1e6).round() / 1e6);
    line(&json!({
        "type": "result", "outcome": outcome, "text": answer, "error": r.as_ref().err(),
        "files": files, "session": s.session, "model": s.model, "steps": steps, "seconds": seconds(since),
        "cost_usd": cost, "tokens": {"input": s.input, "cached": s.cached, "output": s.output},
    }));
}

/// The last line of `touchdown ref --last <n> --json`.
pub fn record(r: &Result<Record, String>, since: Instant) {
    let r = match r {
        Ok(r) => r,
        Err(e) => return verdict(&Err(e.clone()), since),
    };
    let commits: Vec<_> = r.rows.iter().map(|c| {
        json!({
            "commit": c.commit, "subject": c.subject, "merge": c.merge, "verdict": c.call.name(),
            "reason": c.reason, "passed": c.passed, "failed": c.failed,
            "repaired_by": c.repaired.as_ref().map(|r| &r.0), "repaired_after": c.repaired.as_ref().map(|r| r.1),
        })
    }).collect();
    line(&json!({
        "type": "result", "verdict": r.call().name(), "reason": r.why, "check": r.check, "commits": commits,
        "touchdowns": r.count(Call::Touchdown), "no_good": r.count(Call::NoGood),
        "failed_before": r.count(Call::FailedBefore), "no_call": r.count(Call::NoCall),
        "repaired": r.rows.iter().filter(|c| c.repaired.is_some()).count(), "longest_streak": r.streak(),
        "shallow": r.shallow, "notes": r.notes, "sandbox": r.boxed, "seconds": seconds(since), "error": null,
    }));
}

/// The last line of `touchdown ref --json`.
pub fn verdict(r: &Result<Verdict, String>, since: Instant) {
    let v = match r {
        Ok(v) => v,
        Err(e) => {
            line(&json!({"type": "result", "verdict": "error", "error": e, "seconds": seconds(since)}));
            return;
        }
    };
    line(&json!({
        "type": "result", "verdict": v.call.name(), "reason": v.reason, "check": v.check,
        "passed": v.passed, "failed": v.failed, "failed_before": v.failed_before,
        "passed_before": v.passed_before, "output": v.output, "commit": v.commit, "commits_ago": v.commits_ago,
        "skipped": v.skipped,
        "ran_before": v.before.map(|b| b.0), "skipped_before": v.before.map(|b| b.1), "notes": v.notes,
        "tests_changed": v.tests.iter().filter(|t| !t.deleted).map(|t| &t.name).collect::<Vec<_>>(),
        "tests_deleted": v.tests.iter().filter(|t| t.deleted).map(|t| &t.name).collect::<Vec<_>>(),
        "written": v.written, "sandbox": v.boxed,
        "seconds": seconds(since), "error": null,
    }));
}
