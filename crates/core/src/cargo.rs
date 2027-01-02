//! Cargo in the sandbox. A package that Cargo has unpacked is built again and again without another look at it,
//! also outside the sandbox. So commands only read the user's packages. Where a project needs one that is not
//! there, it gets a folder of its own that shows the user's packages and takes new ones, and a build folder.

use crate::config::{private_folder, user_home};
use crate::sandbox::Limits;
use crate::trust::fingerprint_text;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};
use toml::{Table, Value};

/// After this time without use, the folder of a project is removed.
const UNUSED: Duration = Duration::from_secs(14 * 24 * 60 * 60);
/// Git writes the files of a fresh copy in any order. Closer together than this, none counts as newer.
const TOGETHER: Duration = Duration::from_secs(5);

/// The folders of all projects. Commands in the sandbox can write in that of their own project, but not here.
pub(crate) fn place() -> PathBuf {
    user_home().join(".cache/touchdown/cargo")
}

/// The user's folder for Cargo, also where they moved it to.
fn users() -> PathBuf {
    let home = std::env::var_os("HOME").map_or_else(user_home, PathBuf::from);
    std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && !p.starts_with(place()))
        .unwrap_or_else(|| home.join(".cargo"))
}

/// The user's sign-in to registries, which can publish.
pub(crate) fn sign_in() -> Vec<PathBuf> {
    ["credentials", "credentials.toml"].iter().map(|f| users().join(f)).collect()
}

/// The user's packages, if they lie where commands may write, such as in the project.
pub(crate) fn inside(write: &[PathBuf]) -> Vec<PathBuf> {
    let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.into());
    let all = ["registry", "git"].map(|f| users().join(f));
    all.into_iter().filter(|p| write.iter().any(|w| real(p).starts_with(real(w)))).collect()
}

/// The project's own folder, ready to use, if this command may need packages that the user does not have.
pub(crate) fn own(argv: &[String], root: &Path) -> Option<PathBuf> {
    static CLEAN: std::sync::Once = std::sync::Once::new();
    CLEAN.call_once(|| drop(std::thread::spawn(|| clean(&place()))));
    let root = root.canonicalize().ok()?;
    let (users, line) = (users(), argv.join(" "));
    let note = Note::read(&root);
    let print = state(&root, &users);
    let folder = place().join(note.key());
    if note.own.as_ref() != Some(&print) {
        let ready = projects(&root, &line).map(|all| {
            all.iter().all(|dir| Project::read(dir).is_some_and(|p| p.ready(&users, &folder).is_some()))
        });
        if ready.unwrap_or(false) {
            return None;
        }
    }
    private_folder(&place()).ok()?;
    note.save();
    let _one = lock(&note.file(), true);
    // Once more: it may have been removed until now, as one that nobody uses.
    note.save();
    private_folder(&folder).ok()?;
    fill(&folder.join("home"), &users, &root);
    Some(folder)
}

/// Points Cargo to that folder. Before 1.91, Cargo does not know the second name and builds in the project.
pub(crate) fn point(c: &mut Command, own: &Path) {
    c.env("CARGO_HOME", own.join("home")).env("CARGO_BUILD_BUILD_DIR", own.join("build"));
}

/// Whether Cargo wanted to add to the user's packages. From then on the project has its own.
pub(crate) fn refused(text: &str, root: &Path) -> bool {
    const NO: &[&str] = &["Operation not permitted", "Permission denied", "Read-only file system"];
    let users = users();
    let real = users.canonicalize().unwrap_or_else(|_| users.clone());
    let places = [&users, &real].map(|u| ["registry", "git"].map(|f| format!("{}/", u.join(f).display())));
    // Cargo names the place, and the reason in the same line or in a paragraph below.
    let mut lines = text.lines().filter(|l| !l.is_empty() && *l != "Caused by:").peekable();
    let mut near = false;
    while let Some(l) = lines.next() {
        let why = |l: &str| NO.iter().any(|n| l.contains(n));
        let place = places.iter().flatten().any(|p| l.contains(p));
        let cargo = l.contains("failed to ") && (why(l) || lines.peek().is_some_and(|l| why(l)));
        // Since 1.101, git itself can say it: `error: cannot open '…/FETCH_HEAD': Read-only file system`.
        let git = ["error: ", "fatal: "].iter().any(|s| l.trim_start().starts_with(s)) && why(l);
        near |= place && (cargo || git);
    }
    let Ok(root) = root.canonicalize() else { return false };
    if near {
        let own = Some(state(&root, &users));
        let _ = private_folder(&place());
        Note { root, own }.save();
    }
    near
}

/// What to tell the agent and the user then.
pub(crate) const CLOSED: &str = "Cargo needs packages that are not unpacked in the user's folder for them, which can only be read in the sandbox. The next command in this project uses a separate folder, where they can be added.";

/// What we remember about a project, in a file next to its folder. The time of the file is that of the last use.
struct Note {
    root: PathBuf,
    /// Cargo was refused in this state of things.
    own: Option<String>,
}

impl Note {
    fn read(root: &Path) -> Note {
        let mut n = Note { root: root.into(), own: None };
        let text = std::fs::read_to_string(n.file()).unwrap_or_default();
        n.own = text.lines().nth(1).map(String::from);
        n
    }

    fn key(&self) -> String {
        let name = self.root.file_name().map_or("project".into(), |n| n.to_string_lossy());
        let name: String = name.chars().filter(|c| c.is_ascii_alphanumeric() || "-_".contains(*c)).collect();
        format!("{}-{}", crate::text::head(&name, 40), fingerprint_text(&self.root.to_string_lossy()))
    }

    fn file(&self) -> PathBuf {
        place().join(format!("{}.used", self.key()))
    }

    fn save(&self) {
        let text = format!("{}\n{}", self.root.display(), self.own.as_deref().unwrap_or_default());
        let _ = std::fs::write(self.file(), text);
    }
}

/// Held while the folder that belongs to this note is filled or removed.
fn lock(note: &Path, wait: bool) -> Option<std::fs::File> {
    let f = std::fs::File::open(note).ok()?;
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        let how = if wait { libc::LOCK_EX } else { libc::LOCK_EX | libc::LOCK_NB };
        if unsafe { libc::flock(f.as_raw_fd(), how) } != 0 {
            return None;
        }
    }
    Some(f)
}

/// Changes when the lock file does, or when the user gets new packages.
fn state(root: &Path, users: &Path) -> String {
    let lock = std::fs::read_to_string(root.join("Cargo.lock")).unwrap_or_default();
    fingerprint_text(&format!("{lock}{:?}", kept(users).iter().map(|d| time(d)).collect::<Vec<_>>()))
}

/// The folders that change when a package comes or goes.
fn kept(users: &Path) -> Vec<PathBuf> {
    let mut all: Vec<PathBuf> =
        ["registry/index", "registry/cache", "registry/src", "git/db", "git/checkouts"]
            .iter()
            .flat_map(|f| folders(&users.join(f)))
            .collect();
    all.sort();
    all
}

fn folders(at: &Path) -> Vec<PathBuf> {
    let all = std::fs::read_dir(at).into_iter().flatten().flatten();
    all.map(|e| e.path()).filter(|p| p.is_dir()).collect()
}

fn time(p: &Path) -> Option<SystemTime> {
    p.metadata().ok()?.modified().ok()
}

/// Links the user's packages and copies the lists of what there is, because Cargo writes to those. This runs in
/// a sandbox that opens only the new folder: a command could have put links there that lead somewhere else.
const FILL: &str = r#"u=$1; at=$2; cp=$3; config=$4; shift 4
mkdir -p "$at/registry/index" "$at/git/db" && cd "$at" || exit
touch .linking
for f in bin $config; do [ ! -e "$u/$f" ] || ln -s "$u/$f" . ; done
for k in registry/cache registry/src git/checkouts; do
  for d in "$u/$k"/*/; do
    [ -d "$d" ] || continue
    d=${d%/}; n=$k/${d##*/}
    mkdir -p "$n"
    find -L "$n" -maxdepth 1 -type l -exec rm {} +
    find "$d" -mindepth 1 -maxdepth 1 | while IFS= read -r p; do
      n=${p##*/}
      case $k in
        registry/src) [ -s "$p/.cargo-ok" ] || continue;;
        git/checkouts) [ -e "$p/.cargo-ok" ] || continue;;
      esac
      [ -e "$k/${d##*/}/$n" ] || printf '%s\0' "$p"
    done | xargs -0 sh -c 'to=$1; shift; [ $# = 0 ] || ln -s "$@" "$to"' sh "$n"
  done
done
for d in "$u"/registry/index/*/ "$@"; do
  [ -d "$d" ] || continue
  d=${d%/}; n=${d#"$u"/}
  if [ -e .linked ] && [ -d "$n" ]; then
    (cd "$d" && find . -type f -newer "$at/.linked") | while IFS= read -r f; do
      mkdir -p "$n/${f%/*}"; cp "$d/$f" "$n/$f.new" && mv -f "$n/$f.new" "$n/$f"
    done
  else
    rm -rf "$n"; cp $cp "$d" "$n"
  fi
done
mv -f .linking .linked
"#;

fn fill(home: &Path, users: &Path, root: &Path) {
    // Every place where it can be named: the folder's name starts with that of the repository.
    let read = |f: &str| std::fs::read_to_string(root.join(f)).unwrap_or_default().to_lowercase();
    let text = read("Cargo.lock") + &read("Cargo.toml");
    let named = |d: &PathBuf| {
        let name = name(d).to_lowercase();
        text.is_empty() || text.contains(name.rsplit_once('-').map_or(&*name, |n| n.0))
    };
    let repos: Vec<PathBuf> = folders(&users.join("git/db")).into_iter().filter(named).collect();
    let there = |r: &PathBuf| home.join("git/db").join(name(r)).exists();
    let since = time(&home.join(".linked"));
    if since.is_some() && kept(users).iter().all(|d| time(d) < since) && repos.iter().all(there) {
        return;
    }
    // Cargo looks in `.cargo` of all folders above the project too, and would read these settings twice.
    let twice = users.file_name().is_some_and(|n| n == ".cargo")
        && users.parent().is_some_and(|p| root.starts_with(p.canonicalize().unwrap_or_else(|_| p.into())));
    let text = |p: &Path| p.to_string_lossy().into_owned();
    let mut argv = ["/bin/sh", "-c", FILL, "sh"].map(String::from).to_vec();
    argv.extend([text(users), text(home)]);
    // On the Mac, a copy takes no space until it changes.
    argv.push(if cfg!(target_os = "macos") { "-Rc" } else { "-R" }.into());
    argv.push(if twice { "" } else { "config config.toml" }.into());
    argv.extend(repos.iter().map(|p| text(p)));
    let limits =
        Limits { write: home.parent().map(Path::to_path_buf).into_iter().collect(), ..Limits::default() };
    let Some(mut c) = crate::sandbox::wrap(&argv, &limits) else { return };
    let path = std::env::var("PATH").unwrap_or_default();
    let _ = c.env("PATH", format!("/usr/bin:/bin:{path}")).current_dir("/").output();
}

/// Removes the folders of projects that are gone or were not used for a while. Only ones that we made, and never
/// through a link: commands cannot put one in the place of such a folder, and links in it are removed themselves.
fn clean(at: &Path) {
    if at.is_symlink() {
        return;
    }
    for e in std::fs::read_dir(at).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(key) = name.strip_suffix(".used") else { continue };
        let root = std::fs::read_to_string(e.path()).unwrap_or_default();
        let note = Note { root: root.lines().next().unwrap_or_default().into(), own: None };
        let old = || {
            let since = time(&e.path()).and_then(|t| t.elapsed().ok());
            !note.root.exists() || since.is_some_and(|s| s > UNUSED)
        };
        if note.key() != key || !old() {
            continue;
        }
        let Some(_one) = lock(&e.path(), false).filter(|_| old()) else { continue };
        let folder = at.join(key);
        if folder.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            let _ = std::fs::remove_dir_all(&folder);
        }
        if folder.symlink_metadata().is_err() {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// The folders with the Cargo projects that a command in `root` can mean. `None` if nobody can tell.
fn projects(root: &Path, line: &str) -> Option<Vec<PathBuf>> {
    let mut words = line
        .split(|c: char| c.is_whitespace() || ";&|()=".contains(c))
        .map(|w| w.trim_matches(['"', '\'']))
        .filter(|w| !w.is_empty());
    let (mut at, mut seen) = (root.to_path_buf(), vec![root.to_path_buf()]);
    while let Some(w) = words.next() {
        if !matches!(w, "cd" | "pushd" | "-C" | "--manifest-path" | "--directory") {
            continue;
        }
        let Some(to) = words.next().map(|p| at.join(p)) else { continue };
        let dir = if w == "--manifest-path" { to.parent()?.to_path_buf() } else { to };
        match dir.canonicalize() {
            Ok(d) => {
                seen.push(d.clone());
                at = if w == "--manifest-path" { at } else { d };
            }
            // It may be made by the command itself, or named by a variable.
            Err(_) if line.contains("cargo") => return None,
            Err(_) => {}
        }
    }
    let above = |d: &PathBuf| d.ancestors().find(|a| a.join("Cargo.toml").exists()).map(Path::to_path_buf);
    let mut found: Vec<PathBuf> = seen.iter().filter_map(above).collect();
    if found.is_empty() {
        // A script or another tool can start Cargo further down, as Tauri does.
        let open =
            |d: &PathBuf| !name(d).starts_with('.') && !["node_modules", "target"].contains(&&*name(d));
        let near: Vec<PathBuf> = folders(root).into_iter().filter(open).collect();
        let far = near.iter().flat_map(|d| folders(d)).filter(open);
        found = near.iter().cloned().chain(far).filter(|d| d.join("Cargo.toml").exists()).collect();
    }
    found.sort();
    found.dedup();
    Some(found)
}

fn name(p: &Path) -> String {
    p.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

fn table(file: &Path) -> Option<Table> {
    std::fs::read_to_string(file).ok()?.parse().ok()
}

struct Manifest {
    dir: PathBuf,
    is: Table,
    /// It belongs to the workspace, so its tests can be built.
    member: bool,
}

/// One entry for a dependency.
struct Needs<'a> {
    name: &'a str,
    path: Option<&'a str>,
    /// It is optional, or only for some systems.
    sometimes: bool,
    dev: bool,
    /// The workspace says what it is.
    shared: bool,
}

fn same_name(a: &str, b: &str) -> bool {
    a.replace('_', "-") == b.replace('_', "-")
}

/// All dependencies in a `Cargo.toml`. `shared` are those that the workspace describes for its members.
fn needs<'a>(m: &'a Table, shared: Option<&'a Table>) -> Vec<Needs<'a>> {
    let mut all = vec![];
    let mut from = |t: &'a Table, some: bool| {
        for (kind, list) in t {
            let dev = matches!(kind.as_str(), "dev-dependencies" | "dev_dependencies");
            if !dev && !matches!(kind.as_str(), "dependencies" | "build-dependencies" | "build_dependencies")
            {
                continue;
            }
            for (key, is) in list.as_table().into_iter().flatten() {
                let whole = shared.and_then(|s| s.get(key)).filter(|_| is.get("workspace").is_some());
                let word = |k: &str| whole.unwrap_or(is).get(k).and_then(Value::as_str);
                let (name, path) = (word("package").unwrap_or(key), word("path"));
                let sometimes = some || is.get("optional").and_then(Value::as_bool).unwrap_or(false);
                all.push(Needs { name, path, sometimes, dev, shared: whole.is_some() });
            }
        }
    };
    from(m, false);
    for (_, t) in m.get("target").and_then(Value::as_table).into_iter().flatten() {
        t.as_table().into_iter().for_each(|t| from(t, true));
    }
    all
}

struct Project {
    root: PathBuf,
    all: Vec<Manifest>,
    /// It has packages that are not files of the user.
    foreign: bool,
}

impl Project {
    /// The workspace around the `Cargo.toml` in `dir`. `None` if something cannot be read.
    fn read(dir: &Path) -> Option<Project> {
        let first = table(&dir.join("Cargo.toml"))?;
        let out = |w: &Value, at: &Path| list(w, "exclude").iter().any(|e| dir.starts_with(at.join(e)));
        let mut root = dir.to_path_buf();
        if let Some(p) = first.get("package").and_then(|p| p.get("workspace")).and_then(Value::as_str) {
            root = dir.join(p).canonicalize().ok()?;
        } else if first.get("workspace").is_none() {
            for a in dir.ancestors().skip(1).filter(|a| a.join("Cargo.toml").exists()) {
                if let Some(w) = table(&a.join("Cargo.toml"))?.get("workspace") {
                    root = if out(w, a) { root } else { a.into() };
                    break;
                }
            }
        }
        let top = table(&root.join("Cargo.toml"))?;
        if top.contains_key("replace") {
            return None;
        }
        let space = top.get("workspace");
        let out = space.map_or(vec![], |w| list(w, "exclude"));
        let shared = space.and_then(|w| w.get("dependencies")).and_then(Value::as_table);
        let mut left = vec![root.clone(), dir.to_path_buf()];
        for m in space.map_or(vec![], |w| list(w, "members")) {
            left.extend(matching(&root, m)?);
        }
        let patches =
            top.get("patch").and_then(Value::as_table).into_iter().flatten().filter_map(|p| p.1.as_table());
        let mut foreign = false;
        for is in patches.chain(shared).flat_map(|t| t.values()) {
            left.extend(is.get("path").and_then(Value::as_str).map(|p| root.join(p)));
        }
        let (mut all, mut seen): (Vec<Manifest>, _) = (vec![], HashSet::new());
        while let Some(d) = left.pop() {
            let d = d.canonicalize().ok()?;
            if !seen.insert(d.clone()) {
                continue;
            }
            let is = table(&d.join("Cargo.toml"))?;
            for n in needs(&is, shared) {
                match n.path {
                    Some(p) if !n.shared => left.push(d.join(p)),
                    p => foreign |= p.is_none(),
                }
            }
            let member = d.starts_with(&root) && !out.iter().any(|o| d.starts_with(root.join(o)));
            all.push(Manifest { dir: d, is, member });
        }
        Some(Project { root, all, foreign })
    }

    /// Whether the user's packages are all that Cargo needs here. `None` if not, or if nobody can tell.
    fn ready(&self, users: &Path, own: &Path) -> Option<()> {
        for d in self.root.ancestors().map(|a| a.join(".cargo")).chain([users.into()]) {
            for f in ["config.toml", "config"].map(|f| d.join(f)).iter().filter(|f| f.exists()) {
                let c = table(f)?;
                let source = c.get("source").and_then(Value::as_table);
                if source.is_some_and(|s| s.values().any(|s| s.get("directory").is_some())) {
                    // The packages lie in the project.
                    return Some(());
                }
            }
        }
        let file = self.root.join("Cargo.lock");
        if !file.exists() && !self.foreign {
            return Some(());
        }
        let text = std::fs::read_to_string(&file).ok()?;
        let written = time(&file)?;
        let changed = self.all.iter().map(|m| time(&m.dir.join("Cargo.toml"))).max()??;
        if changed > written + TOGETHER && !self.built_since(changed, own) {
            return None;
        }
        let lock = packages(&text)?;
        self.fits(&lock, users)?;
        // Packages for other systems are in the list too, but Cargo gets them only when it needs them.
        (lock.iter().all(|p| p.there(users)) || self.built_since(written, own)).then_some(())
    }

    /// Whether something was built with the user's packages after that. Then Cargo had all it needed, and the
    /// lock file fits.
    fn built_since(&self, when: SystemTime, own: &Path) -> bool {
        let at = std::env::var_os("CARGO_TARGET_DIR").map_or_else(|| "target".into(), PathBuf::from);
        let mut all = folders(&self.root.join(at));
        all.extend(all.iter().flat_map(|p| folders(p)).collect::<Vec<_>>());
        let new = |p: &Path| time(p).is_some_and(|t| t > when);
        // Every build changes the outer folders, also one with packages of its own.
        if !folders(&own.join("build")).iter().any(|p| new(p)) && all.iter().any(|p| new(p)) {
            return true;
        }
        let mut parts: Vec<PathBuf> =
            all.iter().flat_map(|p| [".fingerprint", "deps", "build"].map(|f| p.join(f))).collect();
        for _ in 0..4 {
            if parts.iter().any(|p| new(p)) {
                return true;
            }
            parts = parts.iter().flat_map(|p| folders(p)).collect();
        }
        false
    }

    /// Everything that the project names is in the lock file, and what it needs on every system is there.
    fn fits(&self, lock: &[Package], users: &Path) -> Option<()> {
        for m in &self.all {
            let Some(name) = m.is.get("package").and_then(|p| p.get("name")).and_then(Value::as_str) else {
                continue;
            };
            let p = lock.iter().find(|p| p.name == name && p.source.is_none())?;
            let named =
                |n: &Needs| p.needs.iter().any(|d| same_name(d.split(' ').next().unwrap_or(d), n.name));
            let there = |n: &Needs| lock.iter().any(|p| same_name(&p.name, n.name) && p.there(users));
            let known = |n: &Needs| named(n) && (n.sometimes || there(n));
            let shared = self.shared();
            if !needs(&m.is, shared).iter().all(|n| known(n) || !m.member && (n.dev || n.sometimes)) {
                return None;
            }
        }
        Some(())
    }

    fn shared(&self) -> Option<&Table> {
        let top = self.all.iter().find(|m| m.dir == self.root)?;
        top.is.get("workspace")?.get("dependencies")?.as_table()
    }
}

fn list<'a>(t: &'a Value, key: &str) -> Vec<&'a str> {
    t.get(key).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect()
}

/// The folders with a `Cargo.toml` that a member such as `crates/*` stands for.
fn matching(root: &Path, member: &str) -> Option<Vec<PathBuf>> {
    let mut at = vec![root.to_path_buf()];
    for part in member.split('/').filter(|p| !p.is_empty()) {
        if part.contains("**") || part.contains(['[', '?']) {
            return None;
        }
        let Some((a, b)) = part.split_once('*') else {
            at.iter_mut().for_each(|d| d.push(part));
            continue;
        };
        let fits = |d: &PathBuf| {
            let n = name(d);
            n.len() >= a.len() + b.len() && n.starts_with(a) && n.ends_with(b)
        };
        at = at.iter().flat_map(|d| folders(d)).filter(fits).collect();
    }
    at.retain(|d| !member.contains('*') || d.join("Cargo.toml").exists());
    Some(at)
}

struct Package {
    name: String,
    version: String,
    source: Option<String>,
    needs: Vec<String>,
}

impl Package {
    /// Where the user has it unpacked.
    fn folder(&self, users: &Path) -> Option<PathBuf> {
        let source = self.source.as_deref()?;
        let (kind, url) = source.split_once('+')?;
        if kind == "git" {
            let (url, commit) = url.split_once('#')?;
            let repo =
                url.split('?').next()?.trim_end_matches('/').trim_end_matches(".git").rsplit('/').next()?;
            let ours = |d: &PathBuf| {
                name(d).rsplit_once('-').is_some_and(|n| n.0.eq_ignore_ascii_case(repo))
                    && users.join("git/db").join(name(d)).exists()
            };
            let all = folders(&users.join("git/checkouts")).into_iter().filter(ours);
            return all
                .flat_map(|d| folders(&d))
                .find(|d| name(d).len() > 6 && commit.starts_with(&name(d)) && d.join(".cargo-ok").exists());
        }
        // The folder of crates.io can have the name of a mirror.
        let host = url.split("://").nth(1)?.split('/').next()?.rsplit('@').next()?;
        let host = host.rsplit_once(':').map_or(host, |h| h.0);
        let any = url == "https://github.com/rust-lang/crates.io-index";
        let ours = |d: &PathBuf| any || name(d).starts_with(&format!("{host}-"));
        let package = format!("{}-{}", self.name, self.version);
        let all = folders(&users.join("registry/src")).into_iter().filter(ours);
        all.map(|d| d.join(&package)).find(|d| d.join(".cargo-ok").metadata().is_ok_and(|m| m.len() > 0))
    }

    fn there(&self, users: &Path) -> bool {
        self.source.is_none() || self.folder(users).is_some()
    }
}

fn packages(lock: &str) -> Option<Vec<Package>> {
    let t: Table = lock.parse().ok()?;
    let word = |p: &Value, k: &str| p.get(k).and_then(Value::as_str).map(String::from);
    let all = t.get("package").and_then(Value::as_array).into_iter().flatten().map(|p| {
        let needs = list(p, "dependencies").iter().map(|s| s.to_string()).collect();
        let (name, version) = (word(p, "name")?, word(p, "version")?);
        Some(Package { name, version, source: word(p, "source"), needs })
    });
    all.collect()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;

    /// Each test has its own list of folders, in a folder that is gone when it is over.
    struct Bed(PathBuf);

    impl Drop for Bed {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    impl Bed {
        fn new(name: &str) -> Bed {
            let d = std::env::temp_dir().join(format!("td-cargo-{name}-{}", std::process::id()));
            fs::create_dir_all(d.join("list")).unwrap();
            Bed(d.canonicalize().unwrap())
        }

        /// The folder of a project that was used so many days ago.
        fn add(&self, root: &Path, days: u64) -> PathBuf {
            let note = Note { root: root.into(), own: None };
            let folder = self.0.join("list").join(note.key());
            fs::create_dir_all(folder.join("home")).unwrap();
            let f = self.0.join("list").join(format!("{}.used", note.key()));
            fs::write(&f, format!("{}\n", root.display())).unwrap();
            let when = SystemTime::now() - Duration::from_secs(days * 24 * 60 * 60);
            fs::File::options().append(true).open(f).unwrap().set_modified(when).unwrap();
            folder
        }

        fn clean(&self) {
            clean(&self.0.join("list"));
        }
    }

    #[test]
    fn a_refusal_is_seen_in_the_words_of_cargo_and_of_git() {
        let b = Bed::new("words");
        let at = users().join("git/db/demo-0123456789abcdef").display().to_string();
        let git = |place: &str, why: &str| {
            format!(
                "    Updating git repository `file:///demo`\nerror: cannot open '{place}/FETCH_HEAD': {why}\n"
            )
        };
        for why in ["Read-only file system", "Operation not permitted"] {
            assert!(refused(&git(&at, why), &b.0), "{why}");
        }
        let cargo =
            format!("error: failed to open `{at}/x`\n\nCaused by:\n  Permission denied (os error 13)\n");
        assert!(refused(&cargo, &b.0));
        // Somewhere else, for another reason, or in the words of a program.
        for no in [
            git("/srv/demo", "Read-only file system"),
            git(&at, "No such file or directory"),
            format!("my test read {at}/FETCH_HEAD: Permission denied\n"),
        ] {
            assert!(!refused(&no, &b.0), "{no}");
        }
    }

    #[test]
    fn only_folders_that_we_made_and_nobody_uses_are_removed() {
        let b = Bed::new("clean");
        let project = |n: &str| {
            fs::create_dir_all(b.0.join(n)).unwrap();
            b.0.join(n)
        };
        let (new, old) = (b.add(&project("new"), 13), b.add(&project("old"), 15));
        let gone = b.add(&b.0.join("gone"), 0);
        // Not ours: there is no note, or it does not belong to this folder.
        let (other, named) = (b.0.join("list/other"), b.0.join("list/named-0123456789abcdef"));
        fs::create_dir_all(&other).unwrap();
        fs::create_dir_all(&named).unwrap();
        fs::write(b.0.join("list/named-0123456789abcdef.used"), "/not/there\n").unwrap();
        fs::write(b.0.join("list/other.used"), "").unwrap();
        b.clean();
        assert!(new.exists() && other.exists() && named.exists());
        assert!(!old.exists() && !gone.exists() && b.0.join("old").exists());
    }

    #[test]
    fn cleaning_follows_no_link() {
        use std::os::unix::fs::symlink;
        let b = Bed::new("links");
        let mine = b.0.join("mine");
        fs::create_dir_all(mine.join("deep")).unwrap();
        fs::write(mine.join("deep/file"), "keep").unwrap();
        let there = || assert_eq!(fs::read_to_string(mine.join("deep/file")).unwrap(), "keep");
        // Links that a command left in its folder.
        let old = b.add(&b.0.join("gone"), 15);
        symlink(&mine, old.join("home/registry")).unwrap();
        symlink(&mine, old.join("build")).unwrap();
        b.clean();
        assert!(!old.exists());
        there();
        // One in the place of the folder itself, and one in the place of the whole list.
        let old = b.add(&b.0.join("gone"), 15);
        fs::remove_dir_all(&old).unwrap();
        symlink(&mine, &old).unwrap();
        b.clean();
        there();
        fs::remove_file(&old).unwrap();
        let old = b.add(&b.0.join("gone"), 15);
        symlink(b.0.join("list"), b.0.join("link")).unwrap();
        clean(&b.0.join("link"));
        assert!(old.exists());
    }

    #[test]
    fn a_folder_in_use_is_not_removed() {
        let b = Bed::new("used");
        let old = b.add(&b.0.join("gone"), 15);
        let f = fs::File::open(old.with_extension("used")).unwrap();
        use std::os::fd::AsRawFd;
        assert_eq!(unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) }, 0);
        b.clean();
        assert!(old.exists());
        drop(f);
        // A program that another test starts at that moment holds it for an instant.
        for _ in 0..500 {
            b.clean();
            if !old.exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("it stays");
    }
}
