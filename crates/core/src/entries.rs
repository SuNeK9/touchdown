//! A second look at the entries of a project that decide what runs later, outside the sandbox.
//!
//! The sandbox closes them, but a mount on Linux cannot hold a link in its place, nor something that is not there
//! yet. An empty stand-in could be mounted over, and would stay in the project if this program is killed: an empty
//! `.git` or `.brain` changes what git and we do from then on. So nothing is made before a command. What these
//! entries are is noted, and compared when it is over.

use crate::{git, sandbox};
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard};

const NAMES: [&str; 4] = [".git", ".brain", ".mcp.json", ".touchdown"];

/// What tells one state of an entry from the next, without reading it. Where a link leads belongs to it: a new
/// link can get the number of the one that was removed, and on older Linux kernels the same time as well.
type State = Vec<(u64, i64, i64, Option<PathBuf>)>;

/// `None` if nothing is there.
fn state(p: &Path) -> Option<State> {
    let one = |p: &Path, time: bool| {
        let m = fs::symlink_metadata(p).ok()?;
        let to = m.is_symlink().then(|| fs::read_link(p).unwrap_or_default());
        Some(if time { (m.ino(), m.ctime(), m.ctime_nsec(), to) } else { (m.ino(), 0, 0, to) })
    };
    // The folder itself gets a new time with every git command.
    let mut all = vec![one(p, !p.is_dir())?];
    all.extend(
        ["config", "hooks", "commondir", "check", "rules.toml"].iter().filter_map(|f| one(&p.join(f), true)),
    );
    Some(all)
}

/// What the looks at all projects have in common. Held during each of them, so that none begins or ends its work
/// in the middle of another.
#[derive(Default)]
struct Shared {
    /// Counts, to tell what came first.
    clock: u64,
    /// Where something is made on purpose now, and whether the user does it.
    making: Vec<(PathBuf, By)>,
    /// What was made on purpose, when, and its state after that. `None` if it was removed.
    made: HashMap<PathBuf, (u64, By, Option<State>)>,
    /// Looks that have to wait until nobody makes anything there any more.
    waiting: Vec<Before>,
}

static SHARED: LazyLock<Mutex<Shared>> = LazyLock::new(Default::default);

fn shared() -> MutexGuard<'static, Shared> {
    SHARED.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum By {
    /// Typed by the user, or approved to run outside the sandbox. Nothing is moved then.
    User,
    /// A git command of the agent, with permission. It never changes what is done about another command.
    Git,
}

/// Held while something runs that may change these entries on purpose. End it with `over`.
pub(crate) struct Meant {
    root: PathBuf,
    by: By,
    before: HashMap<PathBuf, Option<State>>,
    open: bool,
}

impl Meant {
    pub fn by(root: &Path, by: By) -> Meant {
        let mut all = shared();
        all.making.push((root.into(), by));
        Meant { root: root.into(), by, before: places(root, by), open: true }
    }

    /// Returns what had to wait for this, in plain words.
    pub fn over(mut self) -> Vec<String> {
        self.end()
    }

    fn end(&mut self) -> Vec<String> {
        if !std::mem::take(&mut self.open) {
            return vec![];
        }
        let mut all = shared();
        all.clock += 1;
        for (p, now) in places(&self.root, self.by) {
            // What it did not touch was made by somebody else.
            if self.before.get(&p) != Some(&now) {
                all.meant(p, self.by, now);
            }
        }
        if let Some(i) = all.making.iter().position(|(r, by)| *r == self.root && *by == self.by) {
            all.making.remove(i);
        }
        if all.making.iter().any(|(r, _)| *r == self.root) {
            return vec![];
        }
        let waiting: Vec<Before> = all.waiting.extract_if(.., |b| b.root == self.root).collect();
        waiting.into_iter().flat_map(|mut b| b.look(Act::Tell, &all).0).collect()
    }
}

impl Drop for Meant {
    fn drop(&mut self) {
        self.end();
    }
}

/// The user agreed that the agent writes this file.
pub(crate) fn written(root: &Path, file: &Path) {
    let Some(name) = [".mcp.json", ".touchdown"].iter().find(|n| file.starts_with(root.join(n))) else {
        return;
    };
    let mut all = shared();
    all.clock += 1;
    let p = root.join(name);
    let now = state(&p);
    all.meant(p, By::Git, now);
}

/// Every link on the way to the entries, and the places at the end.
fn places(root: &Path, by: By) -> HashMap<PathBuf, Option<State>> {
    let names = if by == By::User { &NAMES[..] } else { &NAMES[..1] };
    let ways = names.iter().map(|n| root.join(n)).flat_map(|p| match p.is_symlink() {
        true => {
            let (links, end) = sandbox::way(&p);
            links.into_iter().chain([end]).collect()
        }
        false => vec![p],
    });
    ways.map(|p| (p.clone(), state(&p))).collect()
}

impl Shared {
    fn meant(&mut self, p: PathBuf, by: By, now: Option<State>) {
        self.made.insert(p, (self.clock, by, now));
    }

    /// Who made this on purpose, since `clock`.
    fn made(&self, p: &Path, clock: u64) -> Option<By> {
        self.made.get(p).filter(|(at, _, s)| *at > clock && *s == state(p)).map(|(_, by, _)| *by)
    }

    fn busy(&self, root: &Path, by: By) -> bool {
        self.making.iter().any(|(r, b)| r == root && *b == by)
    }
}

struct Entry {
    name: &'static str,
    /// Every link on the way, and where it leads.
    links: Vec<(PathBuf, PathBuf)>,
    missing: Option<Missing>,
}

/// The place at the end, if nothing was there.
struct Missing {
    at: PathBuf,
    /// What was there when it was last dealt with.
    seen: Option<State>,
    /// What was there and harmless when it had to wait.
    harmless: Option<State>,
}

/// What may be done about a change.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Act {
    /// The command was short and is over: put it right.
    Repair,
    /// It ran for long, so the user may just as well have made the change. Only say it.
    Tell,
}

/// The entries of a project before a command.
pub(crate) struct Before {
    root: PathBuf,
    /// Git runs with permission to write to its folder.
    git: bool,
    clock: u64,
    entries: Vec<Entry>,
}

impl Before {
    /// Four looks at the disk, if none of them is a link.
    pub fn note(root: &Path, git: bool) -> Before {
        let new = |at| Missing { at, seen: None, harmless: None };
        let entry = |name| {
            let p = root.join(name);
            match fs::symlink_metadata(&p) {
                Ok(m) if m.is_symlink() => {
                    let (links, end) = sandbox::way(&p);
                    let links = links.into_iter().filter_map(|l| Some((fs::read_link(&l).ok()?, l)));
                    let links = links.map(|(to, l)| (l, to)).collect();
                    let missing = fs::symlink_metadata(&end).is_err().then(|| new(end));
                    Some(Entry { name, links, missing })
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    Some(Entry { name, links: vec![], missing: Some(new(p)) })
                }
                // The sandbox keeps a real file or folder in its place.
                _ => None,
            }
        };
        let clock = shared().clock;
        Before { root: root.into(), git, clock, entries: NAMES.into_iter().filter_map(entry).collect() }
    }

    /// A look while the command goes on: says what changed, once.
    pub fn watch(&mut self) -> Vec<String> {
        self.look(Act::Tell, &shared()).0
    }

    /// The last look: says in plain words what changed and what was done about it. What somebody else may be
    /// making at this moment waits, and is told when that is over.
    pub fn over(mut self, act: Act) -> Vec<String> {
        let mut all = shared();
        let (said, waits) = self.look(act, &all);
        if waits {
            all.waiting.push(self);
        }
        said
    }

    /// Returns also whether something has to wait.
    fn look(&mut self, act: Act, all: &Shared) -> (Vec<String>, bool) {
        let (root, git, clock) = (self.root.clone(), self.git, self.clock);
        let (user, agent) = (all.busy(&root, By::User), all.busy(&root, By::Git));
        let (mut said, mut waits) = (vec![], false);
        for e in &mut self.entries {
            for (at, to) in &mut e.links {
                if fs::read_link(&at).ok().as_ref() == Some(to) {
                    continue;
                }
                let meant = all.made(at, clock) == Some(By::User);
                // Git may replace a link that belongs to the repository, but never the one to its own folder.
                let fine = e.name != ".git" && (meant || git || is_from_git(&root, at));
                if !fine && user && e.name != ".git" {
                    waits = true;
                    continue;
                }
                let act = if user || meant { Act::Tell } else { act };
                if !fine {
                    said.push(link_changed(&root, at, to, act));
                }
                if fine || act == Act::Tell {
                    // Empty if it is gone, so that it is told only once.
                    *to = fs::read_link(&at).unwrap_or_default();
                }
            }
            e.links.retain(|(_, to)| !to.as_os_str().is_empty());
            // The link itself is gone, which was told. From here on its place counts like any other.
            let at = root.join(e.name);
            if !e.links.iter().any(|(p, _)| *p == at) && e.missing.as_ref().is_none_or(|m| m.at != at) {
                e.missing = Some(Missing { seen: state(&at), at, harmless: None });
            }
            let Some(m) = &mut e.missing else { continue };
            let now = state(&m.at);
            if now == m.seen {
                continue;
            }
            if now.is_none() {
                m.seen = None;
                continue;
            }
            let half = user || agent && e.name == ".git" && act == Act::Tell;
            if half {
                // It may be half made. Only what is a danger already is told at once, and only if it can be
                // the work of the command.
                if m.harmless == now || agent && !user || !is_danger(e.name, &m.at) {
                    m.harmless = now;
                    waits = true;
                    continue;
                }
            }
            m.seen = now;
            let made = all.made(&m.at, clock);
            let act = if user || made == Some(By::User) { Act::Tell } else { act };
            said.extend(appeared(&root, e.name, &m.at, git, made.is_some(), act));
        }
        (said, waits)
    }
}

/// The name that people know, from the project folder.
fn shown(root: &Path, p: &Path) -> String {
    p.strip_prefix(root).unwrap_or(p).display().to_string()
}

fn link_changed(root: &Path, at: &Path, to: &Path, act: Act) -> String {
    let name = shown(root, at);
    let what = format!("The link `{name}` in this project changed while a command ran in the sandbox.");
    let was = format!("It led to `{}`.", to.display());
    if act == Act::Tell || !at.starts_with(root) {
        return format!("{what} {was} {LEFT}");
    }
    let there = fs::symlink_metadata(at).is_ok();
    let moved = if there { aside(root, at).map(Some) } else { Ok(None) };
    let done = moved.map_err(|e| e.to_string()).and_then(|m| match std::os::unix::fs::symlink(to, at) {
        Ok(()) => Ok(m),
        Err(e) => Err(match m {
            Some(m) => format!("{e}. What was in its place is in `{}` now", shown(root, &m)),
            None => e.to_string(),
        }),
    });
    match done {
        Ok(Some(m)) => {
            format!(
                "{what} {was} Touchdown put the link back, and moved what was in its place to `{}`. {KEPT}",
                shown(root, &m)
            )
        }
        Ok(None) => format!("{what} It was gone, and Touchdown put it back. {was}"),
        Err(e) => format!("{what} {was} Touchdown could not put it back: {e}. {LEFT}"),
    }
}

const LEFT: &str = "If that was not you, look at it before you use git or start Touchdown here again.";
const KEPT: &str =
    "Nothing was deleted. Do not run git in there. If you made this change yourself, move it back.";

/// Whether something can run or count because of this, before the user is asked.
fn is_danger(name: &str, at: &Path) -> bool {
    let has = |f: &str| fs::symlink_metadata(at.join(f)).is_ok();
    match name {
        ".git" => !starts_nothing(at),
        // Ours never has these two at the start.
        ".brain" => !at.is_dir() || at.is_symlink() || has("check") || has("rules.toml"),
        _ => false,
    }
}

/// `None` if there is nothing to say. `made` if somebody made it on purpose, as far as that can be known.
fn appeared(root: &Path, name: &str, at: &Path, git: bool, made: bool, act: Act) -> Option<String> {
    let shown_at = shown(root, at);
    let what = format!("`{shown_at}` appeared in this project while a command ran in the sandbox");
    // Made by git itself, with permission.
    if name == ".git" && git {
        return None;
    }
    if !is_danger(name, at) {
        return match name {
            _ if made => None,
            ".brain" => None,
            ".git" => Some(format!("{what}. No setting or hook in it starts a program, so it stays.")),
            // Nothing in the other two counts before the user has said yes to it, and a change of branch in
            // another terminal can bring them.
            _ if git || is_tracked(root, at) => None,
            _ => Some(format!("{what}. It stays, and Touchdown asks you before it uses it.")),
        };
    }
    let danger = match name {
        ".git" => "It has a setting or a hook that can start programs, or is no usual git folder.",
        _ => "It is not one that Touchdown made just now.",
    };
    if act == Act::Tell || !at.starts_with(root) {
        return Some(format!("{what}. {danger} {LEFT}"));
    }
    Some(match aside(root, at) {
        Ok(m) => {
            let hint = if name == ".git" {
                " A new repository needs a `git init` in a call of its own."
            } else {
                ""
            };
            format!("{what}. {danger} Touchdown moved it to `{}`. {KEPT}{hint}", shown(root, &m))
        }
        // Another look at the same time was faster.
        Err(_) if fs::symlink_metadata(at).is_err() => return None,
        Err(e) => format!("{what}. {danger} Touchdown could not move it away: {e}. {LEFT}"),
    })
}

/// Moves it to a new folder beside it, where nothing looks for it. A rename is all or nothing, so it is never lost.
fn aside(root: &Path, at: &Path) -> std::io::Result<PathBuf> {
    // A new name each time: one that exists could be a link to anywhere.
    let dir = root.join(format!("moved-by-touchdown-{}", &crate::agent::random_name()[..8]));
    fs::create_dir(&dir)?;
    let name = at.file_name().unwrap_or_default().to_string_lossy();
    let to = dir.join(name.trim_start_matches('.'));
    let done = fs::write(dir.join(".gitignore"), "*\n").and_then(|_| {
        fs::rename(at, &to).or_else(|e| {
            // A folder that its owner may not write to cannot move.
            if !fs::symlink_metadata(at)?.is_dir() {
                return Err(e);
            }
            fs::set_permissions(at, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
            fs::rename(at, &to)
        })
    });
    if done.is_err() {
        let _ = fs::remove_file(dir.join(".gitignore"));
        let _ = fs::remove_dir(&dir);
    }
    done.map(|_| to)
}

/// Whether this is a git folder as `git init` or a plain clone makes it. Only what is known counts as harmless.
fn starts_nothing(dir: &Path) -> bool {
    let kind = |f: &str| fs::symlink_metadata(dir.join(f)).ok();
    if !fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir())
        || kind("commondir").is_some()
        || kind("modules").is_some()
    {
        return false;
    }
    let samples = || {
        let Ok(mut all) = fs::read_dir(dir.join("hooks")) else { return false };
        all.all(|e| e.is_ok_and(|e| e.file_name().to_string_lossy().ends_with(".sample")))
    };
    if kind("hooks").is_some_and(|m| !m.is_dir() || !samples()) {
        return false;
    }
    match kind("config") {
        None => return true,
        Some(m) if !m.is_file() => return false,
        _ => {}
    }
    let mut c = git::command(Path::new("/"));
    c.args(["config", "--no-includes", "--list", "-z", "--file"]).arg(dir.join("config"));
    let Ok(all) = git::bytes(&mut c) else { return false };
    String::from_utf8_lossy(&all).split('\0').filter(|s| !s.is_empty()).all(|s| {
        let key = s.split('\n').next().unwrap_or("").to_lowercase();
        let (section, last) = (key.split('.').next().unwrap_or(""), key.rsplit('.').next().unwrap_or(""));
        match section {
            "core" => [
                "repositoryformatversion",
                "filemode",
                "bare",
                "logallrefupdates",
                "ignorecase",
                "precomposeunicode",
                "symlinks",
            ]
            .contains(&last),
            "extensions" => ["objectformat", "refstorage", "compatobjectformat"].contains(&last),
            "user" => ["name", "email"].contains(&last),
            "remote" => ["url", "fetch"].contains(&last),
            "branch" => ["remote", "merge"].contains(&last),
            _ => false,
        }
    })
}

/// What git's own list of the project says about this path. Commands without permission cannot change that list.
fn listed(root: &Path, at: &Path) -> Option<String> {
    let path = format!(":(literal){}", at.strip_prefix(root).ok()?.to_str()?);
    fs::symlink_metadata(root.join(".git")).ok()?;
    git::run(root, &["ls-files", "-s", "--", &path]).ok().filter(|s| !s.is_empty())
}

fn is_tracked(root: &Path, at: &Path) -> bool {
    listed(root, at).is_some()
}

/// Whether what is there now is, byte for byte, what git put there, as when the user changes the branch.
fn is_from_git(root: &Path, at: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let now = match fs::symlink_metadata(at) {
        Ok(m) if m.is_symlink() => fs::read_link(at).map(|to| to.as_os_str().as_bytes().to_vec()),
        Ok(m) if m.is_file() && m.len() < 1_000_000 => fs::read(at),
        _ => return false,
    };
    let Some(list) = listed(root, at) else { return false };
    // `100644 <name> 0<tab>path`
    let Some(blob) = list.split_whitespace().nth(1) else { return false };
    git::bytes(git::command(root).args(["cat-file", "blob", blob])).ok() == now.ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    struct Bed(PathBuf);

    impl Bed {
        fn new(name: &str) -> Bed {
            let d = std::env::temp_dir().join(format!("td-entries-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&d);
            fs::create_dir_all(d.join("app")).unwrap();
            fs::create_dir_all(d.join("out")).unwrap();
            Bed(d.canonicalize().unwrap())
        }
        fn app(&self) -> PathBuf {
            self.0.join("app")
        }
        /// The folders with what was moved.
        fn moved(&self) -> Vec<PathBuf> {
            let all = fs::read_dir(self.app()).unwrap().flatten().map(|e| e.path());
            all.filter(|p| p.to_string_lossy().contains("moved-by-touchdown-")).collect()
        }
        /// What a look says after `change`.
        fn see(&self, git: bool, act: Act, change: impl FnOnce(&Path)) -> Vec<String> {
            let mut b = Before::note(&self.app(), git);
            change(&self.app());
            if act == Act::Repair {
                return b.over(act);
            }
            let said = b.watch();
            assert!(b.watch().is_empty() && b.over(act).is_empty(), "everything is said once: {said:?}");
            said
        }
    }

    impl Drop for Bed {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn init(at: &Path) {
        fs::create_dir_all(at).unwrap();
        let mut c = git::command(at);
        git::bytes(c.args(["init", "-q", "--template="])).unwrap();
    }

    fn set(root: &Path, key: &str, value: &str) {
        git::run(root, &["config", key, value]).unwrap();
    }

    #[test]
    fn a_link_that_was_swapped_is_put_back() {
        let b = Bed::new("links");
        let app = b.app();
        fs::create_dir_all(app.join("sub/in")).unwrap();
        fs::write(b.0.join("out/f"), "old").unwrap();
        for name in NAMES {
            // Inside, outside, relative and to nowhere.
            for to in ["sub/in", b.0.join("out").to_str().unwrap(), "../out/f", "nowhere"] {
                let at = app.join(name);
                symlink(to, &at).unwrap();
                assert_eq!(b.see(false, Act::Repair, |_| {}), [""; 0]);
                let new = |at: &Path| {
                    fs::remove_file(at).unwrap();
                    fs::create_dir(at).unwrap();
                    fs::write(at.join("new"), "kept").unwrap();
                };
                // While a program goes on, it is only said.
                let said = b.see(false, Act::Tell, |_| new(&at));
                assert!(said.len() == 1 && said[0].contains(&format!("The link `{name}`")), "{said:?}");
                assert!(at.join("new").exists() && b.moved().is_empty());
                fs::remove_dir_all(&at).unwrap();
                symlink(to, &at).unwrap();

                let said = b.see(false, Act::Repair, |_| new(&at));
                assert!(said.len() == 1 && said[0].contains("put the link back"), "{said:?}");
                assert_eq!(fs::read_link(&at).unwrap(), Path::new(to));
                let moved = b.moved();
                let file = moved[0].join(name.trim_start_matches('.')).join("new");
                assert_eq!((moved.len(), fs::read_to_string(file).unwrap().as_str()), (1, "kept"));
                assert_eq!(fs::read_to_string(moved[0].join(".gitignore")).unwrap(), "*\n");
                fs::remove_dir_all(&moved[0]).unwrap();

                // Gone, or another link.
                let said = b.see(false, Act::Repair, |_| fs::remove_file(&at).unwrap());
                assert!(said[0].contains("It was gone"), "{said:?}");
                b.see(false, Act::Repair, |_| {
                    fs::remove_file(&at).unwrap();
                    symlink("/tmp", &at).unwrap();
                });
                assert_eq!(fs::read_link(&at).unwrap(), Path::new(to));
                fs::remove_dir_all(&b.moved()[0]).unwrap();
                fs::remove_file(&at).unwrap();
            }
        }
        assert_eq!(fs::read_to_string(b.0.join("out/f")).unwrap(), "old");
    }

    #[test]
    fn a_link_in_the_middle_and_a_place_at_the_end_count_too() {
        let b = Bed::new("middle");
        let app = b.app();
        for d in ["sub/in", "other"] {
            fs::create_dir_all(app.join(d)).unwrap();
        }
        symlink("sub", app.join("folder")).unwrap();
        symlink("folder/in", app.join(".git")).unwrap();
        let said = b.see(false, Act::Repair, |app| {
            fs::remove_file(app.join("folder")).unwrap();
            symlink("other", app.join("folder")).unwrap();
        });
        assert!(said.len() == 1 && said[0].contains("The link `folder`"), "{said:?}");
        assert_eq!(fs::read_link(app.join("folder")).unwrap(), Path::new("sub"));
        fs::remove_file(app.join(".git")).unwrap();
        symlink("nowhere", app.join(".git")).unwrap();
        let said = b.see(false, Act::Repair, |app| {
            init(&app.join("x"));
            set(&app.join("x"), "core.fsmonitor", "x");
            fs::rename(app.join("x/.git"), app.join("nowhere")).unwrap();
        });
        assert!(said.len() == 1 && said[0].contains("`nowhere` appeared"), "{said:?}");
        assert!(!app.join("nowhere").exists() && app.join(".git").is_symlink());
    }

    #[test]
    fn a_new_git_folder_stays_only_if_it_starts_nothing() {
        let b = Bed::new("git");
        let git = b.app().join(".git");
        let clear = || {
            let _ = fs::remove_dir_all(&git);
            b.moved().iter().for_each(|m| fs::remove_dir_all(m).unwrap());
        };
        let said = b.see(false, Act::Repair, |app| {
            init(app);
            set(app, "user.name", "t");
            set(app, "remote.origin.url", "https://example.com/x");
            set(app, "branch.main.merge", "refs/heads/main");
            fs::create_dir_all(git.join("hooks")).unwrap();
            fs::write(git.join("hooks/pre-commit.sample"), "x").unwrap();
        });
        assert!(said.len() == 1 && said[0].contains("so it stays") && git.join("HEAD").exists(), "{said:?}");
        clear();
        let write = |f: &str, text: &str| {
            init(&b.app());
            fs::create_dir_all(git.join(f).parent().unwrap()).unwrap();
            fs::write(git.join(f), text).unwrap();
        };
        type Change<'a> = Box<dyn Fn() + 'a>;
        let mut all: Vec<Change> = vec![
            Box::new(|| write("hooks/pre-commit", "x")),
            Box::new(|| write("commondir", "../other")),
            Box::new(|| write("modules/x/config", "")),
            Box::new(|| write("config", "[core\nnonsense")),
            Box::new(|| fs::write(&git, "gitdir: sub").unwrap()),
            Box::new(|| symlink("sub", &git).unwrap()),
            Box::new(|| {
                init(&b.app());
                symlink("../sub", git.join("hooks")).unwrap();
            }),
        ];
        let keys = ["core.fsmonitor", "core.hooksPath", "include.path", "filter.x.clean", "alias.st"];
        for key in
            keys.into_iter().chain(["remote.origin.uploadpack", "extensions.worktreeConfig", "core.worktree"])
        {
            let app = b.app();
            all.push(Box::new(move || {
                init(&app);
                set(&app, key, if key.starts_with("ext") { "true" } else { "x" });
            }));
        }
        for (i, make) in all.iter().enumerate() {
            let told = b.see(false, Act::Tell, |_| make());
            assert!(
                told.len() == 1 && fs::symlink_metadata(&git).is_ok() && b.moved().is_empty(),
                "{i}: {told:?}"
            );
            let _ = fs::remove_file(&git);
            clear();
            let said = b.see(false, Act::Repair, |_| make());
            assert!(said.len() == 1 && said[0].contains("Nothing was deleted"), "{i}: {said:?}");
            assert!(fs::symlink_metadata(&git).is_err(), "{i}");
            assert!(fs::symlink_metadata(b.moved()[0].join("git")).is_ok(), "{i}");
            // Git with permission made it.
            clear();
            assert!(
                b.see(true, Act::Repair, |_| make()).is_empty() && fs::symlink_metadata(&git).is_ok(),
                "{i}"
            );
            let _ = fs::remove_file(&git);
            clear();
        }
    }

    #[test]
    fn what_was_made_on_purpose_is_left_alone() {
        let b = Bed::new("meant");
        let app = b.app();
        // Our own `.brain`, made by another window.
        let said = b.see(false, Act::Repair, |app| {
            touchdown_brain::Brain::open(app, &app.join("../home")).unwrap();
        });
        assert!(said.is_empty() && app.join(".brain/mark").exists(), "{said:?}");
        fs::remove_dir_all(app.join(".brain")).unwrap();
        // One with a command or rules in it is no new one of ours.
        for f in ["check", "rules.toml"] {
            let said = b.see(false, Act::Repair, |app| {
                fs::create_dir(app.join(".brain")).unwrap();
                fs::write(app.join(".brain").join(f), "x").unwrap();
            });
            assert!(said[0].contains("moved it") && !app.join(".brain").exists(), "{said:?}");
        }
        // The user is asked before these count, so they stay.
        let said = b.see(false, Act::Repair, |app| {
            fs::write(app.join(".mcp.json"), "{}").unwrap();
            fs::create_dir(app.join(".touchdown")).unwrap();
        });
        assert!(said.len() == 2 && said.iter().all(|s| s.contains("asks you before")), "{said:?}");
        assert!(app.join(".mcp.json").exists() && app.join(".touchdown").exists());
        fs::remove_file(app.join(".mcp.json")).unwrap();
    }

    fn danger(app: &Path) {
        init(app);
        set(app, "core.hooksPath", "x");
    }

    #[test]
    fn a_link_is_known_by_where_it_leads_too() {
        let b = Bed::new("leads");
        let app = b.app();
        for d in ["one", "two"] {
            fs::create_dir(app.join(d)).unwrap();
        }
        // To nowhere, to a folder, and one inside of the entry.
        for (at, from, to) in [(".git", "a", "b"), (".git", "one", "two"), (".touchdown/hooks", "a", "b")] {
            let (entry, at) = (app.join(at.split('/').next().unwrap()), app.join(at));
            fs::create_dir_all(at.parent().unwrap()).unwrap();
            let look = |to: &str| {
                symlink(to, &at).unwrap();
                let mut now = state(&entry).unwrap();
                assert_eq!(Some(&now), state(&entry).as_ref());
                fs::remove_file(&at).unwrap();
                // As where both get the same number at the same time.
                now.iter_mut().for_each(|s| (s.0, s.1, s.2) = (1, 1, 1));
                now
            };
            assert_ne!(look(from), look(to));
            assert_eq!(look(from), look(from));
        }
    }

    #[test]
    fn what_the_user_is_making_is_not_moved_but_told() {
        let b = Bed::new("beside");
        let app = b.app();
        let note = || Before::note(&app, false);
        // A short command ends while the user's own is in the middle of it.
        let (short, mut long) = (note(), note());
        let user = Meant::by(&app, By::User);
        init(&app);
        assert!(short.over(Act::Repair).is_empty() && long.watch().is_empty(), "half made and harmless");
        set(&app, "core.hooksPath", "x");
        assert_eq!(long.watch().len(), 1, "a danger is told at once");
        let said = user.over();
        assert!(said.len() == 1 && said[0].contains("can start programs"), "{said:?}");
        assert!(app.join(".git/HEAD").exists() && b.moved().is_empty());
        assert!(long.watch().is_empty() && shared().waiting.iter().all(|w| w.root != app));
        fs::remove_dir_all(app.join(".git")).unwrap();

        // It is a danger already when the short one ends.
        let short = note();
        let user = Meant::by(&app, By::User);
        danger(&app);
        assert_eq!(short.over(Act::Repair).len(), 1);
        assert!(user.over().is_empty() && b.moved().is_empty(), "told once");
        fs::remove_dir_all(app.join(".git")).unwrap();

        // The user's own ends first. What it made stays, and is told if it is a danger: it could be the other's.
        for (make, words) in [(init as fn(&Path), 0), (danger, 1)] {
            let short = note();
            let user = Meant::by(&app, By::User);
            make(&app);
            assert!(user.over().is_empty());
            assert_eq!(short.over(Act::Repair).len(), words);
            assert!(app.join(".git").exists() && b.moved().is_empty());
            fs::remove_dir_all(app.join(".git")).unwrap();
        }

        // With two of them it is told when the last one is over.
        let short = note();
        let (one, two) = (Meant::by(&app, By::User), Meant::by(&app, By::User));
        init(&app);
        assert!(short.over(Act::Repair).is_empty() && one.over().is_empty());
        set(&app, "core.hooksPath", "x");
        assert_eq!(two.over().len(), 1);
        fs::remove_dir_all(app.join(".git")).unwrap();

        // A link to the git folder that the user changes.
        symlink("a", app.join(".git")).unwrap();
        let short = note();
        let user = Meant::by(&app, By::User);
        fs::remove_file(app.join(".git")).unwrap();
        symlink("b", app.join(".git")).unwrap();
        assert!(user.over().is_empty());
        let said = short.over(Act::Repair);
        assert!(said.len() == 1 && !said[0].contains("put the link back"), "{said:?}");
        assert_eq!(fs::read_link(app.join(".git")).unwrap(), Path::new("b"));
    }

    #[test]
    fn the_agent_cannot_turn_the_repair_off() {
        let b = Bed::new("off");
        let app = b.app();
        let note = || Before::note(&app, false);
        let gone = || !app.join(".git").exists();
        let clear = || b.moved().iter().for_each(|m| fs::remove_dir_all(m).unwrap());
        // A git command with permission beside it, before and after the change.
        let short = note();
        let git = Meant::by(&app, By::Git);
        danger(&app);
        assert_eq!(short.over(Act::Repair).len(), 1);
        assert!(gone() && git.over().is_empty());
        clear();
        let short = note();
        let git = Meant::by(&app, By::Git);
        danger(&app);
        assert!(git.over().is_empty());
        assert_eq!(short.over(Act::Repair).len(), 1);
        assert!(gone());
        clear();
        // An edit, and something of the user that began after the change or left it alone.
        let short = note();
        danger(&app);
        written(&app, &app.join("a.txt"));
        written(&app, &app.join(".mcp.json"));
        assert!(Meant::by(&app, By::User).over().is_empty());
        assert_eq!(short.over(Act::Repair).len(), 1);
        assert!(gone());
        clear();
        // What the user made once counts for nothing later.
        symlink("a", app.join(".git")).unwrap();
        let user = Meant::by(&app, By::User);
        fs::remove_file(app.join(".git")).unwrap();
        user.over();
        symlink("a", app.join(".git")).unwrap();
        let said = b.see(false, Act::Repair, |app| fs::remove_file(app.join(".git")).unwrap());
        assert!(said[0].contains("put it back") && app.join(".git").is_symlink(), "{said:?}");
        fs::remove_file(app.join(".git")).unwrap();

        // A program that goes on: its last look waits for git, and is not lost.
        let (mut long, last) = (note(), note());
        let git = Meant::by(&app, By::Git);
        danger(&app);
        assert!(long.watch().is_empty() && last.over(Act::Tell).is_empty());
        assert_eq!((git.over().len(), long.watch().len()), (1, 1));
        fs::remove_dir_all(app.join(".git")).unwrap();
        // A plain new repository, and a file with the user's yes, are no news.
        let mut long = note();
        let git = Meant::by(&app, By::Git);
        init(&app);
        git.over();
        fs::write(app.join(".mcp.json"), "{}").unwrap();
        written(&app, &app.join(".mcp.json"));
        assert!(long.watch().is_empty());
        // Changed later by somebody else.
        set(&app, "core.fsmonitor", "x");
        assert_eq!(long.watch().len(), 1);
        fs::remove_dir_all(app.join(".git")).unwrap();
        // A link that is gone, and later a folder in its place.
        symlink("a", app.join(".git")).unwrap();
        let mut long = note();
        fs::remove_file(app.join(".git")).unwrap();
        assert_eq!((long.watch().len(), long.watch().len()), (1, 0));
        danger(&app);
        assert_eq!((long.watch().len(), long.watch().len()), (1, 0));
    }

    #[test]
    fn a_change_of_branch_is_left_alone() {
        let b = Bed::new("branch");
        let app = b.app();
        init(&app);
        let commit = |app: &Path| {
            git::run(app, &["add", "-A"]).unwrap();
            git::run(app, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "x"]).unwrap();
        };
        symlink("a", app.join(".mcp.json")).unwrap();
        commit(&app);
        git::run(&app, &["checkout", "-qb", "two"]).unwrap();
        fs::remove_file(app.join(".mcp.json")).unwrap();
        symlink("b", app.join(".mcp.json")).unwrap();
        fs::create_dir(app.join(".touchdown")).unwrap();
        fs::write(app.join(".touchdown/hooks.json"), "{}").unwrap();
        commit(&app);
        git::run(&app, &["checkout", "-q", "-"]).unwrap();
        let said = b.see(false, Act::Repair, |app| {
            git::run(app, &["checkout", "-q", "two"]).unwrap();
        });
        assert!(said.is_empty() && b.moved().is_empty(), "{said:?}");
        assert_eq!(fs::read_link(app.join(".mcp.json")).unwrap(), Path::new("b"));
        // The same link by another hand.
        let said = b.see(false, Act::Repair, |app| {
            fs::remove_file(app.join(".mcp.json")).unwrap();
            symlink("c", app.join(".mcp.json")).unwrap();
        });
        assert!(
            said.len() == 1 && fs::read_link(app.join(".mcp.json")).unwrap() == Path::new("b"),
            "{said:?}"
        );
    }

    #[test]
    fn what_cannot_be_moved_is_told() {
        let b = Bed::new("stuck");
        let app = b.app();
        // A folder without rights can move after all.
        let said = b.see(false, Act::Repair, |app| {
            init(app);
            set(app, "core.fsmonitor", "x");
            fs::set_permissions(app.join(".git"), std::os::unix::fs::PermissionsExt::from_mode(0o500))
                .unwrap();
        });
        assert!(said[0].contains("moved it") && !app.join(".git").exists(), "{said:?}");
        // Whoever runs this as root may write everywhere.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let said = b.see(false, Act::Repair, |app| {
            fs::write(app.join(".git"), "gitdir: x").unwrap();
            fs::set_permissions(app, std::os::unix::fs::PermissionsExt::from_mode(0o500)).unwrap();
        });
        fs::set_permissions(&app, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
        assert!(said[0].contains("could not move it away") && app.join(".git").exists(), "{said:?}");
        assert_eq!(b.moved().len(), 1, "no empty folder is left");
    }

    /// Run by hand: `cargo test --release -p touchdown-core how_long -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn how_long_a_look_takes() {
        let b = Bed::new("time");
        let time = |what: &str| {
            let mut all: Vec<u128> = (0..2000)
                .map(|_| {
                    let t = std::time::Instant::now();
                    assert!(Before::note(&b.app(), false).over(Act::Repair).is_empty());
                    t.elapsed().as_nanos()
                })
                .collect();
            all.sort();
            println!("{what}: median {} us, 99% under {} us", all[1000] as f64 / 1e3, all[1980] as f64 / 1e3);
        };
        time("nothing there");
        init(&b.app());
        fs::create_dir(b.app().join(".brain")).unwrap();
        time("git and brain");
        fs::rename(b.app().join(".git"), b.0.join("out/git")).unwrap();
        symlink("../out/git", b.app().join(".git")).unwrap();
        time("git is a link");
    }
}
