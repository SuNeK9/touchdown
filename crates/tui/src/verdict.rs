//! What `touchdown ref` shows: a moving line while the tests run, and then the verdict.

use crate::goal::field;
use crate::plain::Plain;
use crate::style::*;
use std::io::{IsTerminal, Write};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;
use touchdown_core::referee::season::{Record, Row};
use touchdown_core::referee::{Call, TestFile, Verdict};
use touchdown_core::shell::own_command;
use touchdown_core::{Answer, Event, Question, Ui};

/// The verdict as lines that also make sense without colours, and when they are pasted somewhere.
pub fn card(v: &Verdict, cols: usize) -> Vec<String> {
    let room = cols.saturating_sub(2).max(4);
    let wide = room.min(40);
    let title = match v.call {
        Call::Touchdown => green("TOUCHDOWN"),
        Call::NoGood => red("NO GOOD"),
        Call::FailedBefore => yellow("FAILED BEFORE TOO"),
        Call::NoCall => yellow("NO CALL"),
        Call::Stopped => "STOPPED".into(),
    };
    let (passed, failed) = (v.passed.unwrap_or(0) as usize, v.failed.len() + v.failed_before.len());
    let ball = match v.call {
        // Over the line.
        Call::Touchdown => format!("{} {}", field(0, 0, true, wide.saturating_sub(2)), bold("●")),
        Call::NoGood | Call::FailedBefore => field(passed, passed + failed, false, wide),
        // Nobody knows how far it got.
        _ => field(0, 1, false, wide),
    };
    let mut out = vec![ball, bold(&title)];
    out.extend(wrap(&clean(&v.reason), room));
    for n in &v.notes {
        out.extend(wrap(&clean(n), room).iter().map(|l| yellow(l)));
    }
    let mut names = |list: &[String], mark: &str, max: usize| {
        for n in list.iter().take(max) {
            for (i, l) in wrap(&clean(n), room.saturating_sub(2)).into_iter().enumerate() {
                out.push(if i == 0 { format!("{mark} {l}") } else { format!("  {l}") });
            }
        }
        if list.len() > max {
            out.push(dim(&format!("  and {} more", list.len() - max)));
        }
    };
    names(&v.failed, &red("✗"), 20);
    if !v.failed_before.is_empty() {
        let mark = if v.failed.is_empty() { "✗".to_string() } else { "✗ before too:".into() };
        names(&v.failed_before, &dim(&mark), 5);
    }
    for l in &v.output {
        out.extend(wrap(&clean(l), room).iter().map(|l| dim(l)));
    }
    for (deleted, what) in [(false, "changed"), (true, "deleted")] {
        let list: Vec<_> = v.tests.iter().filter(|t| t.deleted == deleted).collect();
        if list.is_empty() {
            continue;
        }
        let size = |t: &TestFile| {
            if deleted { t.name.clone() } else { format!("{} (+{} -{})", t.name, t.added, t.removed) }
        };
        let mut text = format!("test files {what} since then: ");
        text += &list.iter().take(5).map(|t| size(t)).collect::<Vec<_>>().join(", ");
        if list.len() > 5 {
            text += &format!(" and {} more", list.len() - 5);
        }
        out.extend(wrap(&clean(&text), room));
    }
    if let Some(c) = &v.check {
        let place = if v.boxed { "in a sandbox, without internet" } else { "without a sandbox" };
        let about = format!("{} · {:.1}s · {place}", clean(c), v.seconds);
        out.extend(wrap(&about, room).iter().map(|l| dim(l)));
    }
    if let Some(c) = &v.commit {
        out.extend(wrap(&format!("compared with {}", clean(c)), room).iter().map(|l| dim(l)));
    }
    if !v.written.is_empty() {
        let more = if v.written.len() > 3 { ", …" } else { "" };
        let files = v.written[..v.written.len().min(3)].join(", ");
        let text = clean(&format!("The tests wrote files in your project: {files}{more}"));
        out.extend(wrap(&text, room).iter().map(|l| dim(l)));
    }
    // The work may be in that commit already.
    if v.call == Call::FailedBefore && v.commits_ago == Some(0) {
        let hint = format!("Is that commit part of the work? {} ref --since <older commit>", own_command());
        out.extend(wrap(&hint, room).iter().map(|l| dim(l)));
    }
    if v.call == Call::NoGood {
        let hint = format!("Touchdown can fix this: {}", own_command());
        out.extend(wrap(&hint, room).iter().map(|l| dim(l)));
    }
    let lines = out.iter().map(|l| format!("  {l}"));
    [String::new()].into_iter().chain(lines).chain([String::new()]).collect()
}

/// The record of the last commits. Like the card, it can be pasted anywhere.
pub fn record(r: &Record, cols: usize) -> Vec<String> {
    let room = cols.saturating_sub(2).max(4);
    let mut out = vec![];
    let title = match (r.stopped, &r.why, r.rows.len()) {
        (true, ..) => "STOPPED".to_string(),
        (_, Some(_), _) => yellow("NO CALL"),
        (.., 1) => format!("{}, the last commit", clean(&r.project)),
        (.., n) => format!("{}, the last {n} commits", clean(&r.project)),
    };
    out.extend(wrap(&title, room).iter().map(|l| bold(l)));
    out.extend(r.why.iter().flat_map(|w| wrap(&clean(w), room)));
    if !r.stopped && r.why.is_none() {
        rows(r, room, &mut out);
    }
    if let Some(c) = &r.check {
        let place = if r.boxed { "in a sandbox, without internet" } else { "without a sandbox" };
        let took = if r.seconds > 0.0 { format!(" · {:.0}s", r.seconds.ceil()) } else { String::new() };
        out.extend(wrap(&format!("{}{took} · {place}", clean(c)), room).iter().map(|l| dim(l)));
    }
    let lines = out.iter().map(|l| if l.is_empty() { String::new() } else { format!("  {l}") });
    [String::new()].into_iter().chain(lines).chain([String::new()]).collect()
}

fn mark(call: Call) -> String {
    match call {
        Call::Touchdown => green("T"),
        Call::NoGood => red("x"),
        Call::FailedBefore => yellow("="),
        Call::NoCall | Call::Stopped => dim("-"),
    }
}

fn later(n: usize) -> String {
    format!("{n} commit{} later", if n == 1 { "" } else { "s" })
}

fn rows(r: &Record, room: usize, out: &mut Vec<String>) {
    for l in r.rows.chunks((room.div_ceil(2)).min(50)) {
        out.push(l.iter().map(|r| mark(r.call)).collect::<Vec<_>>().join(" "));
    }
    out.push(total(r));
    out.push(String::new());
    let word = |c: Call| match c {
        Call::Touchdown => "TOUCHDOWN",
        Call::NoGood => "NO GOOD",
        Call::FailedBefore => "FAILED BEFORE TOO",
        Call::NoCall | Call::Stopped => "NO CALL",
    };
    let wide = r.rows.iter().map(|r| word(r.call).len()).max().unwrap_or(0);
    let short = r.rows.iter().map(|r| r.commit.len()).max().unwrap_or(0);
    let mut why: Vec<(&str, Vec<&Row>)> = vec![];
    for row in &r.rows {
        let head = format!("{:short$}  {:wide$}  ", row.commit, word(row.call));
        let line = fit(&format!("{head}{}", clean(&row.subject)), room.saturating_sub(2));
        out.push(format!("{} {line}", mark(row.call)));
        let mut more = |s: &str| {
            for (i, l) in wrap(&clean(s), room.saturating_sub(6)).iter().enumerate() {
                out.push(format!("{}{l}", if i == 0 { "    " } else { "      " }));
            }
        };
        match row.call {
            Call::NoGood => {
                if row.failed.is_empty() {
                    more(&row.reason);
                }
                row.failed.iter().take(3).for_each(|t| more(&format!("✗ {t}")));
                if row.failed.len() > 3 {
                    more(&format!("and {} more", row.failed.len() - 3));
                }
                match &row.repaired {
                    Some((c, n)) => more(&format!("all tests pass again in {c}, {}", later(*n))),
                    None => more("not repaired in a later commit here, as far as the tests can tell"),
                }
            }
            Call::NoCall | Call::FailedBefore => match why.iter_mut().find(|w| w.0 == row.reason) {
                Some(w) => w.1.push(row),
                None => why.push((&row.reason, vec![row])),
            },
            Call::Touchdown | Call::Stopped => {}
        }
    }
    out.push(String::new());
    for (reason, of) in why {
        let ids = of.iter().map(|r| r.commit.as_str()).collect::<Vec<_>>().join(", ");
        out.extend(wrap(&format!("{ids}: {}", clean(reason)), room));
    }
    for n in &r.notes {
        out.extend(wrap(&clean(n), room).iter().map(|l| yellow(l)));
    }
    if r.shallow {
        out.extend(wrap("This is a shallow clone: older commits are not here.", room));
    }
    let today = "Each commit was compared with the one before it, with the programs and packages that are installed today.";
    out.extend(wrap(today, room).iter().map(|l| dim(l)));
}

/// `15 touchdowns, 3 no good (2 repaired), 2 no call. Longest streak: 5`
fn total(r: &Record) -> String {
    let (good, bad) = (r.count(Call::Touchdown), r.count(Call::NoGood));
    let fixed = r.rows.iter().filter(|r| r.repaired.is_some()).count();
    let mut parts = vec![format!("{good} touchdown{}", if good == 1 { "" } else { "s" })];
    parts.push(match (bad, fixed) {
        (0, _) | (_, 0) => format!("{bad} no good"),
        _ => format!("{bad} no good ({fixed} repaired)"),
    });
    for (call, name) in [(Call::FailedBefore, "failed before too"), (Call::NoCall, "no call")] {
        if r.count(call) > 0 {
            parts.push(format!("{} {name}", r.count(call)));
        }
    }
    format!("{}. Longest streak: {}", parts.join(", "), r.streak())
}

/// Shows what happens on stderr: one moving line in a terminal, plain lines elsewhere.
pub fn watch(quiet: bool) -> Arc<dyn Ui> {
    let dumb = std::env::var_os("TERM").is_none_or(|t| t.is_empty() || t == "dumb");
    if quiet || dumb || !std::io::stderr().is_terminal() {
        return Arc::new(Plain::new(quiet, Default::default()));
    }
    Arc::new(Moving::start())
}

struct Moving {
    /// `None` while somebody answers a question.
    words: Arc<Mutex<Option<String>>>,
    end: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

const CLEAR: &str = "\r\x1b[K";

impl Moving {
    fn start() -> Moving {
        let words = Arc::new(Mutex::new(Some("Running your tests".to_string())));
        let (end, ended) = mpsc::channel();
        let shown = words.clone();
        let thread = std::thread::spawn(move || {
            const STEPS: usize = 18;
            for i in 0.. {
                {
                    // Held while it writes, so that nothing lands in the middle of a question.
                    let words = shown.lock().unwrap();
                    if let Some(w) = &*words {
                        let cols = crossterm::terminal::size().map_or(80, |s| s.0 as usize);
                        let line = format!("  {} {}", field(i % STEPS, STEPS, false, STEPS + 2), clean(w));
                        eprint!("{CLEAR}{}", fit(&line, cols.saturating_sub(1)));
                        let _ = std::io::stderr().flush();
                    }
                }
                if ended.recv_timeout(Duration::from_millis(120)) != Err(mpsc::RecvTimeoutError::Timeout) {
                    break;
                }
            }
            eprint!("{CLEAR}");
        });
        Moving { words, end: Some(end), thread: Some(thread) }
    }
}

impl Ui for Moving {
    fn event(&self, e: Event) {
        if let Event::Notice(n) = e {
            let mut words = self.words.lock().unwrap();
            if words.is_some() {
                *words = Some(n);
            }
        }
    }

    fn ask(&self, q: &Question) -> Answer {
        let before = self.words.lock().unwrap().take();
        eprint!("{CLEAR}");
        let answer = Plain::default().ask(q);
        *self.words.lock().unwrap() = before;
        answer
    }
}

impl Drop for Moving {
    fn drop(&mut self) {
        self.end.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn verdict(call: Call) -> Verdict {
        Verdict {
            call,
            reason: "2 tests fail. At your last commit, the same check passed.".into(),
            check: Some("npm test".into()),
            passed: Some(6),
            failed: vec!["login › sends mail".into(), "a\x1b[2Jb".into()],
            failed_before: vec![],
            passed_before: Some(true),
            output: vec![],
            commit: Some("abc1234 Add login".into()),
            commits_ago: Some(0),
            skipped: Some(1),
            before: Some((9, 0)),
            notes: vec!["8 tests ran here. At abc1234, 9 tests ran.".into()],
            tests: vec![
                TestFile { name: "a.test.js".into(), added: 2, removed: 1, deleted: false },
                TestFile { name: "b.test.js".into(), added: 0, removed: 9, deleted: true },
            ],
            written: vec!["Cargo.lock".into()],
            boxed: true,
            seconds: 1.25,
        }
    }

    #[test]
    fn the_record_fits_and_can_be_pasted() {
        let row = |commit: &str, call| Row {
            commit: commit.into(),
            subject: format!("Change {commit}\x1b[2J with quite a long line of words about it"),
            merge: false,
            call,
            reason: "No tests ran.".into(),
            passed: None,
            failed: vec!["a › b".into()],
            repaired: None,
        };
        let calls =
            [Call::Touchdown, Call::NoGood, Call::Touchdown, Call::Touchdown, Call::NoCall, Call::NoCall];
        let mut rows: Vec<Row> = calls.iter().enumerate().map(|(i, c)| row(&format!("abc{i}"), *c)).collect();
        rows[1].repaired = Some(("abc2".into(), 1));
        let r = Record { rows, project: "calc".into(), check: Some("npm test".into()), ..Record::default() };
        for cols in [40, 80, 300] {
            assert!(record(&r, cols).iter().all(|l| width(l) <= cols.max(76)), "{cols}");
        }
        let text: Vec<String> = record(&r, 80).iter().map(|l| plain(l)).collect();
        assert_eq!(text[1], "  calc, the last 6 commits");
        assert_eq!(text[2], "  T x T T - -");
        assert_eq!(text[3], "  3 touchdowns, 1 no good (1 repaired), 2 no call. Longest streak: 2");
        assert!(text[5].starts_with("  T abc0  TOUCHDOWN  Change abc0"), "{text:?}");
        assert!(text.contains(&"      ✗ a › b".into()), "{text:?}");
        assert!(text.contains(&"      all tests pass again in abc2, 1 commit later".into()), "{text:?}");
        assert!(text.contains(&"  abc4, abc5: No tests ran.".into()), "{text:?}");
        assert!(!text.concat().contains('\x1b'));
        record(&r, 1);
    }

    fn plain(l: &str) -> String {
        cut(l, 0, 999).1
    }

    #[test]
    fn says_it_without_colours_and_fits_every_window() {
        let calls = [Call::Touchdown, Call::NoGood, Call::FailedBefore, Call::NoCall, Call::Stopped];
        for (call, title) in
            calls.into_iter().zip(["TOUCHDOWN", "NO GOOD", "FAILED BEFORE TOO", "NO CALL", "STOPPED"])
        {
            for cols in [20, 33, 80, 300] {
                let c = card(&verdict(call), cols);
                assert!(c.iter().all(|l| width(l) <= cols), "{cols}: {c:?}");
                assert!(c.iter().any(|l| plain(l).trim() == title), "{c:?}");
            }
            card(&verdict(call), 1);
        }
        let text: Vec<String> = card(&verdict(Call::NoGood), 80).iter().map(|l| plain(l)).collect();
        // Six of eight pass, so the ball is three quarters down the field.
        assert_eq!(text[1].chars().position(|c| c == '●'), Some(2 + 6 * 38 / 8));
        assert!(text.contains(&"  ✗ login › sends mail".into()) && text.contains(&"  ✗ a[2Jb".into()));
        assert_eq!(text.iter().filter(|l| l.contains("can fix this")).count(), 1);
        assert!(text.contains(&"  test files changed since then: a.test.js (+2 -1)".into()), "{text:?}");
        assert!(text.contains(&"  test files deleted since then: b.test.js".into()), "{text:?}");
        let good: String = card(&verdict(Call::Touchdown), 80).concat();
        assert!(!good.contains("can fix this"));
        assert!(plain(&card(&verdict(Call::Touchdown), 80)[1]).ends_with("┃ ●"));
    }
}
