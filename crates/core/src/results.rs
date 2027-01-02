//! What a run of the project's tests says: how many passed, and which failed.

use crate::Result;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::OnceLock;

pub(crate) mod blocked;
pub(crate) mod coverage;
pub(crate) mod extras;
mod runs;
pub(crate) mod unfetched;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Checked {
    pub ok: bool,
    /// Unknown for tools whose output we cannot read.
    pub passed: Option<u32>,
    /// Skipped, ignored, still to do, or expected to fail. `None` when the output does not say.
    pub skipped: Option<u32>,
    /// Names, as the test tool writes them. May be empty although something failed.
    pub failed: Vec<String>,
    /// How many failed, as the test tool counts them.
    pub broken: Option<u32>,
    /// Where the failures are: classes, packages and files.
    #[serde(skip)]
    pub places: Vec<String>,
    /// For names that several tests can have: what the output says about which of them failed, such as the
    /// package, the file or `2 of 3`. Empty when it does not say.
    pub which: Box<BTreeMap<String, BTreeSet<String>>>,
    /// The output was so long that a part of it was not read.
    #[serde(skip)]
    pub cut: bool,
    /// It stopped at a failure, so some tests did not run.
    #[serde(skip)]
    pub early: bool,
    /// Every failure, so a name that two tests share stands here twice. `None` unless we know that these are
    /// all: nothing stopped early, and there are as many as the test tool counts.
    #[serde(skip)]
    pub each: Option<Vec<String>>,
    /// The names do not add up to the count, so a part of the output is broken and the count may be too.
    #[serde(skip)]
    pub lost: bool,
    /// What was not allowed, and in which test. Read only for the clean copies of `touchdown ref`.
    #[serde(skip)]
    pub blocked: blocked::Blocked,
    /// Limits for coverage. Read only for the clean copies too.
    #[serde(skip)]
    pub coverage: coverage::Coverage,
    /// What fails outside of the tests.
    #[serde(skip)]
    pub extras: extras::Extras,
    /// Seconds since 1970.
    pub time: u64,
    /// Failed once and passed when the same code was tested again.
    pub flaky: Vec<String>,
    /// The files that were tested, as an id of the undo store. Known only for runs that failed.
    pub tree: Option<String>,
    /// How long the whole check took, the last time all of it ran.
    pub seconds: f64,
}

/// What the agent learns from one run of the project's check.
#[derive(Debug, Default)]
pub struct Check {
    pub ok: bool,
    /// It was stopped at the time limit, so nobody knows whether it would pass.
    pub timed_out: bool,
    /// A program that the check needs is not installed, so nothing was tested.
    pub missing: bool,
    /// The sandbox kept Cargo from getting packages before anything was tested.
    pub closed: bool,
    /// Or there was no internet to get them from.
    pub unfetched: Option<unfetched::Unfetched>,
    /// It was killed, ended from outside or could not be started. That can be the fault of the code, so it
    /// counts as a failure, but not as the same one as another.
    pub killed: bool,
    pub text: String,
    /// What running it again showed about a failure, for the model.
    pub hint: String,
    pub failed: Vec<String>,
}

impl Check {
    /// Nobody knows whether the work passes: that is neither good nor bad.
    pub fn unknown(&self) -> bool {
        self.timed_out || self.missing || self.closed || self.unfetched.is_some()
    }
}

/// The same check for these tests only, where the test tool can do that and the command is a plain one.
pub fn only(line: &str, failed: &[String]) -> Option<String> {
    static PYTEST: OnceLock<Regex> = OnceLock::new();
    let line = line.trim();
    if failed.is_empty() || failed.len() > 50 || line.contains(|c: char| ";&|<>$`#()\\\n".contains(c)) {
        return None;
    }
    let names = |f: &dyn Fn(&str) -> String| failed.iter().map(|n| f(n)).collect::<Vec<_>>();
    if PYTEST.get_or_init(|| Regex::new(r"^(\S*python[\d.]* -m )?pytest\b").unwrap()).is_match(line) {
        return Some(format!("{line} {}", names(&|n| crate::text::quote(n)).join(" ")));
    }
    let words: Vec<&str> = line.split_whitespace().collect();
    match words[..] {
        ["cargo", "test", ..] if !words.contains(&"--") => {
            Some(format!("{line} -- --exact {}", names(&|n| crate::text::quote(n)).join(" ")))
        }
        ["go", "test", ..] if !words.iter().any(|w| w.trim_start_matches('-').starts_with("run")) => {
            let mut tests = names(&|n| regex::escape(n.split('/').next().unwrap_or(n)));
            tests.dedup();
            Some(format!("{line} -count=1 -run {}", crate::text::quote(&format!("^({})$", tests.join("|")))))
        }
        _ => None,
    }
}

/// Whether a command the agent runs is the project's check. How much it prints makes no difference, but
/// only where `-v` is known to mean that: `npm test -v` and `make test -v` print a version and test nothing.
pub fn same(check: &str, line: &str, root: &Path) -> bool {
    let words = |l: &str| -> Vec<String> {
        let here = format!("cd {} && ", root.display());
        let l = l.trim();
        let l = l.strip_prefix(&here).unwrap_or(l).trim_end_matches("2>&1").trim();
        static SAFE: OnceLock<Regex> = OnceLock::new();
        let safe = r"^(cargo test|go test|(\S*python[\d.]* -m )?pytest|\S*python[\d.]* -m unittest)( |$)";
        let safe = SAFE.get_or_init(|| Regex::new(safe).expect("built-in pattern")).is_match(l);
        let quiet = |w: &&str| !safe || !matches!(*w, "-q" | "--quiet" | "-v" | "-vv" | "--verbose");
        // `npm run test` is `npm test`.
        let mut w: Vec<String> = l.split_whitespace().filter(quiet).map(String::from).collect();
        if w.len() > 2 && matches!(w[0].as_str(), "npm" | "pnpm" | "yarn") && w[1] == "run" {
            w.remove(1);
        }
        w
    };
    let odd = |l: &str| l.contains(['"', '\'']);
    check.trim() == line.trim() || !odd(check) && !odd(line) && words(check) == words(line)
}

/// A test file, by the usual names.
pub fn is_test(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let stem = name.split('.').next().unwrap_or(name);
    let folder = path.split('/').rev().skip(1).any(|d| matches!(d, "tests" | "test" | "__tests__" | "spec"));
    stem.starts_with("test_")
        || ["_test", "_spec", "Test", "Tests"].iter().any(|e| stem.ends_with(e))
        || name.contains(".test.")
        || name.contains(".spec.")
        || folder && !name.ends_with(".md")
}

/// The check for only what is close to `files`, where the test tool can do that. `tests` are the
/// closest test files. A changed build file or shared setup can break anything, so then there is none.
pub fn near(line: &str, root: &Path, files: &[String], tests: &[String]) -> Option<String> {
    const SHARED: &[&str] = &[
        "conftest.py",
        "pytest.ini",
        "pyproject.toml",
        "setup.cfg",
        "setup.py",
        "tox.ini",
        "Cargo.toml",
        "Cargo.lock",
        "build.rs",
        "go.mod",
        "go.sum",
    ];
    let name = |f: &str| f.rsplit('/').next().unwrap_or(f).to_string();
    if files.is_empty() || files.iter().any(|f| SHARED.contains(&name(f).as_str())) {
        return None;
    }
    let words: Vec<&str> = line.split_whitespace().collect();
    if line.contains(|c: char| ";&|<>$`#()\\\n\"'".contains(c)) {
        return None;
    }
    let mut parts: Vec<String> = match words[..] {
        ["cargo", "test", ..] => {
            let all = std::fs::read_to_string(root.join("Cargo.toml")).ok()?;
            let plain = |w: &&str| matches!(*w, "-q" | "--quiet" | "--workspace");
            if !all.contains("[workspace]") || !words[2..].iter().all(plain) {
                return None;
            }
            let of = |f: &String| {
                let dir = root
                    .join(f)
                    .ancestors()
                    .skip(1)
                    .take_while(|d| d.starts_with(root))
                    .find_map(|d| std::fs::read_to_string(d.join("Cargo.toml")).ok())?;
                let v: toml::Value = toml::from_str(&dir).ok()?;
                Some(format!("-p {}", v.get("package")?.get("name")?.as_str()?))
            };
            // A file outside every package can matter to all of them.
            files.iter().map(of).collect::<Option<_>>()?
        }
        ["go", "test", ref rest @ ..] if rest.contains(&"./...") => {
            let mut dirs: Vec<String> = files
                .iter()
                .chain(tests)
                .filter(|f| f.ends_with(".go"))
                .map(|f| f.rsplit_once('/').map_or(".".into(), |(d, _)| format!("./{d}")))
                .collect();
            dirs.sort();
            dirs.dedup();
            let few = line.replace("./...", &dirs.join(" "));
            return (!dirs.is_empty()).then_some(few);
        }
        _ => {
            let at = words.iter().position(|w| *w == "pytest")?;
            if words[at + 1..].iter().any(|w| !w.starts_with('-')) {
                return None;
            }
            tests.iter().filter(|t| t.ends_with(".py")).map(|t| crate::text::quote(t)).collect()
        }
    };
    parts.sort();
    parts.dedup();
    // Next to it, `-p` would have no effect.
    let line = line.replace(" --workspace", "");
    (!parts.is_empty()).then(|| format!("{line} {}", parts.join(" ")))
}

/// A fast check of the whole project that says one problem in each line.
pub fn quick(root: &Path) -> Option<&'static str> {
    let has = |f: &str| root.join(f).exists();
    if has("Cargo.toml") {
        Some("cargo check -q --message-format short")
    } else if has("tsconfig.json") && has("node_modules/.bin/tsc") {
        Some("node_modules/.bin/tsc --noEmit --pretty false")
    } else {
        has("go.mod").then_some("go vet ./...")
    }
}

/// The lines that name a problem: without numbers, to know them again after lines moved, and whole.
pub fn problems(text: &str) -> Vec<(String, String)> {
    static PLACE: OnceLock<Regex> = OnceLock::new();
    let place = PLACE.get_or_init(|| Regex::new(r"^(?:vet: )?\S*\.\w+[:(]\d+").expect("built-in pattern"));
    text.lines()
        .filter(|l| place.is_match(l) && !l.contains(": warning"))
        .map(|l| (l.chars().filter(|c| !c.is_ascii_digit()).collect(), crate::text::one_line(l, 400)))
        .collect()
}

fn number(re: &'static str, text: &str, cell: &'static OnceLock<Regex>) -> Option<u32> {
    let re = cell.get_or_init(|| Regex::new(re).expect("built-in pattern"));
    let mut found = re.captures_iter(text).filter_map(|c| c.get(1)?.as_str().parse::<u32>().ok()).peekable();
    found.peek()?;
    Some(found.sum())
}

/// How many passed, in the words of the common tools.
fn passed(text: &str) -> Option<u32> {
    static CARGO: OnceLock<Regex> = OnceLock::new();
    static JEST: OnceLock<Regex> = OnceLock::new();
    static NODE: OnceLock<Regex> = OnceLock::new();
    static PYTEST: OnceLock<Regex> = OnceLock::new();
    static UNITTEST: OnceLock<Regex> = OnceLock::new();
    static BROKEN: OnceLock<Regex> = OnceLock::new();
    number(r"(?m)^test result: .*?\b(\d+) passed;", text, &CARGO)
        .or_else(|| number(r"(?m)^\s*Tests:?\s+.*?\b(\d+) passed", text, &JEST))
        .or_else(|| number(r"(?m)^(?:#|ℹ) pass (\d+)", text, &NODE))
        .or_else(|| number(r"(?m)^=*\s*(?:\d+ \w+, )*(\d+) passed\b.* in [\d.]+s", text, &PYTEST))
        .or_else(|| {
            let ran = number(r"(?m)^Ran (\d+) tests? in", text, &UNITTEST)?;
            Some(ran - number(r"(?:failures|errors|skipped)=(\d+)", text, &BROKEN).unwrap_or(0).min(ran))
        })
}

/// How many failed, in the words of the common tools.
fn broken(text: &str) -> Option<u32> {
    static CARGO: OnceLock<Regex> = OnceLock::new();
    static JEST: OnceLock<Regex> = OnceLock::new();
    static NODE: OnceLock<Regex> = OnceLock::new();
    static PYTEST: OnceLock<Regex> = OnceLock::new();
    static PYTEST_ERROR: OnceLock<Regex> = OnceLock::new();
    static UNITTEST: OnceLock<Regex> = OnceLock::new();
    number(r"(?m)^test result: .*?\b(\d+) failed;", text, &CARGO)
        .or_else(|| number(r"(?m)^\s*Tests:?\s+.*?\b(\d+) failed", text, &JEST))
        .or_else(|| number(r"(?m)^(?:#|ℹ) (?:fail|cancelled) (\d+)", text, &NODE))
        .or_else(|| {
            let failed = number(r"(?m)^=*\s*(\d+) failed\b.* in [\d.]+s", text, &PYTEST);
            let errors = number(r"(?m)^=*\s*(?:\d+ \w+, )*(\d+) errors?\b.* in [\d.]+s", text, &PYTEST_ERROR);
            failed.into_iter().chain(errors).reduce(|a, b| a + b)
        })
        .or_else(|| {
            // Both can stand in one line: `FAILED (failures=1, errors=2, expected failures=1)`.
            let both = r"(?:\nFAILED \(|, )(?:failures|errors)=(\d+)";
            text.contains("\nFAILED (").then(|| number(both, text, &UNITTEST)).flatten()
        })
}

/// How many were left out or do not count, in the words of the common tools.
fn skipped(text: &str) -> Option<u32> {
    static CARGO: OnceLock<Regex> = OnceLock::new();
    static JEST: OnceLock<Regex> = OnceLock::new();
    static JEST_TODO: OnceLock<Regex> = OnceLock::new();
    static NODE: OnceLock<Regex> = OnceLock::new();
    static PYTEST: OnceLock<Regex> = OnceLock::new();
    static PYTEST_XFAIL: OnceLock<Regex> = OnceLock::new();
    static UNITTEST: OnceLock<Regex> = OnceLock::new();
    let both = |a: Option<u32>, b: Option<u32>| match (a, b) {
        (None, None) => None,
        _ => Some(a.unwrap_or(0) + b.unwrap_or(0)),
    };
    number(r"(?m)^test result: .*?\b(\d+) ignored;", text, &CARGO)
        .or_else(|| {
            both(
                number(r"(?m)^\s*Tests:?\s+.*?\b(\d+) skipped", text, &JEST),
                number(r"(?m)^\s*Tests:?\s+.*?\b(\d+) todo", text, &JEST_TODO),
            )
        })
        .or_else(|| number(r"(?m)^(?:#|ℹ) (?:skipped|todo) (\d+)", text, &NODE))
        .or_else(|| {
            both(
                number(r"(?m)^=*\s*(?:\d+ \w+, )*(\d+) skipped\b.* in [\d.]+s", text, &PYTEST),
                number(r"(?m)^=*\s*(?:\d+ \w+, )*(\d+) xfailed\b.* in [\d.]+s", text, &PYTEST_XFAIL),
            )
        })
        .or_else(|| number(r"(?m)^(?:OK|FAILED) \(.*?(?:skipped|expected failures)=(\d+)", text, &UNITTEST))
}

fn failed(text: &str, node: Option<&runs::Node>) -> Vec<String> {
    static LINE: OnceLock<Regex> = OnceLock::new();
    let re = LINE.get_or_init(|| {
        Regex::new(concat!(
            r"^(?:(?:FAILED|ERROR|SUBFAILED[(\[].*[)\]]) (?P<pytest>\S+?::.+?)(?: - .*)?",
            r"|ERROR (?P<file>\S+\.py)(?: - .*)?",
            r"|(?:FAIL|ERROR): (?P<unittest>\S+) \(.*\).*",
            r"|\s*--- FAIL: (?P<go>\S+) \(.*",
            r"|test (?P<cargo>\S.*?) (?:- should panic )?\.\.\. FAILED",
            r"|(?P<quiet>\S.*?) --- FAILED",
            r"|\s*● (?P<jest>\S.* › .+)",
            r"|\s*FAIL\s+(?P<vitest>(?:\S+\s+)?\S+\.\w+ > .+?)",
            r"|\s*not ok \d+ - (?P<tap>.+?)(?: # .*)?",
            r"|\s*✖ (?P<node>.+?) \(\d[\d.]*ms\))\s*$"
        ))
        .expect("built-in pattern")
    });
    let lines: Vec<&str> = text.lines().collect();
    // Jest's own reader knows its headings from its tests, and which file a test is in.
    let jest = runs::jest(text);
    let mut out: Vec<String> = vec![];
    for name in jest.iter().flatten() {
        if !out.contains(name) {
            out.push(name.clone());
        }
    }
    // So does the one of Node, and in which groups.
    out.extend(node.iter().flat_map(|n| n.names.iter().cloned()));
    // Pytest names a file that it could not load only in its last part. Before that, it can be a log line.
    let last = lines.iter().position(|l| l.contains(" short test summary info ")).unwrap_or(lines.len());
    let mut go: Vec<String> = vec![];
    // Node lists the failed tests again at the end, without the groups around them.
    let list = lines.iter().position(|l| *l == "✖ failing tests:").unwrap_or(0);
    for (i, c) in lines.iter().enumerate().filter_map(|(i, l)| Some((i, re.captures(l)?))) {
        let Some(name) = c.iter().skip(1).flatten().next() else { continue };
        let group = |l: &&str| l.trim() == "failureType: 'subtestsFailed'";
        let about = lines[i + 1..].iter().take_while(|l| l.trim() != "...").take(12);
        if node.is_some() && (c.name("node").is_some() || c.name("tap").is_some())
            || c.name("node").is_some() && i < list
            || c.name("tap").is_some() && about.into_iter().any(group)
            || c.name("jest").is_some() && jest.is_some()
            || c.name("file").is_some() && i < last
        {
            continue;
        }
        let name = name.as_str().split_whitespace().collect::<Vec<_>>().join(" ");
        if c.name("go").is_some() {
            go.push(name.clone());
        }
        if !out.contains(&name) && out.len() < 1000 {
            out.push(name);
        }
    }
    // Go repeats the outer test of a failing part.
    let part = |n: &String| go.iter().any(|o| o.strip_prefix(n.as_str()).is_some_and(|r| r.starts_with('/')));
    let outer: Vec<String> = go.iter().filter(|n| part(n)).cloned().collect();
    out.retain(|n| !outer.contains(n));
    out
}

/// Where the failures are: classes, packages and files. Two of them can have a test of the same name.
/// A file or a project that the names of its tests start with says nothing new.
fn places(text: &str, failed: &[String]) -> Vec<String> {
    static PLACE: OnceLock<Regex> = OnceLock::new();
    let re = PLACE.get_or_init(|| {
        Regex::new(concat!(
            r"^(?:(?:FAIL|ERROR): (\S+ \(.+)",
            r"|error: test failed, to rerun pass (.+)",
            r"|\s*FAIL\s+(\S+).*",
            r"|\s*location: '(.+?)(?::\d+)*'",
            r"|test at (.+?)(?::\d+)+)\s*$"
        ))
        .expect("built-in pattern")
    });
    let mut out: Vec<String> = vec![];
    for c in text.lines().filter_map(|l| re.captures(l)) {
        let Some(place) = c.iter().skip(1).flatten().next().map(|m| m.as_str()) else { continue };
        let named = |n: &String| n.strip_prefix(place).is_some_and(|r| r.starts_with(' '));
        if !out.iter().any(|o| o == place) && !failed.iter().any(named) {
            out.push(place.into());
        }
    }
    out
}

/// See [`Checked::which`]. `said` is what the readers of single tools know.
fn which_tests(
    text: &str,
    names: &[String],
    each: Option<&Vec<String>>,
    said: &[(String, String)],
) -> BTreeMap<String, BTreeSet<String>> {
    static CASE: OnceLock<Regex> = OnceLock::new();
    let case = CASE.get_or_init(|| Regex::new(r"^(?:FAIL|ERROR): ((\S+) \(.+)$").expect("built-in pattern"));
    // In one package or class only one test can have the name. Go and Cargo name it after its tests.
    let (mut sure, mut open) = (vec![], vec![]);
    for l in text.lines() {
        let place = l.strip_prefix("FAIL\t").and_then(|r| r.split_whitespace().next());
        if let Some(place) = place.or(l.strip_prefix("error: test failed, to rerun pass ")) {
            sure.extend(open.drain(..).map(|n| (n, place.to_string())));
        } else if let Some(c) = case.captures(l) {
            sure.push((c[2].to_string(), c[1].trim_end().to_string()));
        } else if l.contains("FAIL") {
            open.extend(failed(l, None));
        }
    }
    let sorted = |all: &[(String, String)]| {
        let mut by_name = BTreeMap::<String, BTreeSet<String>>::new();
        for (n, p) in all {
            by_name.entry(n.clone()).or_default().insert(p.clone());
        }
        by_name
    };
    let (sure, said) = (sorted(&sure), sorted(said));
    let mut times = BTreeMap::new();
    let all = each.map_or(names, |e| &e[..]);
    all.iter().for_each(|n| *times.entry(runs::bare(n)).or_insert(0) += 1);
    let mut out = BTreeMap::new();
    for name in names {
        let bare = runs::bare(name);
        let times = times.get(bare).copied().unwrap_or(1);
        if let Some(known) = sure.get(bare) {
            out.insert(name.clone(), known.clone());
        } else if let Some(said) = said.get(bare) {
            // Two failures in one file can be any two of the tests with this name there.
            out.insert(name.clone(), if said.len() >= times { said.clone() } else { BTreeSet::new() });
        } else if times > 1 {
            out.insert(name.clone(), BTreeSet::new());
        }
    }
    out
}

/// Node and others write whole paths. In a copy of the project they would be others.
pub(crate) fn without_root<'a>(text: &'a str, root: &Path) -> Cow<'a, str> {
    let real = root.canonicalize().unwrap_or_default();
    let mut text = Cow::Borrowed(text);
    for root in [root, &real].map(|r| r.display().to_string()) {
        if root.len() > 1 && text.contains(&root) {
            let whole = format!(r"(^|[^\w./-])(?:file://)?{}/", regex::escape(&root));
            let whole = Regex::new(&format!("(?m){whole}")).expect("escaped");
            text = whole.replace_all(&text, "$1").into_owned().into();
        }
    }
    text
}

/// Cargo runs no more test programs after one that fails, and other tools can be asked to do the same.
fn stopped_early(text: &str) -> bool {
    let cargo = text.contains("test failed, to rerun pass");
    let all = text.contains(" target failed:") || text.contains(" targets failed:");
    // Pytest runs no test at all when one file does not load.
    let pytest = text.contains("Interrupted: ") && text.contains(" during collection");
    cargo && !all || pytest || text.contains("! stopping after ")
}

/// The exit code decides; the text only adds details.
pub fn read(ok: bool, text: &str) -> Checked {
    let text = &*runs::unmixed(text);
    let mut runs = runs::read(text);
    let node = runs::node(text);
    let sum = |first: Option<u32>, more: fn(&runs::Runs) -> u32| {
        first.into_iter().chain(runs.iter().map(more)).reduce(u32::saturating_add)
    };
    let (passed, skipped) = (sum(passed(text), |r| r.passed), sum(skipped(text), |r| r.skipped));
    let (mut names, mut spots, mut count, mut all) = (vec![], vec![], None, None);
    let mut which = BTreeMap::new();
    let lost = runs.iter().any(|r| !r.failed.is_empty() && !r.complete());
    if !ok {
        let others = broken(text);
        count = sum(others, |r| r.broken);
        names = failed(text, node.as_ref());
        // With one name missing, the others would say that nothing else failed.
        if !runs.iter().all(runs::Runs::complete) || node.as_ref().is_some_and(|n| !n.whole) {
            names.clear();
        } else {
            names.extend(runs::once(runs.iter_mut().flat_map(|r| std::mem::take(&mut r.failed)).collect()));
        }
        all = match others {
            // These readers have checked already that nothing is missing.
            None | Some(0) if runs.iter().any(|r| r.broken > 0) => {
                (!names.is_empty() && !stopped_early(text)).then(|| names.clone())
            }
            _ if runs.iter().all(|r| r.broken == 0) => each(text, others, &names, node.as_ref()),
            _ => None,
        };
        spots = places(text, &names);
        spots.extend(runs.iter_mut().flat_map(|r| std::mem::take(&mut r.places)));
        let mut said = runs::listed(text);
        said.extend(node.into_iter().flat_map(|n| n.which));
        said.extend(runs.iter_mut().flat_map(|r| std::mem::take(&mut r.which)));
        which = which_tests(text, &names, all.as_ref(), &said);
    }
    Checked {
        ok,
        passed,
        skipped,
        failed: names,
        places: spots,
        which: which.into(),
        broken: count,
        early: !ok && stopped_early(text),
        lost: !ok && lost,
        each: all,
        time: crate::session::now(),
        ..Checked::default()
    }
}

/// See [`Checked::each`]. `broken` is what the tool counts, `names` are the different names in the whole text.
fn each(text: &str, broken: Option<u32>, names: &[String], node: Option<&runs::Node>) -> Option<Vec<String>> {
    static SUITES: OnceLock<Regex> = OnceLock::new();
    // A file of tests that could not be read is in no count. Unittest gives an unexpected success no name.
    let unnamed = ["Test suite failed to run", "Failed Suites", "unexpected successes="];
    if stopped_early(text) || unnamed.iter().any(|w| text.contains(w)) {
        return None;
    }
    let starts = |s: &str| text.lines().filter(|l| l.starts_with(s)).count();
    // Cargo lists every test program that failed, also one that crashed before it said which test it was.
    if starts("error: test failed, to rerun pass") > starts("test result: FAILED") {
        return None;
    }
    if let Some(node) = node {
        // It has counted already. Another tool in the same output can have failures of its own.
        return (node.whole && broken == Some(node.count) && names == node.names && !names.is_empty())
            .then(|| names.to_vec());
    }
    // Several tests of Jest can share a name.
    if let Some(all) = runs::jest(text)
        && broken == Some(all.len() as u32)
        && !all.is_empty()
        && all.iter().collect::<BTreeSet<_>>() == names.iter().collect()
    {
        return Some(all);
    }
    // Node lists the failures again at the end.
    let once = text.split("\u{2716} failing tests:").next().unwrap_or(text);
    let all: Vec<String> = once.lines().flat_map(|l| failed(l, None)).collect();
    let Some(count) = broken else {
        return (!all.is_empty() && go_named_all(text)).then_some(all);
    };
    let count = count as usize;
    // Node names a group with a failure in it as well, but does not count it.
    let groups = number(r"(?m)^(?:#|\u{2139}) suites (\d+)", text, &SUITES).unwrap_or(0) as usize;
    let one_each = all.iter().collect::<BTreeSet<_>>().len();
    let fits = count == one_each || (all.len().saturating_sub(groups)..=all.len()).contains(&count);
    if count > 0 && names.len() == count {
        // As many different names as failures, so each has its own. Some can only be read in the whole text.
        return Some(names.to_vec());
    }
    (count > 0 && fits).then_some(all)
}

/// Go gives no number. But each package that fails says so in a line of its own, after the names. Without a
/// name it was not built, and after a panic the rest of its tests did not run.
fn go_named_all(text: &str) -> bool {
    let (mut packages, mut named) = (0, false);
    for l in text.lines() {
        if l.trim_start().starts_with("--- FAIL: ") {
            named = true;
        } else if l.starts_with("panic: ") {
            return false;
        } else if l.starts_with("FAIL\t") {
            if !std::mem::take(&mut named) {
                return false;
            }
            packages += 1;
        }
    }
    packages > 0
}

/// `tests/test_a.py::TestLogin::test_logout[1]` is `logout[1]` in a list where room is short.
pub fn short(name: &str) -> &str {
    let last = [" › ", " > ", "::"].iter().fold(name, |n, s| n.rsplit(s).next().unwrap_or(n));
    let bare = last.strip_prefix("test_").or_else(|| last.strip_prefix("Test")).unwrap_or(last);
    if bare.is_empty() { last } else { bare }
}

const FILE: &str = "last_check.json";

impl Checked {
    /// Whether `name`, which failed here and in `old`, is surely the same test. Where several tests have that
    /// name, both outputs have to say which one it was.
    pub fn same_test(&self, old: &Checked, name: &str) -> bool {
        match (self.which.get(name), old.which.get(name)) {
            (None, None) => true,
            (Some(now), Some(old)) => !now.is_empty() && now.is_subset(old),
            _ => false,
        }
    }

    pub fn load(brain: &Path) -> Option<Checked> {
        serde_json::from_slice(&std::fs::read(brain.join(FILE)).ok()?).ok()
    }

    pub fn save(&self, brain: &Path) -> Result<()> {
        let text = serde_json::to_vec(self).map_err(|e| e.to_string())?;
        std::fs::write(brain.join(FILE), text).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_only_the_tests_that_failed() {
        let one = |line: &str, n: &str| only(line, &[n.to_string()]);
        let id = "tests/test_a.py::test_x[a b]";
        assert_eq!(
            one(".venv/bin/python -m pytest -q", id).unwrap(),
            format!(".venv/bin/python -m pytest -q {}", crate::text::quote(id))
        );
        assert_eq!(
            one("cargo test -q", "a::bad").unwrap(),
            format!("cargo test -q -- --exact {}", crate::text::quote("a::bad"))
        );
        assert_eq!(
            one("go test ./...", "TestA/big").unwrap(),
            format!("go test ./... -count=1 -run {}", crate::text::quote("^(TestA)$"))
        );
        // Where that is not sure to work, the whole check runs instead.
        for line in ["npm test", "pytest && ruff check", "cargo test -- --nocapture", "go test -run A ./..."]
        {
            assert_eq!(one(line, "a"), None, "{line}");
        }
        assert_eq!(only("pytest", &[]), None);
    }

    #[test]
    fn knows_the_check_in_other_words() {
        let root = Path::new("/work/app");
        for (check, line) in [
            ("cargo test -q", "cargo test"),
            ("cargo test -q", "cd /work/app && cargo test 2>&1"),
            ("npm test", "npm run test"),
            ("python3 -m pytest -q", "python3 -m pytest -v"),
        ] {
            assert!(same(check, line, root), "{line}");
        }
        for (check, line) in [
            ("cargo test -q", "cargo test login"),
            ("cargo test -q", "cargo test | tail -5"),
            ("cargo test -q", "cd sub && cargo test"),
            ("npm test", "npm run test:unit"),
            ("make test", "make"),
        ] {
            assert!(!same(check, line, root), "{line}");
        }
    }

    #[test]
    fn finds_the_closest_tests() {
        let root = std::env::temp_dir().join(format!("td-near-{}", std::process::id()));
        for (f, t) in [
            ("Cargo.toml", "[workspace]\nmembers = [\"a\"]\n"),
            ("a/Cargo.toml", "[package]\nname = \"first\"\n"),
            ("a/src/lib.rs", ""),
        ] {
            std::fs::create_dir_all(root.join(f).parent().unwrap()).unwrap();
            std::fs::write(root.join(f), t).unwrap();
        }
        let n = |line: &str, files: &[&str], tests: &[&str]| {
            let v = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
            near(line, &root, &v(files), &v(tests))
        };
        assert_eq!(
            n("cargo test -q", &["a/src/lib.rs", "a/src/x.rs"], &[]).unwrap(),
            "cargo test -q -p first"
        );
        assert_eq!(n("cargo test -q --workspace", &["a/src/lib.rs"], &[]).unwrap(), "cargo test -q -p first");
        assert_eq!(n("cargo test -q", &["a/src/lib.rs", "README.md"], &[]), None);
        assert_eq!(n("go test ./...", &["b/x.go", "main.go"], &[]).unwrap(), "go test . ./b");
        let py = "python3 -m pytest -q";
        assert_eq!(n(py, &["a.py"], &["tests/test_a.py"]).unwrap(), format!("{py} 'tests/test_a.py'"));
        // Without a sure answer everything runs at once.
        assert_eq!(n(py, &["a.py"], &[]), None);
        assert_eq!(n(py, &["a.py", "tests/conftest.py"], &["tests/test_a.py"]), None);
        assert_eq!(n("npm test", &["a.js"], &["a.test.js"]), None);
        std::fs::remove_dir_all(&root).unwrap();
        for t in ["tests/a.py", "a/test_x.py", "x_test.go", "src/a.test.ts", "src/FooTest.java"] {
            assert!(is_test(t), "{t}");
        }
        for t in ["src/latest.py", "contest.js", "src/testing_tools.rs", "tests/README.md"] {
            assert!(!is_test(t), "{t}");
        }
    }

    #[test]
    fn reads_problems() {
        let p = problems(
            "src/a.rs:3:5: error[E0308]: mismatched\nsrc/a.rs:1:1: warning: unused\nerror: could not compile\nsrc/b.ts(4,2): error TS2322: no\n",
        );
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].0, "src/a.rs::: error[E]: mismatched");
    }

    #[test]
    fn knows_two_tests_of_the_same_name_apart() {
        let places = |text: &str| places(text, &[]);
        let a = places(
            "FAIL: test_x (m.A.test_x)\nFAIL\tapp/a\t0.1s\nerror: test failed, to rerun pass `-p a --lib`",
        );
        let b = places(
            "FAIL: test_x (m.B.test_x)\nFAIL\tapp/b\t0.1s\nerror: test failed, to rerun pass `-p b --lib`",
        );
        assert!(a.len() == 3 && a.iter().all(|p| !b.contains(p)), "{a:?}");
        let line = |n: u32| places(&format!("  location: '/w/a.test.js:{n}:1'"));
        assert!(line(3) == line(4) && line(3).len() == 1);
        assert_eq!(places("test at tests/a.test.js:3:1\n"), ["tests/a.test.js"]);
    }

    #[test]
    fn says_which_of_the_tests_with_one_name_failed() {
        // Whether `old` shows that what fails in `now` failed there too.
        let sure = |now: &str, old: &str| {
            let (now, old) = (read(false, now), read(false, old));
            let all = |c: &Checked| c.each.as_ref().is_some_and(|e| !e.is_empty());
            assert!(all(&now) && all(&old) && now.failed == old.failed, "{now:?} {old:?}");
            now.failed.iter().all(|n| now.same_test(&old, n))
        };
        // Cargo and Go name the package after its tests. In each pair, two tests changed places.
        let cargo = |a: &str, b: &str| {
            let one = |t: &str, p: &str| {
                format!(
                    "test t::{t} ... FAILED\ntest result: FAILED. 1 passed; 1 failed; 0 ignored\nerror: test failed, to rerun pass `-p {p} --lib`\n"
                )
            };
            format!("{}{}error: 2 targets failed:\n", one(a, "one"), one(b, "two"))
        };
        let (x, y) = (cargo("x", "x"), cargo("x", "y"));
        assert!(sure(&x, &x) && sure(&y, &y));
        let go = |a: &str, b: &str| {
            format!(
                "--- FAIL: {a} (0.00s)\nFAIL\nFAIL\tapp/one\t0.1s\n--- FAIL: {b} (0.00s)\nFAIL\nFAIL\tapp/two\t0.1s\n"
            )
        };
        assert!(sure(&go("TestX", "TestX"), &go("TestX", "TestX")));
        for (now, old) in [(cargo("x", "y"), cargo("y", "x")), (go("TestX", "TestY"), go("TestY", "TestX"))] {
            let (now, old) = (read(false, &now), read(false, &old));
            assert!(now.places == old.places && now.failed.iter().all(|n| old.failed.contains(n)));
            assert!(!now.failed.iter().any(|n| now.same_test(&old, n)), "{now:?}");
        }
        let unit = "FAIL: test_a (m.A.test_a)\nFAIL: test_a (m.B.test_a)\nRan 3 tests in 0s\n\nFAILED (failures=2)\n";
        assert!(sure(unit, unit));
        // One of the two is repaired, and that says nothing against the other.
        let one = unit.replace("FAIL: test_a (m.B.test_a)\n", "").replace("=2", "=1");
        assert!(sure(&one, unit) && !sure(unit, &one));
        // Maven does not tell two modules apart.
        let maven = "[ERROR] a.T.x -- Time elapsed: 0.1 s <<< FAILURE!\n";
        let sum = |n: u32| format!("[ERROR] Tests run: 9, Failures: {n}, Errors: 0, Skipped: 0\n");
        let (one, two) = (format!("{maven}{}", sum(1)), format!("{maven}{maven}{}", sum(2)));
        assert!(sure(&one, &one) && !sure(&two, &two));
        // TAP names tests that passed, too.
        let tap = |a: &str, b: &str| format!("{a} 1 - adds\n{b} 2 - adds\n# pass 1\n# fail 1\n");
        let (first, second) = (tap("not ok", "ok"), tap("ok", "not ok"));
        assert!(sure(&first, &first) && !sure(&first, &second));
    }

    #[test]
    fn counts_what_failed() {
        for (text, n) in [
            (
                "test result: FAILED. 3 passed; 1 failed; 0 ignored\ntest result: FAILED. 0 passed; 2 failed;\n",
                3,
            ),
            ("Tests:       2 failed, 3 passed, 5 total\n", 2),
            ("      Tests  2 failed | 3 passed (5)\n", 2),
            ("# pass 9\n# fail 4\n# cancelled 1\n", 5),
            ("== 2 failed, 3 passed, 1 error in 0.1s ==\n", 3),
            ("1 error in 0.1s\n", 1),
            ("Ran 5 tests in 0.1s\n\nFAILED (failures=2, skipped=1)\n", 2),
            ("Ran 9 tests in 0.1s\n\nFAILED (failures=2, errors=3, expected failures=4)\n", 5),
        ] {
            assert_eq!(read(false, text).broken, Some(n), "{text}");
        }
        assert_eq!(read(false, "Killed\n").broken, None);
        let one = "error: test failed, to rerun pass `--lib`\n";
        assert!(read(false, one).early && !read(false, &format!("{one}error: 1 target failed:\n")).early);
    }

    #[test]
    fn every_failure_of_the_other_tools_has_a_name_too() {
        let mocha = "  1 passing (2ms)\n  2 failing\n\n  1) a\n       works:\n     Error: x\n\n  2) b\n       works:\n     Error: x\n";
        let names = |t: &str| read(false, t).each;
        assert_eq!(names(mocha).unwrap(), ["a \u{203a} works", "b \u{203a} works"]);
        assert_eq!(names(&mocha.replace("2 failing", "3 failing")), None);
        // Two tools in one run: the second one has a failure that we cannot name.
        assert_eq!(names(&format!("{mocha}Tests:       1 failed, 1 total\n")), None);
        let pytest = "=== short test summary info ===\nERROR tests/x.py - ImportError: no\nFAILED tests/a.py::b - no\n1 failed, 1 error in 0.1s\n";
        assert_eq!(names(pytest).unwrap().len(), 2);
        let jest = " FAIL  ./a.test.js\n  \u{25cf} works\n\n    x\n\nTests:       1 failed, 1 total\n";
        assert_eq!(names(jest).unwrap(), ["./a.test.js \u{203a} works"]);
    }

    #[test]
    fn knows_whether_every_failure_has_a_name() {
        let node = "\u{25b6} A\n  \u{2716} works (0.1ms)\n\u{2716} A (0.2ms)\n\u{25b6} B\n  \u{2716} works (0.3ms)\n\u{2716} B (0.3ms)\n\u{2139} suites 2\n\u{2139} pass 1\n\u{2139} fail 2\n\n\u{2716} failing tests:\n\ntest at a.test.js:3:19\n\u{2716} works (0.1ms)\n\ntest at a.test.js:3:74\n\u{2716} works (0.3ms)\n";
        let cargo = "a --- FAILED\ntest result: FAILED. 1 passed; 1 failed;\nerror: test failed, to rerun pass `--lib`\n";
        let end = "error: 1 target failed:\n    `--lib`\n";
        for (text, n) in [
            (node.to_string(), Some(2)),
            (format!("{cargo}{end}"), Some(1)),
            // It stopped there. And then: another test program crashed.
            (cargo.into(), None),
            (format!("{cargo}error: test failed, to rerun pass `--test b`\n{end}"), None),
            ("FAILED a.py::x - no\n1 failed in 0.1s\n".into(), Some(1)),
            ("FAILED a.py::x - no\n1 failed, 1 error in 0.1s\n".into(), None),
            ("FAILED a.py::x - no\n".into(), None),
            (
                "FAIL: test_a (m.A)\nERROR: test_b (m.A)\nRan 3 tests in 0s\n\nFAILED (failures=1, errors=1, skipped=1)\n".into(),
                Some(2),
            ),
            ("--- FAIL: TestA (0.0s)\nFAIL\nFAIL\tx/a\t0.1s\n".into(), Some(1)),
            ("--- FAIL: TestA (0.0s)\nFAIL\nFAIL\tx/a\t0.1s\nFAIL\tx/b [build failed]\n".into(), None),
            ("--- FAIL: TestA (0.0s)\npanic: no\nFAIL\tx/a\t0.1s\n".into(), None),
            (
                "  \u{25cf} a \u{203a} b\n  \u{25cf} Test suite failed to run\nTests:       1 failed, 1 total\n".into(),
                None,
            ),
        ] {
            assert_eq!(read(false, &text).each.map(|e| e.len()), n, "{text}");
        }
    }

    #[test]
    fn counts_what_was_skipped() {
        for (text, n) in [
            (
                "test result: ok. 3 passed; 0 failed; 2 ignored; 0 measured\ntest result: ok. 1 passed; 0 failed; 1 ignored;",
                Some(3),
            ),
            ("Tests:       1 skipped, 2 todo, 3 passed, 6 total", Some(3)),
            ("      Tests  3 passed | 1 skipped (4)", Some(1)),
            ("# pass 3\n# fail 0\n# skipped 1\n# todo 0", Some(1)),
            ("==== 1 failed, 3 passed, 2 skipped, 1 xfailed, 4 warnings in 0.10s ====", Some(3)),
            ("Ran 2 tests in 0.0s\n\nOK (skipped=1)", Some(1)),
            ("3 passed in 0.10s", None),
            ("I skipped 4 lunches", None),
        ] {
            assert_eq!(read(true, text).skipped, n, "{text}");
        }
    }

    #[test]
    fn reads_the_common_test_tools() {
        for (name, text, n, bad) in [
            (
                "pytest",
                "..F\nFAILED tests/test_a.py::test_logout - assert 1 == 2\nERROR tests/test_b.py::T::test_x[a b]\n1 failed, 12 passed, 1 error in 0.12s\n",
                Some(12),
                vec!["tests/test_a.py::test_logout", "tests/test_b.py::T::test_x[a b]"],
            ),
            (
                "pytest, parts of a test",
                "SUBFAILED(code='a b') tests/a.py::T::test_x - AssertionError: 'a' != 'b (c) d'\nSUBFAILED[odd] (i=1) tests/a.py::T::test_x - assert 1\n1 failed, 10 passed, 41 subtests passed in 0.06s\n",
                Some(10),
                vec!["tests/a.py::T::test_x"],
            ),
            ("pytest, all bad", "FAILED a.py::test_x\n1 failed in 0.02s\n", None, vec!["a.py::test_x"]),
            (
                "unittest",
                "FAIL: test_a (m.C.test_a)\n---\nRan 5 tests in 0.1s\n\nFAILED (failures=1, errors=1)\n",
                Some(3),
                vec!["test_a"],
            ),
            (
                "cargo",
                "test a::ok ... ok\ntest a::bad ... FAILED\ntest result: FAILED. 3 passed; 1 failed; 0 ignored\ntest result: ok. 4 passed; 0 failed;\n",
                Some(7),
                vec!["a::bad"],
            ),
            (
                "node 24",
                "▶ outer\n  ✖ bad (0.2ms)\n✖ outer (1.5ms)\nℹ tests 3\nℹ pass 1\nℹ fail 2\n\n✖ failing tests:\n\ntest at a.test.js:3:1\n✖ bad (0.2ms)\n",
                Some(1),
                vec!["bad"],
            ),
            (
                "node 22, to a pipe",
                "    not ok 2 - bad\n      ---\n      failureType: 'testCodeFailure'\n      ...\nnot ok 1 - outer\n  ---\n  type: 'suite'\n  failureType: 'subtestsFailed'\n  ...\n# pass 1\n# fail 1\n",
                Some(1),
                vec!["bad"],
            ),
            ("cargo -q", "a::bad --- FAILED\n", None, vec!["a::bad"]),
            (
                "cargo, an example in the docs",
                "src/lib.rs - Either<L,R>::is_left (line 233) --- FAILED\ntest src/lib.rs - b (line 2) ... FAILED\ntest result: FAILED. 59 passed; 2 failed; 0 ignored\n",
                Some(59),
                vec!["src/lib.rs - Either<L,R>::is_left (line 233)", "src/lib.rs - b (line 2)"],
            ),
            (
                "go",
                "--- FAIL: TestA (0.00s)\n    --- FAIL: TestA/big (0.00s)\nFAIL\nFAIL\tx 0.1s\n",
                None,
                vec!["TestA/big"],
            ),
            (
                "jest",
                "  ● login › sends mail\n\nTests:       1 failed, 13 passed, 14 total\n",
                Some(13),
                vec!["login › sends mail"],
            ),
            (
                "vitest",
                " FAIL  src/a.test.ts > login > sends mail\n      Tests  1 failed | 13 passed (14)\n",
                Some(13),
                vec!["src/a.test.ts > login > sends mail"],
            ),
            ("node", "not ok 2 - adds\n# pass 3\n# fail 1\n", Some(3), vec!["adds"]),
            ("other", "BUILD FAILED\nmake: *** [test] Error 1\n", None, vec![]),
        ] {
            let c = read(false, text);
            assert_eq!((c.passed, c.failed), (n, bad.iter().map(|s| s.to_string()).collect()), "{name}");
        }
        assert!(read(true, "FAILED a.py::test_x\n").failed.is_empty());
        assert_eq!(short("tests/test_a.py::T::test_logout[1]"), "logout[1]");
        assert_eq!(short("login › sends mail"), "sends mail");
        assert_eq!((short("a::bad"), short("TestA/big"), short("test_")), ("bad", "A/big", "test_"));
    }
}
