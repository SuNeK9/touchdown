use crate::Refresh;
use crate::symbols::{self, Definition};
use ignore::{DirEntry, WalkBuilder, WalkState};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

const VERSION: u32 = 3;
pub(crate) const MAX_FILES: usize = 40_000;
const MAX_CODE_BYTES: u64 = 4 * 1024 * 1024;
/// For data and logs, which are long more often than they are useful.
const MAX_OTHER_BYTES: u64 = 512 * 1024;
const BUFFER: usize = 64 * 1024;
/// Only generated files define more. `find` still sees the rest: it takes definitions from the file itself.
const MAX_DEFS: usize = 2000;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct FileInfo {
    #[serde(rename = "m")]
    modified: u64,
    #[serde(rename = "s")]
    size: u64,
    /// How often other files mention what this file defines.
    #[serde(rename = "u")]
    pub used: u32,
    #[serde(rename = "d", default, skip_serializing_if = "Defs::is_empty")]
    pub(crate) defs: Defs,
    /// Text that was too long to read.
    #[serde(rename = "x", default, skip_serializing_if = "std::ops::Not::not")]
    too_long: bool,
    /// Hashes of the words in it, sorted. Kept in `words.bin`.
    #[serde(skip)]
    words: Vec<u32>,
}

/// The definitions of one file, as `12 name` lines in one text. A large project has a million of them,
/// and as separate strings they would take several times the memory.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct Defs(Box<str>);

impl Defs {
    fn new(all: &[Definition]) -> Defs {
        let lines: Vec<String> = all.iter().map(|d| format!("{} {}", d.line, d.name)).collect();
        Defs(lines.join("\n").into())
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.split('\n').filter_map(|l| l.split_once(' '))
    }

    pub(crate) fn names(&self) -> impl Iterator<Item = &str> {
        self.iter().map(|d| d.1)
    }
}

#[derive(Default, Serialize, Deserialize)]
pub struct Map {
    version: u32,
    files: BTreeMap<String, FileInfo>,
    /// How many files were left out because their name says they hold secrets.
    secret: usize,
    /// Set when the project has more files than the map takes.
    cut: bool,
    /// Set when the saved map is behind this one.
    #[serde(skip)]
    changed: bool,
}

/// FNV-1a: the same on every run, unlike the standard library's hasher.
pub(crate) fn hash64(s: &str) -> u64 {
    s.bytes().fold(0xcbf29ce484222325, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3))
}

fn word_hash(s: &str) -> u32 {
    let h = hash64(s);
    (h ^ (h >> 32)) as u32
}

/// The words of a text that are worth remembering.
fn words(text: &str) -> Vec<u32> {
    let mut v: Vec<u32> = text
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|w| w.len() >= 3 && w.len() <= 80 && !w.starts_with(|c: char| c.is_ascii_digit()))
        .map(word_hash)
        .collect();
    v.sort_unstable();
    v.dedup();
    // Most words of a file repeat, so without this most of the memory would stay reserved for nothing.
    v.shrink_to_fit();
    v
}

/// The word other files use for a definition, if it is long enough to mean something.
fn word_of(name: &str) -> Option<u32> {
    let word = symbols::short(name).trim_end_matches(['?', '!']);
    (word.len() >= 4).then(|| word_hash(word))
}

/// Files whose contents must never enter the brain or a prompt. Code about secrets is not secret.
fn private(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_lowercase();
    let code =
        symbols::language(Path::new(&name)).is_some_and(|l| !matches!(l, "Markdown" | "Shell" | "Makefile"));
    let keys = [".env", ".pem", ".key", ".p12", ".pfx", ".jks", ".keystore"];
    name.starts_with(".env")
        || keys.iter().any(|e| name.ends_with(e))
        || !code
            && (["credential", "secret"].iter().any(|w| name.contains(w))
                || ["id_rsa", "id_ed25519", "id_ecdsa", "id_dsa"].iter().any(|w| name.starts_with(w)))
}

fn walk(root: &Path) -> WalkBuilder {
    let mut w = WalkBuilder::new(root);
    w.require_git(false);
    w
}

/// When the file was changed, and its size.
fn stamp(meta: &fs::Metadata) -> (u64, u64) {
    let time = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok());
    (time.map_or(0, |t| t.as_nanos() as u64), meta.len())
}

/// What a walk through the project finds.
#[derive(Default)]
struct Listed {
    /// Each file with its `stamp`.
    files: BTreeMap<String, (u64, u64)>,
    secret: usize,
    cut: bool,
}

impl Listed {
    fn walk(root: &Path, max: usize) -> Listed {
        let all = Mutex::new(Listed::default());
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(4);
        walk(root).threads(threads).build_parallel().run(|| {
            Box::new(|e| {
                let file = e.ok().and_then(|e| look(root, &e));
                let room = file.is_none_or(|f| all.lock().unwrap().add(f, max));
                if room { WalkState::Continue } else { WalkState::Quit }
            })
        });
        let all = all.into_inner().unwrap();
        if !all.cut {
            return all;
        }
        // Too many files. Going through them one by one takes the same ones each time.
        let mut some = Listed::default();
        let _ = walk(root).build().flatten().filter_map(|e| look(root, &e)).all(|f| some.add(f, max));
        some
    }

    /// False when there is no room for another file.
    fn add(&mut self, (path, stamp): (String, Option<(u64, u64)>), max: usize) -> bool {
        match stamp {
            None => self.secret += 1,
            Some(_) if self.files.len() >= max => self.cut = true,
            Some(s) => drop(self.files.insert(path, s)),
        }
        !self.cut
    }
}

/// The path of a file from `root` and its `stamp`, which is missing when the name says it holds secrets.
fn look(root: &Path, entry: &DirEntry) -> Option<(String, Option<(u64, u64)>)> {
    if !entry.file_type()?.is_file() {
        return None;
    }
    let path = entry.path().strip_prefix(root).ok()?.to_string_lossy().replace('\\', "/");
    let stamp = stamp(&entry.metadata().ok()?);
    let secret = private(&path);
    Some((path, (!secret).then_some(stamp)))
}

/// The text of a file, empty if it is not text, and whether it was too long to read.
fn read_text(path: &Path) -> io::Result<(String, bool)> {
    let mut file = fs::File::open(path)?;
    let max = if symbols::language(path).is_some() { MAX_CODE_BYTES } else { MAX_OTHER_BYTES };
    let long = file.metadata()?.len() > max;
    let mut bytes = vec![];
    if long {
        file.take(1024).read_to_end(&mut bytes)?;
    } else {
        file.read_to_end(&mut bytes)?;
    }
    let text = !bytes[..bytes.len().min(1024)].contains(&0);
    let keep = text && !long;
    Ok((if keep { String::from_utf8_lossy(&bytes).into_owned() } else { String::new() }, text && long))
}

fn read_file(root: &Path, path: &str, (modified, size): (u64, u64)) -> FileInfo {
    let full = root.join(path);
    let (text, too_long) = read_text(&full).unwrap_or_default();
    let mut defs = symbols::definitions(&full, &text);
    defs.truncate(MAX_DEFS);
    let lock = path.ends_with(".lock") || path.ends_with("lock.json");
    let words = if lock { vec![] } else { words(&text) };
    FileInfo { modified, size, used: 0, defs: Defs::new(&defs), too_long, words }
}

/// Writes a file beside the old one and renames it, so a crash never leaves half a file.
fn write(
    dir: &Path,
    name: &str,
    fill: impl FnOnce(&mut BufWriter<fs::File>) -> io::Result<()>,
) -> io::Result<()> {
    let tmp = dir.join(format!("{name}.{}.tmp", std::process::id()));
    let mut to = BufWriter::with_capacity(BUFFER, fs::File::create(&tmp)?);
    fill(&mut to)?;
    to.into_inner()?;
    fs::rename(&tmp, dir.join(name))
}

impl Map {
    pub(crate) fn load(dir: &Path) -> Map {
        // Read piece by piece, also below: on macOS the memory of a large buffer stays with the program
        // after it is freed.
        fs::File::open(dir.join("map.json"))
            .ok()
            .and_then(|f| serde_json::from_reader::<_, Map>(BufReader::with_capacity(BUFFER, f)).ok())
            .filter(|m| m.version == VERSION)
            .and_then(|m| m.with_words(dir))
            .unwrap_or(Map { version: VERSION, ..Map::default() })
    }

    /// Adds the words. None if they are missing or belong to another map: files without words would
    /// silently be hidden from `find`.
    fn with_words(mut self, dir: &Path) -> Option<Map> {
        let mut file = BufReader::with_capacity(BUFFER, fs::File::open(dir.join("words.bin")).ok()?);
        let mut bytes = vec![];
        let mut nums = |n: usize| {
            bytes.clear();
            file.by_ref().take(n as u64 * 4).read_to_end(&mut bytes).ok()?;
            let v: Vec<u32> = bytes.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect();
            (v.len() == n).then_some(v)
        };
        // Same order as `files`; the first number proves both files belong together.
        if nums(1)?[0] as usize != self.files.len() {
            return None;
        }
        for f in self.files.values_mut() {
            let n = nums(1)?[0] as usize;
            f.words = nums(n)?;
        }
        Some(self)
    }

    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.files.keys().map(String::as_str)
    }

    /// When the newest file was changed, in seconds since 1970.
    pub fn newest(&self) -> u64 {
        self.files.values().map(|f| f.modified).max().unwrap_or(0) / 1_000_000_000
    }

    pub fn has_code(&self) -> bool {
        !self.languages().is_empty()
    }

    pub(crate) fn languages(&self) -> Vec<(&'static str, usize)> {
        let mut n: HashMap<&'static str, usize> = HashMap::new();
        for p in self.files.keys() {
            if let Some(l) = symbols::language(Path::new(p)).filter(|l| *l != "Markdown") {
                *n.entry(l).or_default() += 1;
            }
        }
        let mut v: Vec<_> = n.into_iter().collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        v
    }

    /// Files with definitions, most used first.
    pub(crate) fn ranked(&self) -> Vec<(&str, &FileInfo)> {
        let mut v: Vec<_> = self.files.iter().map(|(p, f)| (p.as_str(), f)).collect();
        let weight = |p: &str, f: &FileInfo| {
            let test = p.contains("test") || p.contains("spec");
            let doc = p.ends_with(".md");
            f.used as i64 * if test || doc { 0 } else { 1 } - doc as i64
        };
        v.sort_by(|a, b| weight(b.0, b.1).cmp(&weight(a.0, a.1)).then(a.0.cmp(b.0)));
        v
    }

    fn save(&self, dir: &Path) -> io::Result<()> {
        write(dir, "words.bin", |to| {
            to.write_all(&(self.files.len() as u32).to_le_bytes())?;
            for f in self.files.values() {
                to.write_all(&(f.words.len() as u32).to_le_bytes())?;
                f.words.iter().try_for_each(|w| to.write_all(&w.to_le_bytes()))?;
            }
            Ok(())
        })?;
        write(dir, "map.json", |to| Ok(serde_json::to_writer(to, self)?))
    }

    pub(crate) fn refresh(&mut self, root: &Path, dir: &Path, max_files: usize) -> io::Result<Refresh> {
        let Listed { files: found, secret, cut } = Listed::walk(root, max_files);
        let stale: Vec<&String> = found
            .iter()
            .filter(|(p, s)| self.files.get(*p).is_none_or(|f| (f.modified, f.size) != **s))
            .map(|(p, _)| p)
            .collect();
        let gone = self.files.keys().any(|p| !found.contains_key(p));
        let done = Refresh { files: found.len(), updated: stale.len() };
        self.changed |= !stale.is_empty() || gone || (secret, cut) != (self.secret, self.cut);
        if !self.changed && dir.join("words.bin").exists() {
            return Ok(done);
        }
        (self.secret, self.cut) = (secret, cut);

        let cores = std::thread::available_parallelism().map_or(4, |n| n.get()).min(8);
        let found = &found;
        let read: Vec<_> = std::thread::scope(|s| {
            let jobs: Vec<_> = stale
                .chunks(stale.len().div_ceil(cores).max(1))
                .map(|chunk| {
                    s.spawn(move || {
                        chunk
                            .iter()
                            .map(|p| ((*p).clone(), read_file(root, p, found[*p])))
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            jobs.into_iter().flat_map(|j| j.join().unwrap_or_default()).collect()
        });
        self.files.extend(read);
        self.files.retain(|p, _| found.contains_key(p));
        self.rank();
        self.save(dir)?;
        self.changed = false;
        Ok(done)
    }

    /// Reads one file again, in memory only. The next refresh ranks and saves.
    pub(crate) fn touch(&mut self, root: &Path, path: &str) {
        let full: PathBuf = root.join(path).components().collect();
        let Ok(rel) = full.strip_prefix(root) else { return };
        let rel = rel.to_string_lossy().replace('\\', "/");
        let old = self.files.get(&rel).map(|f| f.used);
        let meta = fs::symlink_metadata(&full).ok().filter(|m| m.is_file());
        match meta.filter(|_| old.is_some() || !private(&rel) && listed(root, &full)) {
            Some(meta) => {
                let file = read_file(root, &rel, stamp(&meta));
                self.files.insert(rel, FileInfo { used: old.unwrap_or(0), ..file });
            }
            None if old.is_some() => drop(self.files.remove(&rel)),
            None => return,
        }
        self.changed = true;
    }

    fn rank(&mut self) {
        let mut count: HashMap<u32, u32> = HashMap::new();
        for name in self.files.values().flat_map(|f| f.defs.names()) {
            count.extend(word_of(name).map(|h| (h, 0)));
        }
        for w in self.files.values().flat_map(|f| &f.words) {
            if let Some(n) = count.get_mut(w) {
                *n += 1;
            }
        }
        for f in self.files.values_mut() {
            let mut names: Vec<u32> = f.defs.names().filter_map(word_of).collect();
            names.sort_unstable();
            names.dedup();
            // A name used almost everywhere (`new`, `main`) says little, so each one counts up to 20.
            f.used = names.iter().filter_map(|h| count.get(h)).map(|n| n.saturating_sub(1).min(20)).sum();
        }
    }

    pub(crate) fn tests_for(&self, root: &Path, path: &str) -> Vec<String> {
        let Some(file) = self.files.get(path).filter(|_| !is_test(path)) else { return vec![] };
        // Each name with the number of files that define it. A name that many files define (`new`,
        // `main`, `Config`) does not point to one of them.
        let mut own: Vec<(u32, u32)> = file.defs.names().filter_map(word_of).map(|h| (h, 0)).collect();
        own.sort_unstable();
        own.dedup();
        for f in self.files.values() {
            let place = |h: u32| own.binary_search_by_key(&h, |o| o.0).ok();
            let mut here: Vec<usize> = f.defs.names().filter_map(word_of).filter_map(place).collect();
            here.sort_unstable();
            here.dedup();
            here.into_iter().for_each(|i| own[i].1 += 1);
        }
        own.retain(|o| o.1 == 1);
        let stem = |p: &str| {
            let name = p.rsplit('/').next().unwrap_or(p).split('.').next().unwrap_or("").to_lowercase();
            ["test_", "_test", "_spec", "tests", "test"].iter().fold(name, |n, x| n.replace(x, ""))
        };
        let mine = stem(path);
        let mut v: Vec<(usize, &String)> = self
            .files
            .iter()
            .filter(|(p, _)| !file.defs.is_empty() && is_test(p))
            .filter_map(|(t, f)| {
                let hits = own.iter().filter(|o| f.words.binary_search(&o.0).is_ok()).count();
                let named = !mine.is_empty() && stem(t) == mine;
                (hits > 0 || named).then_some((hits + if named { 1000 } else { 0 }, t))
            })
            .collect();
        v.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)));
        let inside = path.ends_with(".rs")
            && fs::read_to_string(root.join(path))
                .is_ok_and(|t| t.lines().any(|l| l.trim_start().starts_with("#[cfg(test)]")));
        let itself = inside.then(|| path.to_string());
        itself.into_iter().chain(v.into_iter().map(|x| x.1.clone())).take(5).collect()
    }

    /// One line about files that `find` did not see. `nothing` is true when there were no uses either.
    fn not_covered(&self, nothing: bool) -> String {
        // Without a known language there are no definitions to miss, only uses.
        let matters = |p: &str| nothing || symbols::language(Path::new(p)).is_some();
        let long: Vec<&str> =
            self.files.iter().filter(|(p, f)| f.too_long && matters(p)).map(|(p, _)| p.as_str()).collect();
        let mut v = vec![];
        if self.cut {
            v.push(format!("anything beyond the first {} files", self.files.len()));
        }
        if !long.is_empty() {
            let more = if long.len() > 3 { ", …" } else { "" };
            let names = long[..long.len().min(3)].join(", ");
            v.push(format!("{} too large to read ({names}{more})", count(long.len())));
        }
        if nothing && self.secret > 0 {
            v.push(format!("{} named like a store of secrets", count(self.secret)));
        }
        if v.is_empty() { String::new() } else { format!("\nThis did not cover {}.", v.join("; ")) }
    }

    pub(crate) fn find(&self, root: &Path, name: &str) -> String {
        let asked = name.trim().trim_end_matches("()");
        let name = symbols::short(asked);
        if name.is_empty() {
            return "Give a name to look for.".into();
        }
        let is_word = |c: char| c.is_alphanumeric() || c == '_';
        let mentions = |line: &str| {
            line.match_indices(name).any(|(i, _)| {
                !line[..i].chars().next_back().is_some_and(is_word)
                    && !line[i + name.len()..].chars().next().is_some_and(is_word)
            })
        };
        let same = |d: &Definition| {
            let short = symbols::short(&d.name);
            short == name || short.trim_end_matches(['?', '!']) == name
        };
        // `btn-primary` and `valid?` are remembered by the words in them. Without any, look everywhere.
        let parts = words(name);
        let mut defined = vec![];
        let mut used = vec![];
        for (path, f) in &self.files {
            if !parts.iter().all(|h| f.words.binary_search(h).is_ok()) {
                continue;
            }
            // Read the file as it is now, so an answer is never stale.
            let Ok((text, _)) = read_text(&root.join(path)) else { continue };
            let defs = symbols::definitions(Path::new(path), &text);
            for (n, line) in text.lines().enumerate().filter(|(_, l)| mentions(l)) {
                let shown: String = line.trim().chars().take(160).collect();
                let entry = format!("{path}:{}: {shown}", n + 1);
                let first = defs.partition_point(|d| d.line as usize <= n);
                let here = defs[first..].iter().take_while(|d| d.line as usize == n + 1);
                match here.filter(|d| same(d)).map(|d| d.name != asked).min() {
                    Some(other) => defined.push((other, entry)),
                    None => used.push(entry),
                }
            }
        }
        // `Foo::bar` before `Baz::bar` when the full name was asked for.
        defined.sort_by_key(|d| d.0);
        let defined: Vec<String> = defined.into_iter().map(|d| d.1).collect();
        if defined.is_empty() && used.is_empty() {
            let low = name.to_lowercase();
            let near: Vec<_> = self
                .files
                .iter()
                .flat_map(|(p, f)| f.defs.iter().map(move |d| (p, d)))
                .filter(|(_, (_, name))| name.to_lowercase().contains(&low))
                .take(10)
                .map(|(p, (line, name))| format!("{p}:{line}: {name}"))
                .collect();
            let similar = match near.is_empty() {
                true => String::new(),
                false => format!(" Similar names:\n{}", near.join("\n")),
            };
            return format!("`{name}` was not found.{similar}{}", self.not_covered(true));
        }
        let list = |title: &str, v: &[String], max: usize| match v.len() {
            0 => String::new(),
            n if n > max => format!("{title} ({n}, first {max}):\n{}\n", v[..max].join("\n")),
            _ => format!("{title}:\n{}\n", v.join("\n")),
        };
        let missing = if defined.is_empty() { self.not_covered(false) } else { String::new() };
        list("Defined", &defined, 20) + &list("Used", &used, 60) + missing.trim_start()
    }
}

fn count(n: usize) -> String {
    if n == 1 { "1 file".into() } else { format!("{n} files") }
}

/// Whether the usual walk, with its rules for ignored files, reaches this file.
fn listed(root: &Path, file: &Path) -> bool {
    let target = file.to_path_buf();
    walk(root).filter_entry(move |e| target.starts_with(e.path())).build().flatten().any(|e| e.path() == file)
}

/// The usual names of test files: `test_x.py`, `x_test.go`, `x.spec.ts`, `tests/x.rs`, `XTest.java`.
fn is_test(path: &str) -> bool {
    if symbols::language(Path::new(path)).is_none_or(|l| matches!(l, "Markdown" | "Makefile")) {
        return false;
    }
    let (folders, name) = path.rsplit_once('/').unwrap_or(("", path));
    let low = name.to_lowercase();
    let stem = name.split('.').next().unwrap_or("");
    folders.split('/').any(|f| matches!(f, "tests" | "test" | "__tests__" | "spec"))
        || low.starts_with("test_")
        || low.contains(".test.")
        || low.contains(".spec.")
        || ["_test", "_spec", "Test", "Tests"].iter().any(|e| stem.ends_with(e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_was_left_out() {
        let d = std::env::temp_dir().join(format!("touchdown-map-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("p")).unwrap();
        let p = d.join("p");
        for i in 0..4 {
            fs::write(p.join(format!("f{i}.py")), format!("def func_{i}(): pass\n")).unwrap();
        }
        let mut m = Map::load(&d);
        m.refresh(&p, &d, 3).unwrap();
        assert!(m.find(&p, "nowhere").ends_with("did not cover anything beyond the first 3 files."));
        m.refresh(&p, &d, 4).unwrap();
        assert_eq!(m.find(&p, "nowhere"), "`nowhere` was not found.");
        assert_eq!(Map::load(&d).len(), 4);
        // A map of an older version, or words that do not fit, are read again and not trusted.
        let text = fs::read_to_string(d.join("map.json")).unwrap();
        fs::write(d.join("map.json"), text.replace("\"version\":3", "\"version\":2")).unwrap();
        assert!(Map::load(&d).is_empty());
        fs::write(d.join("map.json"), text).unwrap();
        let words = fs::read(d.join("words.bin")).unwrap();
        fs::write(d.join("words.bin"), &words[..words.len() - 4]).unwrap();
        assert!(Map::load(&d).is_empty());
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn definitions_keep_their_names_and_lines() {
        let all: Vec<Definition> =
            [(1, "a"), (20, "Foo::bar"), (300, "12 rules: \"what\", \\ and é"), (300, "b")]
                .map(|(line, name)| Definition { name: name.into(), line })
                .into();
        let saved = serde_json::to_string(&Defs::new(&all)).unwrap();
        let read: Defs = serde_json::from_str(&saved).unwrap();
        let read: Vec<Definition> = read
            .iter()
            .map(|(line, name)| Definition { name: name.into(), line: line.parse().unwrap() })
            .collect();
        assert_eq!(read, all);
        assert!(Defs::new(&[]).is_empty() && Defs::new(&[]).iter().next().is_none());
    }

    #[test]
    fn secret_files_and_code_about_secrets() {
        for p in [
            ".env",
            "a/.env.local",
            "prod.env",
            "a.pem",
            "secrets.json",
            "a/credentials.json",
            "secrets.yaml",
            "client_secret.txt",
            "id_rsa",
            "id_ed25519",
            "secrets.sh",
            "secrets.mk",
            "a/credentials.mk",
            "credentials",
        ] {
            assert!(private(p), "{p}");
        }
        for p in ["secrets_manager.py", "src/credentials.ts", "SecretStore.java", "id_rsa.go", "main.rs"] {
            assert!(!private(p), "{p}");
        }
    }

    #[test]
    fn a_makefile_is_no_test_file() {
        for p in ["tests/Makefile", "test/rules.mk", "Makefile", "src/GNUmakefile"] {
            assert!(!is_test(p), "{p}");
        }
        assert!(is_test("tests/helpers.py"));
    }
}
