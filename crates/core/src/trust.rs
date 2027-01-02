//! Remembers which projects may start their own programs and add skills.
//! The answer is tied to the exact contents, so a later change asks again.

use crate::config::Home;
use crate::safety::tidy;
use crate::{Result, hooks, mcp, skills};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::hash::Hasher;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// Reads files and folders for a fingerprint, in a fixed order. Links are followed, but no folder is read twice.
struct Reader<'a> {
    put: &'a mut dyn FnMut(&[u8]),
    /// Folders that were read, by their real place, and when.
    seen: HashMap<PathBuf, u64>,
    files: usize,
    bytes: u64,
}

/// More than this is not compared at every start: a link may lead to the whole disk.
const MOST_FILES: usize = 100_000;
const MOST_BYTES: u64 = 1 << 30;
const MOST_LEVELS: usize = 100;

impl Reader<'_> {
    /// `name` is the path below the start, `at` where to read it. `None` if something had to be left out.
    fn add(&mut self, name: &Path, at: &Path, level: usize) -> Option<()> {
        self.files = self.files.checked_sub(1)?;
        (self.put)(name.to_string_lossy().as_bytes());
        let about = match fs::metadata(at) {
            Ok(m) => m,
            // A link to nothing, or to itself. Nobody can open it either.
            Err(e)
                if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
                    || e.raw_os_error() == Some(libc::ELOOP) =>
            {
                return Some(());
            }
            Err(_) => return None,
        };
        if about.is_dir() {
            // Names below the real place stay short, however many links led here.
            let real = at.canonicalize().ok()?;
            if let Some(n) = self.seen.get(&real) {
                // No file is this long, so this cannot be taken for one.
                (self.put)(&u64::MAX.to_le_bytes());
                (self.put)(&n.to_le_bytes());
                return Some(());
            }
            self.seen.insert(real.clone(), self.seen.len() as u64);
            if level == MOST_LEVELS {
                return None;
            }
            let list: std::io::Result<Vec<_>> =
                fs::read_dir(&real).ok()?.map(|e| e.map(|e| e.file_name())).collect();
            let mut list = list.ok()?;
            list.sort();
            for e in list.iter().filter(|e| *e != ".git" && *e != "__pycache__") {
                self.add(&name.join(e), &real.join(e), level + 1)?;
            }
        } else if about.is_file() {
            self.bytes = self.bytes.checked_sub(about.len())?;
            let b = fs::read(at).ok()?;
            (self.put)(&(b.len() as u64).to_le_bytes());
            (self.put)(&b);
        }
        Some(())
    }
}

/// Stable content hash of files and folders. Empty if there is too much to read or something cannot be
/// read: `Trust` never accepts that.
pub fn fingerprint(paths: &[&Path]) -> String {
    fingerprint_within(paths, MOST_FILES, MOST_BYTES)
}

fn fingerprint_within(paths: &[&Path], files: usize, bytes: u64) -> String {
    #[allow(deprecated)]
    let mut hashers = [std::hash::SipHasher::new_with_keys(1, 2), std::hash::SipHasher::new_with_keys(3, 4)];
    let mut put = |b: &[u8]| hashers.iter_mut().for_each(|h| h.write(b));
    let mut r = Reader { put: &mut put, seen: HashMap::new(), files, bytes };
    let whole = paths.iter().filter(|p| p.exists()).all(|p| r.add(Path::new(""), p, 0).is_some());
    if !whole {
        return String::new();
    }
    hashers.iter().map(|h| format!("{:016x}", h.finish())).collect()
}

/// The same for files that each have a role: text that moves from one file to another counts as a change.
fn fingerprint_named(files: &BTreeMap<String, PathBuf>) -> String {
    #[allow(deprecated)]
    let mut hashers = [std::hash::SipHasher::new_with_keys(1, 2), std::hash::SipHasher::new_with_keys(3, 4)];
    for (name, p) in files.iter().filter(|(_, p)| p.exists()) {
        let print = fingerprint(&[p]);
        if print.is_empty() {
            return print;
        }
        let part = format!("{}:{name}{print}", name.len());
        hashers.iter_mut().for_each(|h| h.write(part.as_bytes()));
    }
    hashers.iter().map(|h| format!("{:016x}", h.finish())).collect()
}

/// What programs run when they are given a folder.
const ENTRIES: &[&str] = &[
    "package.json",
    "index.js",
    "index.mjs",
    "index.cjs",
    "index.ts",
    "__main__.py",
    "main.py",
    "main.go",
    "main.ts",
];
/// Such files change with every use, and nothing runs them.
const DATA: &[&str] = &["db", "sqlite", "sqlite3", "log"];

/// The project's files that a command names, under their path in the project. A file that is missing in
/// a copy of the project is looked up in `base`, the original. What those files load is not known here.
fn files_of(argv: &[String], root: &Path, base: &Path) -> BTreeMap<String, PathBuf> {
    // Every way the project's folder may be written.
    let mut tops = vec![root.to_path_buf(), base.to_path_buf()];
    tops.extend([root, base].iter().filter_map(|p| p.canonicalize().ok()));
    let place = |p: &Path| -> Option<PathBuf> {
        let under = |p: &Path| tops.iter().find_map(|t| p.strip_prefix(t).ok().map(Path::to_path_buf));
        under(p).or_else(|| under(&p.canonicalize().ok()?))
    };
    let find = |rel: &Path| [root, base].iter().map(|t| t.join(rel)).find(|p| p.exists());
    // Each argument as it is, and its parts: `--dir=tools`, `cd tools && node server.js`.
    let mut words: Vec<String> = vec![];
    for (i, a) in argv.iter().enumerate() {
        let a = a.replace("${PWD}/", "").replace("$PWD/", "");
        words.extend(a.split_once('=').map(|x| x.1.to_string()));
        words.extend(a.split(|c: char| c.is_whitespace() || ";|&()<>\"'`=,:".contains(c)).map(|w| {
            // `-r./setup.js`
            w.find("./").filter(|_| w.starts_with('-')).map_or(w, |i| &w[i..]).to_string()
        }));
        // `python -m tools.server`
        if i > 0 && argv[i - 1] == "-m" {
            words.push(a.replace('.', "/"));
        }
        words.push(a);
    }
    words.retain(|w| !w.is_empty());
    let mut out = BTreeMap::new();
    // A folder that is named may be where the program starts, so the other names count from there too.
    let mut folders = vec![PathBuf::new()];
    let mut at = 0;
    while at < folders.len() && at < 20 {
        for w in &words {
            let Some(rel) = place(&tidy(&root.join(&folders[at]).join(w))) else { continue };
            for end in ["", ".js", ".ts", ".py"] {
                let rel = PathBuf::from(format!("{}{end}", rel.display()));
                let Some(full) = find(&rel) else { continue };
                if full.is_dir() {
                    for e in ENTRIES.iter().map(|e| rel.join(e)) {
                        out.extend(find(&e).map(|p| (e.display().to_string(), p)));
                    }
                    if !folders.contains(&rel) {
                        folders.push(rel);
                    }
                } else if argv.first() == Some(w)
                    || !rel.extension().is_some_and(|e| DATA.iter().any(|d| e.eq_ignore_ascii_case(d)))
                {
                    out.insert(rel.display().to_string(), full);
                }
            }
        }
        at += 1;
    }
    out
}

/// A short, stable folder name for a path.
pub fn fingerprint_text(s: &str) -> String {
    #[allow(deprecated)]
    let mut h = std::hash::SipHasher::new_with_keys(5, 6);
    h.write(s.as_bytes());
    format!("{:016x}", h.finish())
}

/// Why something cannot be accepted.
pub const TOO_MUCH: &str = "Not accepted, because the files cannot all be checked: there are too many, a link leads to a large folder, or some cannot be read.";

pub struct Trust<'a>(pub &'a Home);

impl Trust<'_> {
    fn all(&self) -> BTreeMap<String, String> {
        fs::read(self.0.path("trust.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn has(&self, name: &str, print: &str) -> bool {
        !print.is_empty() && self.all().get(name).is_some_and(|p| p == print)
    }

    /// Takes back what `open_check` and `open_own_check` stand for in this project.
    pub fn forget_checks(&self, root: &Path) -> Result<()> {
        let (mut all, name) = (self.all(), open_check(root));
        all.retain(|k, _| *k != name && !k.starts_with(&format!("{name}\n")));
        self.0.write_private("trust.json", &serde_json::to_string_pretty(&all).unwrap())
    }

    pub fn set(&self, name: &str, print: Option<&str>) -> Result<()> {
        if print == Some("") {
            return Err(TOO_MUCH.into());
        }
        let mut all = self.all();
        match print {
            Some(p) => all.insert(name.into(), p.into()),
            None => all.remove(name),
        };
        self.0.write_private("trust.json", &serde_json::to_string_pretty(&all).unwrap())
    }
}

/// The name under which the user allowed the project's check to run although nothing contains it.
/// It goes with the text of the command.
pub fn open_check(root: &Path) -> String {
    format!("open-check:{}", root.display())
}

/// The same for the own check of one project in a repository with several: each command counts by itself.
pub fn open_own_check(root: &Path, line: &str) -> String {
    format!("{}\n{line}", open_check(root))
}

/// Files whose text goes into the agent's own instructions.
pub const INSTRUCTIONS: &[&str] = &["AGENTS.md", "CLAUDE.md"];

/// What a project would add to the agent, for the user to accept or not.
pub struct ProjectExtras {
    pub name: String,
    /// Empty if the files cannot all be checked. Then the project cannot be accepted.
    pub print: String,
    pub summary: Vec<String>,
}

pub fn project_extras(root: &Path) -> Option<ProjectExtras> {
    extras_of(root, root)
}

/// The same for a copy of the project, under the name of the folder it was copied from.
pub fn extras_of(root: &Path, base: &Path) -> Option<ProjectExtras> {
    let mut summary = vec![];
    let mut files = BTreeMap::new();
    for s in mcp::read(&root.join(".mcp.json")).unwrap_or_default() {
        summary.push(s.summary());
        if s.url.is_empty() {
            files.extend(files_of(&[&[s.command][..], &s.args].concat(), root, base));
        }
    }
    // A file with a mistake is reported when the session starts.
    for h in hooks::read(&root.join(".touchdown/hooks.json"), true).unwrap_or_default() {
        files.extend(files_of(&h.argv, root, base));
        summary.push(format!("run `{}` at {} (inside the sandbox)", h.line(), h.event));
    }
    for s in skills::in_project(root) {
        summary.push(format!("use the skill \"{}\"", s.name));
    }
    for f in INSTRUCTIONS.iter().filter(|f| root.join(f).is_file()) {
        summary.push(format!("give the agent the instructions in {f}"));
    }
    if summary.is_empty() {
        return None;
    }
    let own = [".mcp.json", ".touchdown"].iter().chain(skills::PROJECT_FOLDERS).chain(INSTRUCTIONS);
    files.extend(own.map(|f| (f.to_string(), root.join(f))));
    let print = fingerprint_named(&files);
    Some(ProjectExtras { name: format!("project:{}", base.display()), print, summary })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("td-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// What people accepted before stays accepted.
    #[test]
    fn the_fingerprint_of_a_plain_folder_stays_the_same() {
        let d = folder("print-same");
        for f in ["a/one.txt", "a/b/two.sh", "a/.git/config", "a/__pycache__/x.pyc", "a-b/three", "z"] {
            fs::create_dir_all(d.join(f).parent().unwrap()).unwrap();
            fs::write(d.join(f), f).unwrap();
        }
        fs::create_dir(d.join("k")).unwrap();
        fs::write(d.join("k/four"), "4").unwrap();
        symlink("z", d.join("other")).unwrap();
        symlink("nowhere", d.join("lost")).unwrap();
        fs::write(d.join("empty"), "").unwrap();
        let elsewhere = folder("print-elsewhere");
        fs::rename(d.join("k"), elsewhere.join("k")).unwrap();
        symlink(elsewhere.join("k"), d.join("link")).unwrap();
        assert_eq!(fingerprint(&[&d]), "ed2ea2f8141449fc72253280cfe18ec5");
        assert_eq!(
            fingerprint(&[&d.join("z"), &d.join("a"), &d.join("missing")]),
            "65228accac06e208afef893b196f4c8a"
        );
        fs::remove_dir_all(&d).unwrap();
        fs::remove_dir_all(&elsewhere).unwrap();
    }

    #[test]
    fn links_in_circles_hide_no_change() {
        let d = folder("print-circles");
        let n = 40;
        for i in 0..=n {
            fs::create_dir(d.join(i.to_string())).unwrap();
        }
        // Each folder leads twice to the next one and once back to the first.
        for i in 0..n {
            for name in ["x", "y"] {
                symlink(format!("../{}", i + 1), d.join(format!("{i}/{name}"))).unwrap();
            }
            symlink("../0", d.join(format!("{i}/back"))).unwrap();
        }
        let last = d.join(format!("{n}/last"));
        fs::write(&last, "one").unwrap();
        let first = d.join("0");
        let before = fingerprint(&[&first]);
        assert!(!before.is_empty());
        assert_eq!(before, fingerprint(&[&first]));
        fs::write(&last, "two").unwrap();
        assert_ne!(before, fingerprint(&[&first]));
        // Where a link leads counts too, also when the folder was read before.
        fs::write(&last, "one").unwrap();
        fs::remove_file(d.join("5/back")).unwrap();
        symlink("../1", d.join("5/back")).unwrap();
        assert_ne!(before, fingerprint(&[&first]));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn what_cannot_be_checked_whole_is_never_accepted() {
        let d = folder("print-whole");
        let (many, deep, big, shut) = (d.join("many"), d.join("deep"), d.join("big"), d.join("shut"));
        for p in [&many, &deep, &big, &shut] {
            fs::create_dir(p).unwrap();
        }
        for i in 0..9 {
            fs::write(many.join(i.to_string()), "1234").unwrap();
        }
        // The folder counts as well.
        assert!(!fingerprint_within(&[&many], 10, 36).is_empty());
        assert_eq!(fingerprint_within(&[&many], 9, 36), "");
        assert_eq!(fingerprint_within(&[&many], 10, 35), "");

        fs::create_dir_all(deep.join("d/".repeat(MOST_LEVELS - 1))).unwrap();
        assert!(!fingerprint(&[&deep]).is_empty());
        fs::create_dir_all(deep.join("d/".repeat(MOST_LEVELS))).unwrap();
        assert_eq!(fingerprint(&[&deep]), "");

        // Takes no room on the disk.
        fs::File::create(big.join("file")).unwrap().set_len(MOST_BYTES + 1).unwrap();
        assert_eq!(fingerprint(&[&big]), "");

        let closed = shut.join("file");
        fs::write(&closed, "x").unwrap();
        fs::set_permissions(&closed, fs::Permissions::from_mode(0o000)).unwrap();
        // An administrator can read it anyway.
        assert_eq!(fingerprint(&[&shut]).is_empty(), fs::read(&closed).is_err());

        let root = d.join("app");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("AGENTS.md"), "x").unwrap();
        assert!(!project_extras(&root).unwrap().print.is_empty());
        symlink(&deep, root.join(".touchdown")).unwrap();
        let x = project_extras(&root).unwrap();
        assert_eq!(x.print, "");
        let home = Home(d.join("home"));
        assert!(Trust(&home).set(&x.name, Some(&x.print)).is_err());
        home.write_private("trust.json", &format!("{{\"{}\": \"\"}}", x.name)).unwrap();
        assert!(!Trust(&home).has(&x.name, &x.print));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn finds_the_files_that_a_command_names() {
        let d = std::env::temp_dir().join(format!("td-named-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        let root = d.join("app");
        let files = [
            "server.js",
            "tools/server.py",
            "tools/index.js",
            "tools/sub/x.py",
            "my tools/a b.js",
            "data.db",
            "tools/__pycache__/y.js",
            "other.js",
            "src/lib.rs",
        ];
        for f in files {
            fs::create_dir_all(root.join(f).parent().unwrap()).unwrap();
            fs::write(root.join(f), "x").unwrap();
        }
        fs::write(d.join("outside.js"), "x").unwrap();
        std::os::unix::fs::symlink(d.join("outside.js"), root.join("link.js")).unwrap();
        std::os::unix::fs::symlink(&root, d.join("same")).unwrap();
        let named = |line: &[&str]| {
            let argv: Vec<String> = line.iter().map(|s| s.to_string()).collect();
            files_of(&argv, &root, &root).into_keys().collect::<Vec<_>>()
        };
        for line in [
            &["node", "server.js"][..],
            &["node", "./server.js", "--port", "80"],
            &["node", "./server"],
            &["node", "tools/../server.js"],
            &["./server.js"],
            &["sh", "-c", "exec node $PWD/server.js"],
            &["node", "-r./server.js"],
            &["node", root.join("server.js").to_str().unwrap()],
            // The same folder under another name.
            &["node", d.join("same/server.js").to_str().unwrap()],
        ] {
            assert_eq!(named(line), ["server.js"], "{line:?}");
        }
        assert_eq!(
            named(&["uv", "--directory", "tools", "run", "server.py"]),
            ["tools/index.js", "tools/server.py"]
        );
        assert_eq!(
            named(&["uv", "run", "server.py", "--directory=tools"]),
            ["tools/index.js", "tools/server.py"]
        );
        assert_eq!(
            named(&["sh", "-c", "cd tools && cd sub; python x.py"]),
            ["tools/index.js", "tools/sub/x.py"]
        );
        assert_eq!(named(&["python", "-m", "tools.server"]), ["tools/server.py"]);
        assert_eq!(named(&["node", "tools"]), ["tools/index.js"]);
        assert_eq!(named(&["node", "my tools/a b.js"]), ["my tools/a b.js"]);
        assert_eq!(named(&["node", "tools/__pycache__/y.js"]), ["tools/__pycache__/y.js"]);
        assert_eq!(named(&["node", "link.js"]), ["link.js"]);
        // Folders that a server only works on, its data, and files that are not the project's.
        for line in [&["npx", "files", "./src"][..], &["npx", "sql", "data.db"], &["node", "../outside.js"]] {
            assert!(named(line).is_empty(), "{line:?}");
        }
        // A copy of the project may lack files that git ignores.
        let copy = d.join("copy");
        fs::create_dir(&copy).unwrap();
        let argv = ["node".to_string(), "server.js".into()];
        assert_eq!(files_of(&argv, &copy, &root).into_values().collect::<Vec<_>>(), [root.join("server.js")]);
        fs::remove_dir_all(&d).unwrap();
    }
}
