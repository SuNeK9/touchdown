//! Plain line-by-line output, for `touchdown run`, pipes and logs.

use crate::app::diff_lines;
use crate::picture::{Picture, room};
use crate::style::{accent, clean, dim, red};
use std::io::{ErrorKind, IsTerminal, Write};
use std::sync::Mutex;
use std::time::Duration;
use touchdown_core::{Answer, Event, Question, Ui};
use touchdown_models::Cancel;

/// The answer goes to stdout and everything else to stderr, so results can be piped.
#[derive(Default)]
pub struct Plain {
    quiet: bool,
    /// Stops the work.
    stop: Cancel,
    open: Mutex<bool>,
    /// The names of the helpers.
    crew: Mutex<Vec<String>>,
}

/// Whether questions can be answered at all.
pub fn can_ask() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

/// To stderr. Nothing depends on it, so it does not matter when nobody reads it.
fn note(s: &str) {
    let _ = std::io::stderr().write_all(s.as_bytes());
}

/// Stops the work when the reader of a pipe is gone, as after `| head`, also while there is nothing to say.
/// A terminal is left out: closing its window ends the program in its own way.
pub fn stop_unread(stop: &Cancel) {
    let mut about = unsafe { std::mem::zeroed::<libc::stat>() };
    if unsafe { libc::fstat(1, &mut about) } != 0 || about.st_mode & libc::S_IFMT != libc::S_IFIFO {
        return;
    }
    let stop = stop.clone();
    std::thread::spawn(move || {
        while !stop.is_stopped() {
            // macOS says nothing about the reader unless something is asked for.
            let mut out = libc::pollfd { fd: 1, events: libc::POLLOUT, revents: libc::POLLOUT };
            unsafe { libc::poll(&mut out, 1, 0) };
            if out.revents & (libc::POLLERR | libc::POLLHUP) != 0 {
                stop.stop();
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    });
}

/// One line from the terminal, or nothing once the work is stopped.
fn typed(stop: &Cancel) -> Option<String> {
    let mut line = vec![];
    let mut wait = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
    while !stop.is_stopped() {
        if unsafe { libc::poll(&mut wait, 1, 100) } < 1 {
            continue;
        }
        // Without a buffer, so that nothing is left in one while `poll` waits for more.
        let mut b = 0u8;
        match unsafe { libc::read(0, (&raw mut b).cast(), 1) } {
            1 if b != b'\n' => line.push(b),
            -1 if std::io::Error::last_os_error().kind() == ErrorKind::Interrupted => {}
            _ => return Some(String::from_utf8_lossy(&line).into_owned()),
        }
    }
    None
}

impl Plain {
    pub fn new(quiet: bool, stop: Cancel) -> Self {
        Plain { quiet, stop, ..Default::default() }
    }

    /// To stdout. When nobody can read it any more, the work stops.
    fn say(&self, s: &str) {
        let mut out = std::io::stdout().lock();
        if let Err(e) = out.write_all(s.as_bytes()).and_then(|_| out.flush()) {
            self.stop.stop();
            if e.kind() != ErrorKind::BrokenPipe {
                note(&format!("The answer could not be written: {e}\n"));
            }
        }
    }

    fn log(&self, s: &str) {
        let mut open = self.open.lock().unwrap();
        if std::mem::take(&mut *open) {
            self.say("\n");
        }
        if !self.quiet {
            note(&format!("{s}\n"));
        }
    }
}

impl Ui for Plain {
    fn event(&self, e: Event) {
        match e {
            Event::Text(t) => {
                self.say(&clean(&t));
                *self.open.lock().unwrap() = true;
            }
            Event::TextEnd => {
                if std::mem::take(&mut *self.open.lock().unwrap()) {
                    self.say("\n");
                }
            }
            Event::ToolEnd { title, ok, summary, diff, .. } => {
                let mark = if ok { accent("•") } else { red("•") };
                self.log(&format!("{mark} {} {}", clean(&title), dim(&clean(&summary))));
                diff_lines(&diff, 20, 100).iter().for_each(|l| self.log(l));
            }
            Event::Picture { bytes, .. } if !self.quiet && std::io::stderr().is_terminal() => {
                if let (Some(p), Ok((c, r))) = (Picture::read(&bytes), crossterm::terminal::size()) {
                    let size = room(p.shape(), c as usize, r as usize);
                    p.lines(size, 1.0, 0.0).iter().for_each(|l| self.log(&format!("  {l}")));
                }
            }
            Event::Crew(all) => {
                *self.crew.lock().unwrap() = all.into_iter().map(|m| m.name).collect();
                let names = self.crew.lock().unwrap().join(", ");
                self.log(&format!("{} {}", accent("•"), clean(&format!("Agents at work: {names}"))));
            }
            // Only what they did; several answers at once would be unreadable.
            Event::Member(i, e) => {
                if let Event::ToolEnd { title, ok, summary, .. } = *e {
                    let mark = if ok { accent("•") } else { red("•") };
                    let name = self.crew.lock().unwrap().get(i).cloned().unwrap_or_default();
                    let what = clean(&format!("{name}: {title}"));
                    self.log(&format!("  {mark} {what} {}", dim(&clean(&summary))));
                }
            }
            Event::MemberEnd(i, ok, words) => {
                let mark = if ok { accent("✓") } else { red("✗") };
                let name = self.crew.lock().unwrap().get(i).cloned().unwrap_or_default();
                self.log(&format!("  {mark} {}", clean(&format!("{name}: {words}"))));
            }
            Event::Notice(n) | Event::Retry(n) => self.log(&dim(&clean(&n))),
            _ => {}
        }
    }

    fn ask(&self, q: &Question) -> Answer {
        if !can_ask() {
            return Answer::No(Some("nobody is here to approve this".into()));
        }
        // Several agents may have a question at the same time, and an answer belongs to one of them.
        static ONE: Mutex<()> = Mutex::new(());
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        if self.stop.is_stopped() {
            return Answer::No(None);
        }
        // What was typed before the question is on the screen does not answer it.
        unsafe { libc::tcflush(0, libc::TCIFLUSH) };
        let (title, detail, reason) = (clean(&q.title), clean(&q.detail), dim(&clean(&q.reason)));
        note(&format!("\n{title}\n{detail}\n{reason}\nAllow? [y/N] "));
        let said = typed(&self.stop).unwrap_or_default();
        if matches!(said.trim().to_lowercase().as_str(), "y" | "yes") {
            Answer::Yes
        } else {
            Answer::No(None)
        }
    }
}
