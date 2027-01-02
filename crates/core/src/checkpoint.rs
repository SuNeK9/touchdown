//! Undo. Each turn is saved in a separate git store outside the project, so the project's own
//! history is never touched.

use crate::Result;
use crate::tools::hash;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use touchdown_models::Cancel;

const SKIP: &str = ".env\n.env.*\n.brain\nnode_modules\ntarget/\n.venv\nvenv/\n__pycache__/\ndist/\nbuild/\n.next/\n.gradle/\n*.pem\n*.key\n.DS_Store\n";

pub struct Checkpoints {
    root: PathBuf,
    store: PathBuf,
    /// Git allows one save at a time.
    saving: Mutex<()>,
    /// Names this window, because another one may be open in the same project.
    me: String,
    opened: u64,
    /// Notes about the turn that goes on now. The lock on it says that this window is still there.
    notes: Mutex<Option<Locked>>,
}

/// The first line of a window's notes, written before a turn changes anything.
#[derive(Serialize, Deserialize)]
struct Began {
    id: String,
    title: String,
    before: String,
    /// When, in milliseconds.
    then: u64,
}

/// One edit: the file, and what was in it before and after, as `hash` sees it.
#[derive(Serialize, Deserialize)]
struct Claim {
    path: String,
    old: Option<u64>,
    now: u64,
    /// When, in milliseconds. The time of the file is no help: the clock of a disk can be behind ours.
    #[serde(default)]
    at: u64,
}

/// The notes of a turn that never ended: the program was killed, or the power went. Nobody else looks at
/// them as long as this is held.
pub struct Cut {
    who: String,
    began: Began,
    claims: Vec<Claim>,
    /// When the last note was written.
    at: u64,
    _file: Locked,
}

/// A file as it was before some work.
#[derive(Clone, Debug, PartialEq)]
pub enum Old {
    /// It was not there.
    New,
    Text(Vec<u8>),
    /// There is no room to compare it.
    Large,
}

/// To compare files, their content is held in memory: at most this much of one file, and of all together.
const LARGEST: u64 = 2_000_000;
pub const ROOM: u64 = 20_000_000;

/// Whether a file of this size can be compared. If so, it takes its part of the room.
pub fn fits(size: u64, room: &mut u64) -> bool {
    let fits = size <= LARGEST.min(*room);
    *room -= if fits { size } else { 0 };
    fits
}

/// What is known about a turn that was cut off.
#[derive(Clone, Debug, PartialEq)]
pub struct CutShort {
    pub title: String,
    /// What the agent changed.
    pub files: Vec<String>,
    /// Nobody else was at `files`, so `undo` takes them back now. Otherwise they may hold the user's edits.
    pub sure: bool,
    /// Other files that changed since. A command may have done it, or the user. They stay as they are.
    pub stay: Vec<String>,
    /// If it is not sure: all of these files as they were before that turn.
    pub old: Vec<(String, Old)>,
}

/// Held while the store changes. Other windows wait. It ends by itself, also after a crash.
struct Hold<'a> {
    _here: MutexGuard<'a, ()>,
    everywhere: fs::File,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Turn {
    /// The same id as in the conversation, so both can go back together.
    #[serde(default)]
    pub id: String,
    pub before: String,
    pub after: String,
    pub title: String,
    /// The window it happened in, and when it ended, in milliseconds.
    #[serde(default)]
    pub by: String,
    #[serde(default)]
    pub at: u64,
    /// Files that changed meanwhile, but in another window.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub others: BTreeSet<String>,
}

pub(crate) fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// What a window wrote down. A line that was cut off is left out.
fn notes(file: &Path) -> (Option<Began>, Vec<Claim>) {
    let text = fs::read(file).unwrap_or_default();
    let text = String::from_utf8_lossy(&text);
    let began = text.lines().next().and_then(|l| serde_json::from_str(l).ok());
    (began, text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect())
}

fn paths(claims: Vec<Claim>) -> impl Iterator<Item = String> {
    claims.into_iter().map(|c| c.path)
}

/// Unlocks by itself. Closing the file is not enough: a program that is just being started has it open as
/// well for a moment.
struct Locked(fs::File);

impl Drop for Locked {
    fn drop(&mut self) {
        unlock(&self.0);
    }
}

pub(crate) fn unlock(file: &fs::File) {
    #[cfg(unix)]
    unsafe {
        libc::flock(std::os::fd::AsRawFd::as_raw_fd(file), libc::LOCK_UN);
    }
    #[cfg(not(unix))]
    let _ = file;
}

/// Locks the file. `None` when the disk has no locks.
pub(crate) fn lock(file: &fs::File, wait: bool) -> Option<bool> {
    #[cfg(unix)]
    loop {
        use std::os::fd::AsRawFd;
        let how = libc::LOCK_EX | if wait { 0 } else { libc::LOCK_NB };
        if unsafe { libc::flock(file.as_raw_fd(), how) } == 0 {
            return Some(true);
        }
        match std::io::Error::last_os_error().kind() {
            std::io::ErrorKind::Interrupted => {}
            std::io::ErrorKind::WouldBlock => return Some(false),
            _ => return None,
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (file, wait);
        None
    }
}

/// The notes of a window that is gone, or nothing while it is there. The lock tells it for sure: after a
/// restart another program can have the same number.
fn left_behind(path: &Path, who: &str) -> Option<Locked> {
    let file = fs::File::open(path).ok()?;
    lock(&file, false).unwrap_or_else(|| !runs(who.split('-').next().unwrap_or(""))).then(|| Locked(file))
}

/// When the last of these notes was written.
fn last(began: &Began, claims: &[Claim]) -> u64 {
    claims.last().map_or(0, |c| c.at).max(began.then)
}

/// Whether the program with this number is still there. If nobody can say, it is.
pub(crate) fn runs(pid: &str) -> bool {
    #[cfg(unix)]
    if let Some(p) = pid.parse::<i32>().ok().filter(|p| *p > 0) {
        if unsafe { libc::kill(p, 0) } == 0 {
            return !ended(p);
        }
        return std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH);
    }
    let _ = pid;
    true
}

/// Whether it has surely ended and is only listed, because nobody has asked how it ended. In a container
/// without `--init` that can stay so for good.
#[cfg(unix)]
fn ended(pid: i32) -> bool {
    #[cfg(target_os = "linux")]
    {
        fs::read(format!("/proc/{pid}/stat")).is_ok_and(|s| says_ended(&s))
    }
    #[cfg(target_os = "macos")]
    {
        let mut i: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = size_of_val(&i) as i32;
        // The 1 asks for those that ended too.
        let got = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 1, (&raw mut i).cast(), size) };
        got == size && i.pbi_status == libc::SZOMB
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = pid;
        false
    }
}

/// Reads `number (name) state ...` of Linux. The name can hold anything, and after it come only numbers. The
/// first thread alone can end too, and then the program goes on with the others.
#[cfg(any(target_os = "linux", test))]
fn says_ended(stat: &[u8]) -> bool {
    let Some(name) = stat.iter().rposition(|b| *b == b')') else { return false };
    let rest = String::from_utf8_lossy(&stat[name + 1..]);
    let all: Vec<&str> = rest.split_whitespace().collect();
    all.first() == Some(&"Z") && all.get(17).is_some_and(|threads| ["0", "1"].contains(threads))
}

impl Checkpoints {
    /// `None` when git is missing.
    pub fn open(root: &Path, folder: &Path) -> Option<Checkpoints> {
        static N: AtomicU64 = AtomicU64::new(0);
        let me = format!("{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed));
        let (store, opened) = (folder.join("undo.git"), now());
        let c = Checkpoints {
            root: root.into(),
            store,
            saving: Mutex::new(()),
            me,
            opened,
            notes: Mutex::new(None),
        };
        if !c.store.join("HEAD").exists() {
            fs::create_dir_all(&c.store).ok()?;
            c.git(&["init", "-q"]).ok()?;
        }
        fs::create_dir_all(c.store.join("info")).ok()?;
        fs::write(c.store.join("info/exclude"), SKIP).ok()?;
        Some(c)
    }

    fn git(&self, args: &[&str]) -> Result<Vec<u8>> {
        self.git_on(None, args)
    }

    fn command(&self, index: Option<&Path>, args: &[&str]) -> Command {
        let mut cmd = Command::new("git");
        cmd.args(["-c", "core.autocrlf=false", "-c", "core.quotepath=false", "-c", "gc.auto=0"])
            .args(args)
            .current_dir(&self.root)
            .env("GIT_DIR", &self.store)
            .env("GIT_WORK_TREE", &self.root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            // `[id].tsx` is a file here, and not also `i.tsx` and `d.tsx`.
            .env("GIT_LITERAL_PATHSPECS", "1")
            .env_remove("GIT_INDEX_FILE");
        if let Some(i) = index {
            cmd.env("GIT_INDEX_FILE", i);
        }
        cmd
    }

    /// With its own `index`, git leaves the one for undo alone.
    fn git_on(&self, index: Option<&Path>, args: &[&str]) -> Result<Vec<u8>> {
        let o = self.command(index, args).output().map_err(|e| format!("git: {e}"))?;
        if o.status.success() {
            Ok(o.stdout)
        } else {
            Err(String::from_utf8_lossy(&o.stderr).trim().to_string())
        }
    }

    fn text(&self, args: &[&str]) -> Result<String> {
        Ok(String::from_utf8_lossy(&self.git(args)?).trim().to_string())
    }

    fn hold(&self, cancel: &Cancel) -> Result<Hold<'_>> {
        let here = self.saving.lock().unwrap();
        let file = fs::File::create(self.store.join("window.lock")).map_err(|e| format!("undo: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            while unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                let e = std::io::Error::last_os_error();
                if !matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted) {
                    // Some network disks have no locks. Then it is as with a single window.
                    return Ok(Hold { _here: here, everywhere: file });
                }
                cancel.sleep(Duration::from_millis(20)).map_err(|e| e.message)?;
            }
        }
        #[cfg(not(unix))]
        let _ = cancel;
        // Nobody else is at work, so this is from a git that was stopped. Git would refuse to go on.
        if self.store.join("index.lock").exists() {
            self.sweep();
        }
        Ok(Hold { _here: here, everywhere: file })
    }

    /// Saves the project as it is now and returns its id.
    pub fn save(&self) -> Result<String> {
        self.save_unless(&Cancel::default())
    }

    /// As `save`, but gives up at once when the user stops. The next save then starts anew.
    pub fn save_unless(&self, cancel: &Cancel) -> Result<String> {
        let hold = self.hold(cancel)?;
        self.take(&hold, cancel)
    }

    /// Waits a moment for a save that was told to stop, so that no git goes on after the program.
    pub fn settle(&self) {
        let end = std::time::Instant::now() + Duration::from_secs(2);
        while self.saving.try_lock().is_err() && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn take(&self, hold: &Hold, cancel: &Cancel) -> Result<String> {
        // The first save takes in every file of the project. A "big" file goes straight into one pack,
        // and that is many times faster than one small file for each. Later saves are small, and each
        // would leave a pack of its own.
        let first = !self.store.join("index").exists();
        let packed = first && self.add(hold, &["-c", "core.bigFileThreshold=1"], cancel).is_ok();
        let added = if packed { Ok(()) } else { self.add(hold, &[], cancel) };
        if cancel.is_stopped() && added.is_err() {
            self.sweep();
            return Err("stopped".into());
        }
        added.or_else(|e| {
            // One unreadable file should not turn undo off.
            if e.contains("adding files failed") || e.contains("Permission denied") { Ok(()) } else { Err(e) }
        })?;
        self.text(&["write-tree"])
    }

    fn add(&self, hold: &Hold, how: &[&str], cancel: &Cancel) -> Result<()> {
        cancel.check().map_err(|e| e.message)?;
        let args = [how, &["add", "-A", "--ignore-errors", "."]].concat();
        let long = Duration::from_secs(24 * 3600);
        let mut cmd = self.command(None, &args);
        #[cfg(unix)]
        {
            use std::os::{fd::AsRawFd, unix::process::CommandExt};
            let fd = hold.everywhere.as_raw_fd();
            // Git keeps the lock as well. If this program ends first, others wait until git is done.
            unsafe {
                cmd.pre_exec(move || {
                    if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                        Err(std::io::Error::last_os_error())
                    } else {
                        Ok(())
                    }
                })
            };
        }
        #[cfg(not(unix))]
        let _ = hold;
        let o = crate::shell::run(cmd, None, long, cancel, &mut |_| {}).map_err(|e| format!("git: {e}"))?;
        if o.code == Some(0) { Ok(()) } else { Err(o.text.trim().to_string()) }
    }

    /// Half of a pack is of no use to anybody, and it can be as large as the project.
    fn sweep(&self) {
        let _ = fs::remove_file(self.store.join("index.lock"));
        for e in fs::read_dir(self.store.join("objects/pack")).into_iter().flatten().flatten() {
            if e.file_name().to_string_lossy().starts_with("tmp_") {
                let _ = fs::remove_file(e.path());
            }
        }
    }

    fn claims(&self, who: &str) -> PathBuf {
        self.store.join(format!("window-{who}.txt"))
    }

    /// The names of all windows that left notes.
    fn windows(&self) -> Vec<(String, PathBuf)> {
        let all = fs::read_dir(&self.store).into_iter().flatten().flatten().filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let who = name.strip_prefix("window-")?.strip_suffix(".txt")?.to_string();
            Some((who, e.path()))
        });
        all.collect()
    }

    fn note(&self, line: &impl Serialize, for_sure: bool) {
        use std::io::Write;
        let mut file = self.notes.lock().unwrap();
        if file.is_none() {
            let new = fs::OpenOptions::new().create(true).append(true).open(self.claims(&self.me));
            if let Ok(f) = &new {
                lock(f, true);
            }
            *file = new.ok().map(Locked);
        }
        if let (Some(Locked(f)), Ok(text)) = (&mut *file, serde_json::to_string(line)) {
            let _ = f.write_all((text + "\n").as_bytes());
            if for_sure {
                let _ = f.sync_all();
            }
        }
    }

    /// Notes how the project was before a turn changes it, so that the next start can take the turn back if
    /// this program does not get to its end.
    pub(crate) fn begin(&self, before: &str, id: &str, title: &str, then: u64) {
        self.note(&Began { id: id.into(), title: title.into(), before: before.into(), then }, true);
    }

    /// Says that this window is about to change the file, so that no other takes it for its own.
    pub(crate) fn claim(&self, path: &str, old: Option<&[u8]>, new: &[u8]) {
        self.note(&Claim { path: path.into(), old: old.map(hash), now: hash(new), at: now() }, false);
    }

    /// Turns that were cut off in windows that are gone.
    pub fn cut(&self) -> Vec<Cut> {
        let mut all = vec![];
        for (who, path) in self.windows().into_iter().filter(|w| w.0 != self.me) {
            let Some(_file) = left_behind(&path, &who) else { continue };
            match notes(&path) {
                (Some(began), claims) => {
                    let at = last(&began, &claims);
                    all.push(Cut { who, began, claims, at, _file });
                }
                // Nothing to take back. A window that has only just opened is not there yet either.
                _ if !runs(who.split('-').next().unwrap_or("")) => drop(fs::remove_file(&path)),
                _ => {}
            }
        }
        all.sort_by_key(|c| c.at);
        all
    }

    /// Finds out what a turn that was cut off changed. If its edits are surely the agent's alone, it becomes a
    /// turn as any other, and `undo` takes them back. `None` when nothing is changed. With `keep` a turn that is not
    /// sure is left for the next start.
    pub fn look_at(&self, cut: Cut, keep: bool, cancel: &Cancel) -> Result<Option<CutShort>> {
        let hold = self.hold(cancel)?;
        let after = self.take(&hold, cancel)?;
        let Cut { who, began: Began { id, title, before, then }, claims, at, _file } = cut;
        let mut turns = self.turns();
        let others = self.others(&turns, then, &who);
        // The store can have lost something with the power as well.
        let changed = self.changed(&before, &after);
        let mut sure = changed.is_ok();
        let changed: BTreeSet<String> = match changed {
            Ok(c) => c.into_iter().map(|c| c.1).collect(),
            Err(_) => claims.iter().map(|c| c.path.clone()).collect(),
        };
        let (mut files, mut stay) = (BTreeSet::new(), BTreeSet::new());
        for path in &changed {
            let mut edits = claims.iter().filter(|c| c.path == *path).peekable();
            if edits.peek().is_none() {
                if !others.contains(path) {
                    stay.insert(path.clone());
                }
                continue;
            }
            // Every edit goes on where the one before it ended, and the last one is what is there now.
            let had = |tree: &str| self.content(tree, path).map(|b| hash(&b));
            let mut now = had(&before);
            sure &= edits.all(|c| now.replace(c.now) == c.old) && now == had(&after);
            files.insert(path.clone());
        }
        let notes = self.claims(&who);
        if files.is_empty() && stay.is_empty() {
            let _ = fs::remove_file(notes);
            return Ok(None);
        }
        sure &= !files.is_empty();
        let old = match sure {
            true => vec![],
            false => {
                // Git takes one name a line, so one with a line break is only shown.
                let (odd, names): (Vec<_>, Vec<_>) =
                    files.union(&stay).cloned().partition(|f| f.contains('\n'));
                let known = self.old(names.iter().map(|f| (f.clone(), &before[..])).collect());
                let only = |f: Vec<String>| f.into_iter().map(|f| (f, Old::Large)).collect::<Vec<_>>();
                let mut old = known.unwrap_or_else(|_| only(names));
                old.extend(only(odd));
                old
            }
        };
        if sure {
            let (others, title) = (&changed - &files, title.clone());
            turns.push(Turn { id, before, after, title, by: who, at, others });
            self.write_turns(&turns)?;
        }
        if sure || !keep {
            let _ = fs::remove_file(notes);
        }
        let (files, stay) = (files.into_iter().collect(), stay.into_iter().collect());
        Ok(Some(CutShort { title, files, sure, stay, old }))
    }

    /// Files that others than `who` changed since `then`, in work that has ended or still goes on.
    fn others(&self, turns: &[Turn], then: u64, who: &str) -> BTreeSet<String> {
        let mut all = BTreeSet::new();
        for t in turns.iter().filter(|t| t.by != who && t.at >= then) {
            let theirs = self.changed(&t.before, &t.after).unwrap_or_default();
            all.extend(theirs.into_iter().map(|c| c.1).filter(|p| !t.others.contains(p)));
        }
        for (other, path) in self.windows().into_iter().filter(|w| w.0 != who) {
            let (began, claims) = notes(&path);
            // Of a window that is gone, only what it did meanwhile counts.
            if left_behind(&path, &other).is_none() || began.is_some_and(|b| last(&b, &claims) >= then) {
                all.extend(paths(claims));
            }
        }
        all
    }

    fn turns(&self) -> Vec<Turn> {
        let text = fs::read_to_string(self.store.join("turns.jsonl")).unwrap_or_default();
        text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
    }

    fn write_turns(&self, turns: &[Turn]) -> Result<()> {
        let lines: Vec<String> = turns.iter().map(|t| serde_json::to_string(t).unwrap()).collect();
        fs::write(self.store.join("turns.jsonl"), lines.join("\n") + "\n").map_err(|e| e.to_string())
    }

    /// Records a finished turn. Returns the changed files.
    pub fn finish(&self, before: &str, id: &str, title: &str) -> Result<Vec<String>> {
        self.finish_since(before, id, title, u64::MAX)
    }

    /// As `finish`, for a turn that began at `then`. What another window changed since is not part of it,
    /// unless this one claimed it as well.
    pub(crate) fn finish_since(&self, before: &str, id: &str, title: &str, then: u64) -> Result<Vec<String>> {
        let hold = self.hold(&Cancel::default())?;
        let files = self.record(&hold, before, id, title, then);
        let _ = fs::remove_file(self.claims(&self.me));
        *self.notes.lock().unwrap() = None;
        files
    }

    fn record(&self, hold: &Hold, before: &str, id: &str, title: &str, then: u64) -> Result<Vec<String>> {
        let after = self.take(hold, &Cancel::default())?;
        if after == before {
            return Ok(vec![]);
        }
        let mut turns = self.turns();
        let others = self.others(&turns, then, &self.me);
        let mine: BTreeSet<String> = paths(notes(&self.claims(&self.me)).1).collect();
        let changed = self.changed(before, &after)?.into_iter().map(|c| c.1);
        let (others, files): (BTreeSet<String>, BTreeSet<String>) =
            changed.partition(|p| others.contains(p) && !mine.contains(p));
        if files.is_empty() {
            return Ok(vec![]);
        }
        let (id, before, title, by) = (id.into(), before.into(), title.into(), self.me.clone());
        turns.push(Turn { id, before, after, title, by, at: now(), others });
        let extra = turns.len().saturating_sub(1000);
        self.write_turns(&turns[extra..])?;
        Ok(files.into_iter().collect())
    }

    /// Turns `dir`, a copy of the project as it is `now`, into the project as it was `before`. Git does
    /// the writing, because it replaces a link instead of writing through it to a file somewhere else.
    pub(crate) fn turn_back(&self, dir: &Path, before: &str, now: &str) -> Result<()> {
        let (new, old): (Vec<_>, Vec<_>) =
            self.changed(before, now)?.into_iter().partition(|(kind, _)| *kind == 'A');
        for (_, path) in new {
            let _ = fs::remove_file(dir.join(path));
        }
        let index = self.store.join(format!("look-{}.index", std::process::id()));
        let result = self.git_on(Some(&index), &["read-tree", before]).and_then(|_| {
            let prefix = format!("--prefix={}/", dir.display());
            for some in old.chunks(200) {
                let mut args = vec!["checkout-index", "-f", "-q", &prefix, "--"];
                args.extend(some.iter().map(|c| c.1.as_str()));
                self.git_on(Some(&index), &args)?;
            }
            Ok(())
        });
        let _ = fs::remove_file(&index);
        result
    }

    /// The content of a file at `then`, if it was there.
    pub(crate) fn content(&self, then: &str, path: &str) -> Option<Vec<u8>> {
        self.git(&["cat-file", "blob", &format!("{then}:{path}")]).ok()
    }

    /// Files that lost or altered lines since `before`, or are gone. Pure additions do not count.
    pub(crate) fn altered(&self, before: &str, now: &str) -> Result<Vec<String>> {
        let out = self.git(&["diff", "--numstat", "-z", "--no-renames", before, now])?;
        let text = String::from_utf8_lossy(&out).into_owned();
        let lines = text.split('\0').filter_map(|l| {
            let mut parts = l.splitn(3, '\t');
            let (_, minus, path) = (parts.next()?, parts.next()?, parts.next()?);
            (minus != "0").then(|| path.to_string())
        });
        Ok(lines.collect())
    }

    /// The difference as text, for a model to read.
    pub(crate) fn patch(&self, before: &str, now: &str) -> Result<String> {
        let out = self.git(&["diff", "--no-color", "--no-ext-diff", "--no-textconv", before, now])?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    /// Puts the project back to how it was at `then`, if every difference is `ours`. Otherwise nothing
    /// is touched: half of it would be neither the one state nor the other. Returns the files.
    pub(crate) fn put_back(&self, then: &str, ours: impl Fn(&str) -> bool) -> Result<Vec<String>> {
        let hold = self.hold(&Cancel::default())?;
        let now = self.take(&hold, &Cancel::default())?;
        let mut done = vec![];
        let list = self.changed(then, &now)?;
        if !list.iter().all(|c| ours(&c.1)) {
            return Ok(done);
        }
        for (kind, path) in list {
            match kind {
                'A' => fs::remove_file(self.root.join(&path)).map_err(|e| format!("{path}: {e}"))?,
                _ => drop(self.git(&["checkout", then, "--", &path])?),
            }
            done.push(path);
        }
        Ok(done)
    }

    pub(crate) fn changed(&self, a: &str, b: &str) -> Result<Vec<(char, String)>> {
        let out = self.git(&["diff-tree", "-r", "-z", "--no-renames", "--name-status", a, b])?;
        let text = String::from_utf8_lossy(&out).into_owned();
        let parts: Vec<&str> = text.split('\0').filter(|s| !s.is_empty()).collect();
        Ok(parts
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| (p[0].chars().next().unwrap_or('M'), p[1].to_string()))
            .collect())
    }

    /// Takes back the last turn. Files the user edited since then are never overwritten.
    pub fn undo(&self) -> Result<(String, Vec<String>)> {
        let hold = self.hold(&Cancel::default())?;
        let mut turns = self.turns();
        // What another window did since this one opened is not what the user sees here.
        let at = turns.iter().rposition(|t| t.by == self.me || t.at < self.opened);
        let at = at.ok_or(match turns.is_empty() {
            true => "There is nothing to undo.",
            false => "There is nothing to undo here. The last change was made in another window.",
        })?;
        let turn = turns.remove(at);
        let now = self.take(&hold, &Cancel::default())?;
        let files = self.take_back(std::slice::from_ref(&turn), &now)?;
        self.write_turns(&turns)?;
        Ok((turn.title, files))
    }

    /// Takes back all of these turns together. `undo` brings the files forward again.
    pub fn rewind(&self, ids: &[String]) -> Result<Vec<String>> {
        let hold = self.hold(&Cancel::default())?;
        let (mut back, kept): (Vec<Turn>, Vec<Turn>) =
            self.turns().into_iter().partition(|t| !t.id.is_empty() && ids.contains(&t.id));
        if back.is_empty() {
            return Ok(vec![]);
        }
        let now = self.take(&hold, &Cancel::default())?;
        let files = self.take_back(&back, &now)?;
        self.write_turns(&kept)?;
        let title = format!("going back before \"{}\"", back.remove(0).title);
        self.record(&hold, &now, "", &title, u64::MAX)?;
        Ok(files)
    }

    /// Every file that these turns changed, as it was before the first of them.
    pub fn before(&self, ids: &[String]) -> Result<Vec<(String, Old)>> {
        let mut turns = self.turns();
        turns.retain(|t| !t.id.is_empty() && ids.contains(&t.id));
        if turns.is_empty() {
            return Ok(vec![]);
        }
        // One git for all of them: a long conversation has hundreds.
        let heads: Vec<String> = turns.iter().map(|t| format!("{} {}\n", t.before, t.after)).collect();
        let how = ["diff-tree", "-r", "-z", "--no-renames", "--name-only", "--stdin"];
        let out = self.feed(&how, heads.concat())?;
        let out = String::from_utf8_lossy(&out).into_owned();
        let (mut rest, mut first) = (&out[..], BTreeMap::new());
        for (i, t) in turns.iter().enumerate() {
            rest = rest.strip_prefix(&heads[i][..]).unwrap_or(rest);
            while !heads.get(i + 1).is_some_and(|h| rest.starts_with(h))
                && let Some((path, more)) = rest.split_once('\0')
            {
                rest = more;
                // A name in two lines cannot be asked for below.
                if !t.others.contains(path) && !path.contains('\n') {
                    first.entry(path.to_string()).or_insert(&t.before);
                }
            }
        }
        self.old(first.into_iter().map(|(path, tree)| (path, &tree[..])).collect())
    }

    /// Each of these files as it was in the tree beside it.
    fn old(&self, files: Vec<(String, &str)>) -> Result<Vec<(String, Old)>> {
        // The sizes first, so that git never hands over a file that is too large.
        let ask = files.iter().map(|(path, tree)| format!("{tree}:{path}\n")).collect();
        let out = self.feed(&["cat-file", "--batch-check"], ask)?;
        let out = String::from_utf8_lossy(&out).into_owned();
        let (mut heads, mut room) = (out.split_terminator('\n'), ROOM);
        let (mut all, mut ask) = (vec![], vec![]);
        for (path, _) in files {
            let parts: Vec<&str> = heads.next().ok_or("git stopped early")?.split(' ').collect();
            // Anything else was not there, or it was a folder or another git project.
            let size = if let [_, "blob", size] = parts[..] { size.parse::<u64>().ok() } else { None };
            if let Some(size) = size.filter(|s| fits(*s, &mut room)) {
                ask.push((all.len(), size as usize, format!("{}\n", parts[0])));
            }
            all.push((path, if size.is_some() { Old::Large } else { Old::New }));
        }
        let out = self.feed(&["cat-file", "--batch"], ask.iter().map(|a| &a.2[..]).collect())?;
        let mut rest = &out[..];
        for (at, size, _) in ask {
            let start = rest.iter().position(|b| *b == b'\n').ok_or("git stopped early")? + 1;
            all[at].1 = Old::Text(rest.get(start..start + size).ok_or("git stopped early")?.to_vec());
            rest = rest.get(start + size + 1..).unwrap_or_default();
        }
        Ok(all)
    }

    /// Runs git with this on its input.
    fn feed(&self, args: &[&str], input: String) -> Result<Vec<u8>> {
        let mut cmd = self.command(None, args);
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        let mut git = cmd.spawn().map_err(|e| format!("git: {e}"))?;
        let mut pipe = git.stdin.take().unwrap();
        // Git answers while it still reads, so both must go on at the same time.
        let writer = std::thread::spawn(move || drop(pipe.write_all(input.as_bytes())));
        let out = git.wait_with_output().map_err(|e| format!("git: {e}"))?;
        let _ = writer.join();
        if out.status.success() { Ok(out.stdout) } else { Err("git could not read the undo store".into()) }
    }

    /// The files that are not as they were before the first of these turns.
    pub(crate) fn still_changed(&self, ids: &[String]) -> Vec<String> {
        let first = self.turns().into_iter().find(|t| !t.id.is_empty() && ids.contains(&t.id));
        let changed = first.and_then(|t| self.changed(&t.before, &self.save().ok()?).ok());
        changed.unwrap_or_default().into_iter().map(|c| c.1).collect()
    }

    /// Puts files back to how they were before the first of `turns` (oldest first) that changed them.
    /// All or nothing: one file that somebody else edited in between stops everything.
    fn take_back(&self, turns: &[Turn], now: &str) -> Result<Vec<String>> {
        let mut first: BTreeMap<String, (char, String)> = BTreeMap::new();
        let mut clash = BTreeSet::new();
        for (i, t) in turns.iter().enumerate() {
            for (kind, path) in self.changed(&t.before, &t.after)? {
                if t.others.contains(&path) {
                    continue;
                }
                first.entry(path).or_insert((kind, t.before.clone()));
            }
            let next = turns.get(i + 1).map_or(now, |n| n.before.as_str());
            let between = self.changed(&t.after, next)?;
            clash.extend(between.into_iter().map(|c| c.1).filter(|p| first.contains_key(p)));
        }
        if !clash.is_empty() {
            return Err(format!(
                "Nothing was undone: these files were edited after the agent finished, and undoing would lose that: {}",
                clash.into_iter().collect::<Vec<_>>().join(", ")
            ));
        }
        for (path, (kind, before)) in &first {
            let full = self.root.join(path);
            if *kind == 'A' {
                match fs::remove_file(&full) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(format!("{path}: {e}")),
                    _ => {}
                }
                // Leaves no empty folders behind.
                let mut dir = full.parent();
                while let Some(d) = dir.filter(|d| *d != self.root && fs::remove_dir(d).is_ok()) {
                    dir = d.parent();
                }
            } else {
                self.git(&["checkout", before, "--", path])?;
            }
        }
        Ok(first.into_keys().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Temp(PathBuf);

    impl Temp {
        fn new(name: &str) -> Temp {
            let d = std::env::temp_dir().join(format!("td-undo-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&d);
            fs::create_dir_all(d.join("project")).unwrap();
            Temp(d)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// In a container without a first process that collects them, one that was killed stays on the list.
    #[cfg(unix)]
    #[test]
    fn a_program_that_ended_but_is_still_listed_is_gone() {
        let mut c = Command::new("sleep").arg("60").spawn().unwrap();
        let pid = c.id().to_string();
        assert!(runs(&pid) && runs(&std::process::id().to_string()));
        // Another user's, whose state may be hidden, and what is no number of one program.
        assert!(["1", "0", "-1", "", "x"].into_iter().all(runs));
        unsafe { libc::kill(c.id() as i32, libc::SIGKILL) };
        // Nobody waits for it, so its number stays taken.
        let end = std::time::Instant::now() + Duration::from_secs(10);
        while runs(&pid) {
            assert!(std::time::Instant::now() < end, "it ended, and counts as running");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(unsafe { libc::kill(c.id() as i32, 0) }, 0, "it is still listed");
        c.wait().unwrap();
        assert!(!runs(&pid));
    }

    #[test]
    fn only_a_sure_state_says_that_a_program_ended() {
        let line = |name: &str, state: &str, threads: u32| {
            format!("71 ({name}) {state} 1 71 71 0 -1 4228108 113 0 0 0 0 0 0 0 20 0 {threads} 0 5126 0 0\n")
        };
        for name in ["sleep", "a) S 1", "tmux: (x)", ""] {
            assert!(says_ended(line(name, "Z", 1).as_bytes()), "{name}");
        }
        for name in ["sleep", "a) Z 1", "(Z)", ") Z 1 1 1 1"] {
            for state in ["S", "R", "D", "T", "I"] {
                assert!(!says_ended(line(name, state, 1).as_bytes()), "{name} {state}");
            }
        }
        // Its first thread ended, and others go on.
        assert!(!says_ended(line("x", "Z", 3).as_bytes()));
        for odd in [&b""[..], b"71", b"71 (x", b"71 (x)", b"71 (x) Z", b"71 (x) Z 1 71", b"\xff\xfe) \xff"] {
            assert!(!says_ended(odd), "{odd:?}");
        }
    }

    fn count(c: &Checkpoints, what: &str) -> usize {
        let text = c.text(&["count-objects", "-v"]).unwrap();
        text.lines().find_map(|l| l.strip_prefix(what)?.strip_prefix(": ")).unwrap().parse().unwrap()
    }

    #[test]
    fn the_first_save_makes_one_pack_and_undo_works_from_it() {
        let t = Temp::new("pack");
        let root = t.0.join("project");
        fs::create_dir_all(root.join("in")).unwrap();
        for i in 0..200 {
            fs::write(root.join(format!("in/{i}.txt")), format!("file {i}\n")).unwrap();
        }
        fs::write(root.join("empty"), "").unwrap();
        fs::write(root.join("windows.txt"), "one\r\ntwo\r\n").unwrap();
        let c = Checkpoints::open(&root, &t.0).unwrap();
        let before = c.save().unwrap();
        assert_eq!(count(&c, "packs"), 1);
        // Only the lists of files are on their own.
        assert!(count(&c, "count") < 10, "{}", count(&c, "count"));

        fs::write(root.join("in/7.txt"), "changed\n").unwrap();
        fs::write(root.join("windows.txt"), "one\r\n").unwrap();
        fs::remove_file(root.join("empty")).unwrap();
        fs::write(root.join("new.txt"), "new\n").unwrap();
        assert_eq!(c.finish(&before, "", "turn").unwrap().len(), 4);
        assert_eq!(count(&c, "packs"), 1, "small saves make no packs");
        assert!(c.patch(&before, &c.save().unwrap()).unwrap().contains("-file 7\n+changed"));
        assert_eq!(c.altered(&before, &c.save().unwrap()).unwrap(), ["in/7.txt", "windows.txt"]);

        c.undo().unwrap();
        assert_eq!(fs::read_to_string(root.join("in/7.txt")).unwrap(), "file 7\n");
        assert_eq!(fs::read_to_string(root.join("windows.txt")).unwrap(), "one\r\ntwo\r\n");
        assert_eq!(fs::read_to_string(root.join("empty")).unwrap(), "");
        assert!(!root.join("new.txt").exists());
        assert_eq!(c.save().unwrap(), before);
    }

    #[test]
    fn undo_takes_a_name_with_brackets_as_it_is() {
        let t = Temp::new("brackets");
        let root = t.0.join("project");
        let (page, own) = (root.join("app/[id]/page.tsx"), root.join("app/i/page.tsx"));
        for f in [&page, &own] {
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(f, "old").unwrap();
        }
        let c = Checkpoints::open(&root, &t.0).unwrap();
        let before = c.save().unwrap();
        fs::write(&page, "agent").unwrap();
        c.finish(&before, "1", "turn").unwrap();
        fs::write(&own, "the user's own work").unwrap();
        assert_eq!(c.undo().unwrap().1, ["app/[id]/page.tsx"]);
        assert_eq!(fs::read_to_string(&page).unwrap(), "old");
        assert_eq!(fs::read_to_string(&own).unwrap(), "the user's own work");
    }

    #[test]
    fn what_was_there_before_is_found_beside_another_git_project() {
        let t = Temp::new("inner");
        let root = t.0.join("project");
        for d in ["inner", "was"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        fs::write(root.join("was/file"), "in a folder").unwrap();
        fs::write(root.join("x missing"), "one").unwrap();
        let commit = || {
            for args in [&["init", "-q"][..], &["commit", "-q", "--allow-empty", "-m", "x"]] {
                let mut git = Command::new("git");
                git.args(["-c", "user.name=t", "-c", "user.email=t@localhost"]).args(args);
                assert!(git.current_dir(root.join("inner")).output().unwrap().status.success());
            }
        };
        commit();
        let c = Checkpoints::open(&root, &t.0).unwrap();
        let before = c.save().unwrap();
        commit();
        fs::remove_dir_all(root.join("was")).unwrap();
        fs::write(root.join("was"), "a file").unwrap();
        fs::write(root.join("x missing"), "two").unwrap();
        c.finish(&before, "1", "turn").unwrap();
        let old = |s: &str| Old::Text(s.into());
        let want = [
            ("inner", Old::New),
            ("was", Old::New),
            ("was/file", old("in a folder")),
            ("x missing", old("one")),
        ];
        assert_eq!(c.before(&["1".into()]).unwrap(), want.map(|(n, o)| (n.to_string(), o)));
    }

    #[test]
    fn old_files_that_are_too_large_are_only_named() {
        let t = Temp::new("large");
        let root = t.0.join("project");
        // Eleven that fit alone, but not together. The last one is small enough for the room that is left.
        let mut sizes: Vec<(String, u64)> = (10..21).map(|i| (format!("{i}"), LARGEST - 1)).collect();
        sizes.extend([("0 large".into(), LARGEST + 1), ("small".into(), 5)]);
        for (name, size) in &sizes {
            fs::File::create(root.join(name)).unwrap().set_len(*size).unwrap();
        }
        let c = Checkpoints::open(&root, &t.0).unwrap();
        let before = c.save().unwrap();
        for (name, _) in &sizes {
            fs::write(root.join(name), "now").unwrap();
        }
        fs::write(root.join("new"), "now").unwrap();
        c.finish(&before, "1", "turn").unwrap();
        let old = c.before(&["1".into()]).unwrap();
        assert_eq!(old.len(), 14);
        let is = |o: Old| old.iter().filter(|f| f.1 == o).map(|f| &f.0[..]).collect::<Vec<_>>();
        assert_eq!((is(Old::Large), is(Old::New)), (vec!["0 large", "20"], vec!["new"]));
        assert_eq!(is(Old::Text(vec![0; 5])), ["small"]);
        assert_eq!(is(Old::Text(vec![0; LARGEST as usize - 1])).len(), 10);
    }

    #[test]
    fn a_stopped_first_save_leaves_a_good_store() {
        let t = Temp::new("stopped");
        let root = t.0.join("project");
        for i in 0..8 {
            let f = fs::File::create(root.join(format!("{i}.bin"))).unwrap();
            f.set_len(100_000_000 + i).unwrap();
        }
        let c = Checkpoints::open(&root, &t.0).unwrap();
        let cancel = Cancel::default();
        let took = std::thread::scope(|s| {
            let job = s.spawn(|| c.save_unless(&cancel));
            while !c.store.join("index.lock").exists() {
                assert!(!job.is_finished());
                std::thread::sleep(Duration::from_millis(1));
            }
            let since = std::time::Instant::now();
            cancel.stop();
            assert!(job.join().unwrap().is_err());
            since.elapsed()
        });
        assert!(took < Duration::from_millis(500), "{took:?}");
        let left = fs::read_dir(c.store.join("objects/pack")).unwrap().count();
        assert!(left == 0 && !c.store.join("index.lock").exists());
        for i in 0..8 {
            fs::write(root.join(format!("{i}.bin")), "small").unwrap();
        }
        // Also when the computer went off, and nobody could tidy up.
        fs::write(c.store.join("index.lock"), "").unwrap();
        let half = c.store.join("objects/pack/tmp_pack_x");
        fs::write(&half, "half").unwrap();
        let before = c.save().unwrap();
        assert!(!half.exists());
        fs::write(root.join("1.bin"), "new").unwrap();
        assert_eq!(c.finish(&before, "", "turn").unwrap(), ["1.bin"]);
        c.undo().unwrap();
        assert_eq!(fs::read_to_string(root.join("1.bin")).unwrap(), "small");
    }

    #[test]
    fn a_turn_that_was_cut_off_can_be_taken_back() {
        let t = Temp::new("cut");
        let root = t.0.join("project");
        let write = |f: &str, text: &str| fs::write(root.join(f), text).unwrap();
        let read = |f: &str| fs::read_to_string(root.join(f)).unwrap();
        let open = || Checkpoints::open(&root, &t.0).unwrap();
        let edit = |c: &Checkpoints, f: &str, text: &str| {
            let old = fs::read(root.join(f)).ok();
            c.claim(f, old.as_deref(), text.as_bytes());
            write(f, text);
        };
        let start = |title: &str| {
            ["a", "b"].iter().for_each(|f| write(f, "old"));
            let c = open();
            c.begin(&c.save().unwrap(), "7", title, now());
            c
        };
        let look = |c: &Checkpoints, keep| {
            let mut all: Vec<_> =
                c.cut().into_iter().map(|x| c.look_at(x, keep, &Cancel::default()).unwrap()).collect();
            assert!(all.len() < 2);
            all.pop().flatten()
        };
        // While the window is there, nothing was cut off. Then its program ends without a word.
        let gone = start("one");
        edit(&gone, "a", "1");
        edit(&gone, "a", "12");
        edit(&gone, "new", "n");
        let c = open();
        assert!(c.cut().is_empty());
        drop(gone);
        // The user goes on with another file, which stays.
        write("b", "mine");
        std::thread::sleep(Duration::from_millis(5));
        let c = open();
        let s = look(&c, false).unwrap();
        assert!(s.sure && s.title == "one", "{s:?}");
        assert_eq!((s.files, s.stay), (vec!["a".to_string(), "new".into()], vec!["b".to_string()]));
        assert_eq!(look(&c, false), None);
        assert_eq!(c.undo().unwrap().1, ["a", "new"]);
        assert!(!root.join("new").exists() && read("a") == "old" && read("b") == "mine");
        // The user edited the same file since, or before the agent did.
        for early in [false, true] {
            let gone = start("two");
            if early {
                write("a", "mine");
            }
            edit(&gone, "a", "1");
            drop(gone);
            if !early {
                write("a", "1 and mine");
            }
            let c = open();
            assert!(!look(&c, true).unwrap().sure);
            let s = look(&c, false).unwrap();
            assert!(!s.sure && s.old == [("a".to_string(), Old::Text("old".into()))], "{s:?}");
            assert_eq!(look(&c, false), None);
            assert_eq!(c.undo().unwrap_err(), "There is nothing to undo.");
            assert!(read("a").contains(if early { "1" } else { "mine" }));
        }
        // Only a command ran, so nobody knows whose change it is.
        drop(start("three"));
        write("b", "?");
        let s = look(&open(), false).unwrap();
        assert!(!s.sure && s.files.is_empty() && s.stay == ["b"]);
        // It changed nothing, or came to its end.
        drop(start("four"));
        assert_eq!(look(&open(), false), None);
        let c = start("five");
        let before = c.save().unwrap();
        edit(&c, "a", "5");
        c.finish(&before, "7", "five").unwrap();
        drop(c);
        assert!(open().cut().is_empty());
        // Another window was killed while this one worked. Its file is not this one's.
        let (x, y) = (start("x"), open());
        let (began, before) = (now(), y.save().unwrap());
        std::thread::sleep(Duration::from_millis(5));
        edit(&x, "a", "x");
        drop(x);
        edit(&y, "b", "y");
        assert_eq!(y.finish_since(&before, "", "y", began).unwrap(), ["b"]);
        assert_eq!(look(&y, false).unwrap().files, ["a"]);
        fs::remove_file(y.store.join("turns.jsonl")).unwrap();
        drop(y);
        // The power went for two windows at once: each turn has its own files.
        let (x, y) = (start("x"), open());
        y.begin(&y.save().unwrap(), "8", "y", now());
        edit(&x, "a", "x");
        edit(&y, "b", "y");
        // The clock of the disk can be behind ours.
        let notes = fs::File::options().append(true).open(x.claims(&x.me)).unwrap();
        notes.set_modified(SystemTime::now() - Duration::from_secs(5)).unwrap();
        drop((x, y, notes));
        let c = open();
        let mut both: Vec<_> =
            c.cut().into_iter().map(|x| c.look_at(x, false, &Cancel::default()).unwrap().unwrap()).collect();
        both.sort_by(|a, b| a.title.cmp(&b.title));
        assert!(both.iter().all(|s| s.sure && s.stay.is_empty()), "{both:?}");
        assert_eq!(
            (&both[0].files[..], &both[1].files[..]),
            (&["a".to_string()][..], &["b".to_string()][..])
        );
    }

    #[test]
    fn two_windows_undo_only_their_own() {
        let t = Temp::new("windows");
        let root = t.0.join("project");
        let write = |f: &str, text: &str| fs::write(root.join(f), text).unwrap();
        let read = |f: &str| fs::read_to_string(root.join(f)).unwrap();
        for f in ["a", "b", "c"] {
            write(f, "old");
        }
        let one = Checkpoints::open(&root, &t.0).unwrap();
        let two = Checkpoints::open(&root, &t.0).unwrap();
        let (began, before) = (now(), one.save().unwrap());
        // The other window works meanwhile: one turn ends, the next is still going on.
        write("b", "two");
        two.claim("b", None, b"");
        assert_eq!(two.finish_since(&before, "", "two", began).unwrap(), ["b"]);
        write("c", "two");
        two.claim("c", None, b"");
        // This one only answered a question.
        assert!(one.finish_since(&before, "", "one", began).unwrap().is_empty());
        assert!(one.undo().unwrap_err().contains("another window"));
        write("a", "one");
        one.claim("a", None, b"");
        assert_eq!(one.finish_since(&before, "", "one", began).unwrap(), ["a"]);
        assert_eq!(two.undo().unwrap(), ("two".into(), vec!["b".into()]));
        assert_eq!((read("a"), read("b"), read("c")), ("one".into(), "old".into(), "two".into()));
        assert_eq!(one.undo().unwrap(), ("one".into(), vec!["a".into()]));
        assert_eq!((read("a"), read("c")), ("old".into(), "two".into()));
        // The next day everything from before can be undone, in any window.
        let before = two.save().unwrap();
        write("c", "three");
        two.finish(&before, "", "late").unwrap();
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(Checkpoints::open(&root, &t.0).unwrap().undo().unwrap().0, "late");
        // Both changed the same file: then it belongs to both.
        let (began, before) = (now(), one.save().unwrap());
        write("b", "both");
        two.claim("b", None, b"");
        one.claim("b", None, b"");
        assert_eq!(one.finish_since(&before, "", "one", began).unwrap(), ["b"]);
        assert_eq!(two.finish_since(&before, "", "two", began).unwrap(), ["b"]);
        fs::remove_file(two.store.join("turns.jsonl")).unwrap();
        // A window that crashed holds nothing back.
        write("a", "one");
        fs::write(one.claims("999999999-0"), r#"{"path":"a","old":null,"now":1}"#).unwrap();
        let before = one.turns();
        assert!(before.is_empty());
        let last = one.text(&["rev-parse", &two.save().unwrap()]).unwrap();
        write("a", "again");
        assert_eq!(one.finish_since(&last, "", "one", began).unwrap(), ["a"]);
        assert!(one.cut().is_empty() && !one.claims("999999999-0").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_file_that_cannot_be_read_does_not_stop_the_first_save() {
        use std::os::unix::fs::PermissionsExt;
        let t = Temp::new("closed");
        let root = t.0.join("project");
        for name in ["a", "closed", "z"] {
            fs::write(root.join(name), name).unwrap();
        }
        fs::set_permissions(root.join("closed"), fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read(root.join("closed")).is_ok() {
            return; // The administrator can read everything.
        }
        let c = Checkpoints::open(&root, &t.0).unwrap();
        let saved = c.save().unwrap();
        assert_eq!(c.content(&saved, "a").unwrap(), b"a");
        assert_eq!(c.content(&saved, "z").unwrap(), b"z");
    }
}
