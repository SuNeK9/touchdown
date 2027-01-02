//! A repository that only holds projects, such as `backend` and `frontend`. The check of the whole repository
//! stays as it is. After it comes the own check of each project that was changed.

use crate::text::{folder_word, some};
use ignore::gitignore::Gitignore;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::Path;
use std::rc::Rc;
use touchdown_brain::{build_command, check_command, has_jvm_tests, is_foreign, is_jvm_check};

/// How many folders are looked at for projects.
const MOST: usize = 20_000;
pub(crate) const TOO_MANY: &str = "This repository has more than 20,000 folders. Projects after that were not looked for, so they are not tested.";
pub(crate) const PASSED: &str = "passed";
pub(crate) const UNSURE: &str = "unsure";

pub(crate) struct Part {
    /// From the top of the repository.
    pub name: String,
    /// Run from the top. `None` when nothing here can check it.
    pub line: Option<String>,
    /// It has no tests, so its check shows only whether it builds.
    pub builds: bool,
    /// Pytest from the top may find its tests too.
    pub python: bool,
}

#[derive(Default)]
pub(crate) struct Projects {
    /// False where a check was set.
    pub on: bool,
    /// Changed files, until a round of checks reached its end.
    pub waits: BTreeSet<String>,
    /// The files when `waits` was last brought up to date in this turn.
    pub seen: Option<String>,
    /// Something was changed in this turn, or work that was stopped goes on.
    pub go: bool,
    pub builds: bool,
    /// The changed projects of this turn and their results. Anything but `PASSED` and `UNSURE` is a reason why
    /// there is none.
    pub results: BTreeMap<String, &'static str>,
}

impl Projects {
    pub fn new_turn(&mut self, goes_on: bool) {
        let waits = std::mem::take(&mut self.waits);
        *self = Projects { on: self.on, go: goes_on && !waits.is_empty(), waits, ..Projects::default() };
    }

    pub fn changed(&mut self, files: impl Iterator<Item = String>) {
        for f in files.filter(|f| !f.ends_with(".md")) {
            self.waits.insert(f);
            self.go = true;
        }
    }

    pub fn note(&mut self, part: &Part, result: Result<bool, &'static str>) {
        self.builds |= result == Ok(true);
        self.results.insert(part.name.clone(), result.err().unwrap_or(PASSED));
    }

    /// What was tested and what was not. `top` says that the check of the whole repository passed.
    pub fn words(&self, parts: &[Part], top: bool) -> Vec<String> {
        let with =
            |r: &str| self.results.iter().filter(|x| *x.1 == r).map(|x| x.0.clone()).collect::<Vec<_>>();
        let (mut passed, unsure) = (with(PASSED), with(UNSURE));
        if top {
            passed.insert(0, "pytest from the top".into());
        }
        let not = parts.iter().filter_map(|p| match self.results.get(&p.name) {
            Some(&PASSED | &UNSURE) => None,
            Some(why) => Some(format!("{} ({why})", p.name)),
            None => (!(top && p.python && p.line.is_some())).then(|| p.name.clone()),
        });
        let not: Vec<String> = not.collect();
        let mut all = vec![];
        if !unsure.is_empty() {
            all.push(format!("Not sure: the tests of {} fail in their own folder", some(&unsure)));
        }
        let said = [("Check passed", passed), ("Not tested", not)].into_iter().filter(|s| !s.1.is_empty());
        all.push(said.map(|s| format!("{}: {}", s.0, some(&s.1))).collect::<Vec<_>>().join(". "));
        all
    }
}

/// The projects in here, and whether every folder was looked at. None if the top is a project itself, or if there
/// are not at least two. What is inside of a project with tests belongs to it.
pub(crate) fn find(root: &Path) -> (Vec<Part>, bool) {
    let mut parts: Vec<Part> = vec![];
    if !root.join(".git").exists() || !touchdown_brain::is_only_a_folder(root) {
        return (parts, true);
    }
    let mut queue = VecDeque::from([(root.to_path_buf(), Rc::new(vec![]))]);
    // Each folder is read only once, because there can be thousands.
    for _ in 0..MOST {
        let Some((dir, mut rules)) = queue.pop_front() else { break };
        let (mut names, mut inner) = (vec![], vec![]);
        for e in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if e.file_type().is_ok_and(|t| t.is_dir()) && !name.starts_with('.') && !is_foreign(&name) {
                inner.push(e.path());
            }
            names.push(name);
        }
        if let Some(sure) = touchdown_brain::says_project(&names).filter(|_| dir != root) {
            let part = Part::new(root, &dir);
            let tests = part.line.is_some() && !part.builds;
            if sure || part.line.is_some() {
                parts.push(part);
            }
            if tests {
                continue;
            }
        }
        if names.iter().any(|n| n == ".gitignore") {
            let own = Gitignore::new(dir.join(".gitignore")).0;
            rules = Rc::new([&rules[..], &[own]].concat());
        }
        // The rule that is closest to the folder decides.
        inner.retain(|d| {
            let rule = rules.iter().rev().map(|r| r.matched(d, true)).find(|m| !m.is_none());
            !rule.is_some_and(|m| m.is_ignore())
        });
        // So that it is always the same folders when there are too many.
        inner.sort();
        queue.extend(inner.into_iter().map(|d| (d, rules.clone())));
    }
    parts.sort_by(|a, b| a.name.cmp(&b.name));
    // One project in Python can keep its code and its tests in two folders.
    let checks = parts.iter().filter(|p| p.line.is_some()).count();
    let several = parts.len() > 1 && (checks > 1 || checks == 1 && parts.iter().any(|p| !p.python));
    (if several { parts } else { vec![] }, queue.is_empty())
}

impl Part {
    fn new(root: &Path, dir: &Path) -> Part {
        let name = dir.strip_prefix(root).unwrap_or(dir).to_string_lossy().into_owned();
        let tests = check_command(dir);
        let runs = |w: &str| tests.as_ref().is_some_and(|c| c.contains(w));
        let python = runs(" -m pytest") || runs(" -m unittest");
        let python = python || tests.is_none() && touchdown_brain::is_python(dir);
        let builds = tests.as_ref().is_none_or(|c| is_jvm_check(c) && !has_jvm_tests(dir));
        let line = tests.or_else(|| build_command(dir));
        Part { line: line.map(|c| format!("cd {} && {c}", folder_word(&name))), name, builds, python }
    }
}

/// The project that a file belongs to: the innermost one.
pub(crate) fn owner<'a>(parts: &'a [Part], f: &str) -> Option<&'a str> {
    let of = parts.iter().map(|p| p.name.as_str()).filter(|n| Path::new(f).starts_with(n));
    of.max_by_key(|n| n.len())
}
