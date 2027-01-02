//! `touchdown ref --last 20`: the verdict for each of the last commits, and what they add up to.
//!
//! Every commit is tested in a clean copy and compared with the one before it. It counts as a break only if a
//! test that this commit did not touch passed before it and fails with it, each seen at least three times. Whatever can have
//! another reason than the code, such as other packages, is no call.

use super::*;
use crate::text::one_line;
use std::collections::HashMap;

/// More would take a whole night, and the packages of so long ago are not here anyway.
pub const MOST: usize = 200;

/// The verdict for one commit.
#[derive(Clone, Debug)]
pub struct Row {
    /// Its short id.
    pub commit: String,
    /// The first line of its message, without the people that git and GitHub write into it.
    pub subject: String,
    pub merge: bool,
    pub call: Call,
    pub reason: String,
    pub passed: Option<u32>,
    /// For `NoGood` what it broke, otherwise what fails.
    pub failed: Vec<String>,
    /// The first later commit where all tests pass, these among them, and how many commits later.
    pub repaired: Option<(String, usize)>,
}

#[derive(Clone, Debug, Default)]
pub struct Record {
    /// The oldest first.
    pub rows: Vec<Row>,
    /// The name of the project's folder.
    pub project: String,
    /// Why nothing could be tested at all.
    pub why: Option<String>,
    pub stopped: bool,
    /// The clone has only the newest commits.
    pub shallow: bool,
    pub check: Option<String>,
    pub notes: Vec<String>,
    pub boxed: bool,
    pub seconds: f64,
}

impl Record {
    pub fn count(&self, call: Call) -> usize {
        self.rows.iter().filter(|r| r.call == call).count()
    }

    /// How many commits in a row had all tests passing, at best.
    pub fn streak(&self) -> usize {
        self.rows.split(|r| r.call != Call::Touchdown).map(<[Row]>::len).max().unwrap_or(0)
    }

    /// One word for all of it, for the exit code.
    pub fn call(&self) -> Call {
        match () {
            _ if self.stopped => Call::Stopped,
            _ if self.count(Call::NoGood) > 0 => Call::NoGood,
            _ if self.count(Call::FailedBefore) > 0 => Call::FailedBefore,
            _ if self.count(Call::Touchdown) > 0 => Call::Touchdown,
            _ => Call::NoCall,
        }
    }
}

struct Commit {
    id: String,
    short: String,
    tree: String,
    parents: usize,
    subject: String,
}

/// What the tests of a commit said, or why they did not run.
type Played = std::result::Result<Run, String>;

struct Season<'a> {
    game: Game,
    eyes: &'a Eyes,
    place: Place,
    /// The newest first, and at the end the one before them, if it is there.
    all: Vec<Commit>,
    /// The command was found by us, so an old commit can have another one.
    found: bool,
    /// Tests that gave two answers for the same code.
    flaky: BTreeSet<String>,
}

/// Tests the last `last` commits of the branch, as `--first-parent` lists them. Uses `dir`, `check` and
/// `sandbox` of the options.
pub fn season(
    router: Arc<Router>,
    ui: Arc<dyn Ui>,
    cancel: Cancel,
    o: &Options,
    last: usize,
) -> Result<Record> {
    let began = Instant::now();
    let root = project_root(&o.dir)?;
    let place = Place::new()?;
    let eyes = Eyes::new(&root, &place.base)?;
    let (all, shallow) = commits(&eyes, last)?;
    let count = all.len().min(last);
    let brain = Brain::visit(&root, &router.home().0, &place.base.join("notes"))
        .map_err(|e| format!("the project's settings could not be read: {e}"))?;
    let set = brain.dir().join("check").exists();
    let line = match &o.check {
        Some(c) => Some(c.trim().to_string()).filter(|c| !c.is_empty()),
        None => check_of(&brain, &root).filter(|_| {
            set || touchdown_brain::check_command(&root).is_some()
                && !super::install::only_holds_projects(&root, &o.dir)
        }),
    };
    let project = root.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
    let record = Record { project, shallow, boxed: o.sandbox, ..Record::default() };
    let Some(line) = line else {
        let why = super::install::no_tests(&root, &o.dir, &format!("ref --last {last}"));
        return Ok(Record { why: Some(why), ..record });
    };
    let clean = redactor(&router, &root);
    let record = Record { check: Some(clean.clean(&line)), ..record };
    let small = line == "make test" && touchdown_brain::has_cmake_tests(&root);
    let why = match () {
        _ if small && o.check.is_none() && !set => {
            Some("`make test` may leave out tests of this project. Name the check yourself with --check.")
        }
        _ if stale(&root) => Some(
            "The packages in node_modules are not those of package-lock.json, so the tests cannot be trusted here. Run `npm ci` first.",
        ),
        _ => None,
    };
    if let Some(why) = why {
        return Ok(Record { why: Some(why.into()), ..record });
    }
    let rules = router.config.read().unwrap().rules.clone();
    let rules = rules.and(Rules::of_project(&root, &router.home().0)?);
    let mut notes = vec![];
    let cargo = line.starts_with("cargo test") && !line.contains("--workspace");
    if cargo && touchdown_brain::cargo_default(&root) {
        notes.push("Only the packages in `default-members` of Cargo.toml were tested.".into());
    }
    let game = Game {
        router,
        ui,
        cancel,
        root,
        line: to_the_end(&line),
        rules,
        boxed: o.sandbox,
        small: false,
        point: Err(String::new()),
        repeated: true,
        unsteady: vec![],
        brought: vec![],
        same_tests: false,
        alone: false,
        no_pytest: false,
        allowed: false,
        now: None,
        then: None,
    };
    let found = o.check.is_none() && !set;
    let mut s = Season { game, eyes: &eyes, place, all, found, flaky: BTreeSet::new() };
    let played = s.play(count);
    if s.game.cancel.is_stopped() {
        return Ok(Record { stopped: true, ..record });
    }
    let played = match played {
        Ok(p) => p,
        Err(why) => return Ok(Record { why: Some(why), ..record }),
    };
    let mut rows = vec![];
    for i in 0..count {
        let mut r = s.judge(i, &played, shallow);
        if s.game.cancel.is_stopped() {
            return Ok(Record { stopped: true, ..record });
        }
        r.reason = clean.clean(&r.reason);
        r.subject = clean.clean(&r.subject);
        rows.push(r);
    }
    rows.iter_mut().for_each(|r| s.take_back(r));
    for i in (0..count).filter(|i| rows[*i].call == Call::NoGood).collect::<Vec<_>>() {
        let Ok(broke) = &played[i] else { continue };
        let good = |k: &usize| {
            rows[*k].call == Call::Touchdown
                && played[*k].as_ref().is_ok_and(|r| skipped(r) <= skipped(broke))
                && rows[i].failed.iter().all(|t| s.still_there(&s.all[*k].id, t))
        };
        let repaired = (0..i).rev().find(good).map(|k| (rows[k].commit.clone(), i - k));
        rows[i].repaired = repaired;
    }
    rows.reverse();
    Ok(Record { rows, notes, seconds: began.elapsed().as_secs_f64(), ..record })
}

fn skipped(r: &Run) -> u32 {
    r.counts.skipped.unwrap_or(0)
}

/// A failure of this kind hides the tests behind it: a file that could not be loaded, or what runs before them.
fn hides(test: &str) -> bool {
    let t = test.to_lowercase();
    is_code(test) || ["_failedtest", "setup", "teardown", "before", "after all"].iter().any(|w| t.contains(w))
}

/// Whether all tests of `now` ran at `old` too, although some failed there.
fn all_ran(now: &Run, old: &Run) -> bool {
    let enough = tally(&old.counts).zip(tally(&now.counts)).is_some_and(|(o, n)| o.0 >= n.0 && o.1 <= n.1);
    let text = &old.check.text;
    let loaded = !broken_code(text) && !text.contains("_FailedTest") && !text.contains("Failed to import");
    enough && loaded && !old.check.failed.iter().any(|t| hides(t))
}

/// The last commits and the one before them. The second value says whether older ones are missing here.
fn commits(eyes: &Eyes, last: usize) -> Result<(Vec<Commit>, bool)> {
    let n = format!("-{}", last + 1);
    let text = eyes
        .ask(&[
            "log",
            "--first-parent",
            &n,
            "-z",
            "--no-show-signature",
            "--format=%H%n%h%n%T%n%P%n%B",
            "HEAD",
            "--",
        ])
        .map_err(|_| "there is no commit yet".to_string())?;
    let all = list(&text).filter_map(|c| {
        let mut l = c.splitn(5, '\n');
        let (id, short, tree) = (l.next()?.into(), l.next()?.into(), l.next()?.into());
        let parents = l.next()?.split_whitespace().count();
        Some(Commit { id, short, tree, parents, subject: subject(l.next().unwrap_or("")) })
    });
    let all: Vec<Commit> = all.collect();
    let shallow = eyes.word(&["rev-parse", "--is-shallow-repository"]).is_some_and(|w| w == "true");
    let short = shallow && all.len() <= last;
    Ok((all, short))
}

/// The first line of a message. Merges name who did the work: `from <name>/<branch>`. That is left out.
fn subject(message: &str) -> String {
    static PULL: OnceLock<Regex> = OnceLock::new();
    static MERGE: OnceLock<Regex> = OnceLock::new();
    static BY: OnceLock<Regex> = OnceLock::new();
    let mut lines = message.lines().map(str::trim).filter(|l| !l.is_empty());
    let first = lines.next().unwrap_or("(no message)");
    let pull =
        PULL.get_or_init(|| Regex::new(r"^Merge pull request (#\d+) from \S+").expect("built-in pattern"));
    let merge = MERGE.get_or_init(|| {
        Regex::new(r"^(Merge (?:remote-tracking )?(?:branch|tag)(?:es)?) '(?:[^']*/)?([^'/]+)'(?: of \S+)?")
            .expect("built-in pattern")
    });
    // Not `@types/node`, which is a package.
    let by = BY.get_or_init(|| {
        Regex::new(r"(?i)[ (,]*\b(?:by|from|thanks(?: to)?|cc|h/t|via)[: ]+@[\w-]+(?:\)|\b)(/?)")
            .expect("built-in pattern")
    });
    let s = match pull.captures(first) {
        // GitHub writes the title below.
        Some(c) => format!("Merge {}{}", &c[1], lines.next().map_or(String::new(), |t| format!(": {t}"))),
        None => merge.replace(first, "$1 '$2'").into_owned(),
    };
    let s = by.replace_all(&s, |c: &regex::Captures| match &c[1] {
        "" => String::new(),
        _ => c[0].to_string(),
    });
    one_line(&s, 200)
}

impl Season<'_> {
    /// Runs the tests of each commit, the newest first, and of the one before them only if that is needed.
    /// An error means that none of them can be tested.
    fn play(&mut self, count: usize) -> Result<Vec<Played>> {
        let mut out: Vec<Played> = vec![];
        let mut trees: HashMap<String, usize> = HashMap::new();
        let mut took: Vec<f64> = vec![];
        let mut late = 0;
        for i in 0..self.all.len() {
            // It is there only to compare the oldest one with.
            if i == count && out[i - 1].as_ref().map_or(true, |r| r.check.ok) {
                break;
            }
            self.game.cancel.check().map_err(|e| e.message)?;
            // The same files give the same answer.
            if let Some(k) = trees.get(&self.all[i].tree) {
                let same = match &out[*k] {
                    Ok(r) => Ok(copy_of(r)),
                    Err(e) => Err(e.clone()),
                };
                out.push(same);
                continue;
            }
            let recent = &took[took.len().saturating_sub(5)..];
            let each = recent.iter().sum::<f64>() / recent.len().max(1) as f64;
            let left = left(each * count.saturating_sub(i).max(1) as f64);
            let what = match i < count {
                true => format!("Commit {} of {count}, {}.{left}", i + 1, self.all[i].short),
                false => format!("The commit before them, {}.{left}", self.all[i].short),
            };
            self.game.ui.event(Event::Notice(what));
            let began = Instant::now();
            let run = match late {
                2.. => Err("not tried, because two other commits ran out of time".into()),
                _ => self.test(i, true),
            };
            if let Err(e) = &run {
                self.game.cancel.check().map_err(|e| e.message)?;
                if e == NOT_HERE && !self.game.boxed {
                    return Err(refused());
                }
            }
            if let Ok(r) = &run {
                self.game.allowed = true;
                took.push(began.elapsed().as_secs_f64());
                late += usize::from(r.check.timed_out);
                self.flaky.extend(r.counts.flaky.iter().cloned());
                if let Some(python) = no_pytest(&self.game.line, &r.check.text) {
                    return Err(self.game.get_pytest(python));
                }
            }
            trees.insert(self.all[i].tree.clone(), i);
            out.push(run);
        }
        Ok(out)
    }

    /// One run of the tests of this commit in a new copy.
    fn test(&mut self, i: usize, look: bool) -> Played {
        let (id, short) = (self.all[i].id.clone(), self.all[i].short.clone());
        if look && let Some(file) = self.other_needs(&id, None) {
            return Err(format!("it needs other packages than those installed now ({file})"));
        }
        let (_, dir) = self.copy(&id)?;
        if self.found && look {
            let own = touchdown_brain::check_command(&dir).map(|l| to_the_end(&l));
            // The command can name a program in the folder.
            let own = own.map(|l| move_paths(&l, &dir, &self.game.root));
            if own.as_deref() != Some(&self.game.line) {
                return Err(match own {
                    Some(l) => format!("it is tested with another command, `{}`", one_line(&l, 60)),
                    None => "there are no tests in it that Touchdown knows how to run".into(),
                });
            }
        }
        let jvm = self.game.line.contains("gradlew") || self.game.line.contains("mvn");
        if jvm && !touchdown_brain::has_jvm_tests(&dir) {
            return Err("no tests ran".into());
        }
        self.game.in_copy(&self.place, &dir, &self.game.line).map_err(|e| match e.contains(&short) {
            true => "it could not be tested".into(),
            false => e,
        })
    }

    /// A clean copy of the commit. What git does not know stays out: whoever gets the commit has none of it.
    fn copy(&mut self, id: &str) -> Result<(State, PathBuf)> {
        let point = self.eyes.point(id, None, String::new(), true);
        let mut state = State::read(self.eyes, &point)?;
        state.kept.clear();
        // What git ignores can still matter, but the packages were compared already.
        state.doubt = state.doubt.filter(|d| !d.starts_with("the packages"));
        let g = &self.game;
        let dir = self.place.copy(&g.root, &state, g.boxed, &g.cancel)?;
        state.bring_kept(&g.root, &dir)?;
        self.place.tidy();
        Ok((state, dir))
    }

    fn judge(&mut self, i: usize, played: &[Played], shallow: bool) -> Row {
        let c = &self.all[i];
        let row = Row {
            commit: c.short.clone(),
            subject: c.subject.clone(),
            merge: c.parents > 1,
            call: Call::NoCall,
            reason: String::new(),
            passed: None,
            failed: vec![],
            repaired: None,
        };
        let now = match &played[i] {
            Ok(r) => r,
            Err(e) => return Row { reason: e.clone(), ..row },
        };
        let row = Row { passed: now.counts.passed, failed: now.check.failed.clone(), ..row };
        if let Some(why) = self.no_answer(now) {
            return Row { reason: why, ..row };
        }
        if now.check.ok {
            let v = passing(now);
            return Row { call: v.call, reason: v.reason, failed: v.failed, ..row };
        }
        let what = fails(&now.check.failed);
        let no = |why: String| Row { reason: format!("{what} {why}"), ..row.clone() };
        let before = match played.get(i + 1) {
            Some(Ok(r)) => r,
            Some(Err(e)) => return no(format!("The commit before it gave no answer: {e}.")),
            None if shallow => return no("The commit before it is not in this shallow clone.".into()),
            None => return no("There is no commit before it to compare with.".into()),
        };
        if let Some(why) = self.no_answer(before) {
            return no(format!("The commit before it gave no answer: {why}"));
        }
        if !before.check.ok && !before.ended() {
            return no("The tests of the commit before it did not run to their end.".into());
        }
        if let Some(why) = self.excuse(i, now) {
            return no(why);
        }
        match self.compare(i, now, before) {
            Ok((call, reason, failed)) => Row { call, reason, failed, ..row },
            Err(why) => no(why),
        }
    }

    /// Whether a commit still has this test. One that was deleted is not repaired.
    fn still_there(&self, commit: &str, test: &str) -> bool {
        let title = title(test);
        // Python names the file without its ending when it cannot be loaded.
        let files = self.eyes.ask(&["ls-tree", "-r", "-z", "--name-only", commit]).unwrap_or_default();
        let is = |f: &str| f.rsplit('/').next().and_then(|n| n.split('.').next()) == Some(title);
        list(&files).any(is)
            || self.eyes.ask(&["cat-file", "-e", &format!("{commit}:{test}")]).is_ok()
            || self.eyes.ask(&["grep", "-q", "-I", "-F", "-e", title, commit, "--"]).is_ok()
            || self.in_specs(commit, test)
    }

    /// RSpec and Crystal join the names of the groups and the test, so that no file has the whole name.
    fn in_specs(&self, commit: &str, test: &str) -> bool {
        let word = test.split(' ').next_back().unwrap_or(test);
        let args = ["grep", "-l", "-z", "-I", "-F", "-e", word, commit, "--", "*_spec.rb", "*_spec.cr"];
        let files = self.eyes.ask(&args).unwrap_or_default();
        let test = joined(test);
        // Each is `<commit>:<file>`.
        list(&files).any(|f| self.eyes.ask(&["show", f]).is_ok_and(|t| specs(&t).contains(&test)))
    }

    /// Why a run says nothing at all.
    fn no_answer(&self, r: &Run) -> Option<String> {
        if r.check.timed_out {
            let minutes = self.game.router.config.read().unwrap().check_minutes;
            return Some(format!("The tests did not finish in {minutes} minutes."));
        }
        if r.check.missing {
            return Some("A program that the tests need is not installed.".into());
        }
        if r.check.closed {
            return Some(format!("No tests ran. {}", crate::cargo::CLOSED));
        }
        if let Some(u) = &r.check.unfetched {
            return Some(u.untested());
        }
        if no_tests(&r.check.text, r.counts.passed) {
            return Some("No tests ran.".into());
        }
        (!r.ended()).then(|| "The tests were cut off before they ended.".into())
    }

    /// What else than the code can be the reason for a failure.
    fn excuse(&self, i: usize, now: &Run) -> Option<String> {
        let (text, c, p) = (&now.check.text, &self.all[i].id, &self.all[i + 1].id);
        if let Some(name) = lacks(text)
            && !self.is_own(p, &name)
        {
            return Some(format!("{name}."));
        }
        if let Some(why) = outside(text)
            && self.free(now, &now.check.failed).is_empty()
        {
            return Some(format!("{why}."));
        }
        if let Some(why) = self.too_old(c, text) {
            return Some(why);
        }
        if let Some(file) = self.other_needs(p, Some(c)) {
            return Some(format!(
                "{file} changed in the same commit, and here that can fail for other reasons."
            ));
        }
        let file = self.left_out(text)?;
        Some(format!("They need `{file}`, which git ignores, so it has to be made first."))
    }

    /// Those of the tests whose own output says nothing about things that are not allowed here.
    fn free(&self, now: &Run, failed: &[String]) -> Vec<String> {
        let own = &now.counts.blocked.own;
        failed.iter().filter(|t| matches!(own.get(*t), Some(None))).cloned().collect()
    }

    /// Whether the module that was not found belongs to the project: then somebody lost it.
    fn is_own(&self, commit: &str, said: &str) -> bool {
        let name = said.split('`').nth(1).unwrap_or("");
        let top = name.split(['.', '/']).next().unwrap_or("");
        let is = |p: String| self.eyes.ask(&["cat-file", "-e", &format!("{commit}:{p}")]).is_ok();
        !top.is_empty()
            && [top.to_string(), format!("{top}.py"), format!("src/{top}"), format!("lib/{top}.rb")]
                .into_iter()
                .any(is)
    }

    /// The verdict for a commit whose tests fail, and the tests that it is about. An error says why nobody
    /// can tell.
    fn compare(&mut self, i: usize, now: &Run, before: &Run) -> Result<(Call, String, Vec<String>)> {
        let (id, old_id) = (self.all[i].id.clone(), self.all[i + 1].id.clone());
        let short = self.all[i + 1].short.clone();
        let point = self.eyes.point(&old_id, None, String::new(), true);
        let changes = Changes::read(self.eyes, &old_id, &id)
            .ok_or("git could not compare it with the commit before.")?;
        self.game.same_tests = changes.only_code;
        let line = self.game.line.clone();
        let failed: BTreeSet<&String> = now.check.failed.iter().collect();
        let known = !failed.is_empty() && failed.iter().all(|f| before.check.failed.contains(f));
        if known && !before.check.ok {
            // The same tests can fail in every commit only because of the sandbox.
            if let Some(why) = outside(&now.check.text).or(outside(&before.check.text)) {
                return Err(format!("{why}."));
            }
            let state = State::read(self.eyes, &point)?;
            let doubt = state.doubt.clone().filter(|d| !d.starts_with("the packages"));
            let state = State { doubt, ..state };
            let b = self.game.compare(&self.place, Path::new(""), &line, &point, &state, now, before)?;
            let b = self.game.with_limits(&line, now, before, b);
            let b = self.game.with_extras(&line, None, now, before, b);
            match b {
                Before::Some { old, new, .. } if new.is_empty() => {
                    let too = if old.len() == 1 { "It failed" } else { "They failed" };
                    let reason = format!("{} {too} at {short} too.", fails(&now.check.failed));
                    return Ok((Call::FailedBefore, reason, old));
                }
                Before::Unknown(why) => return Err(format!("Compared with {short}, {why}.")),
                _ => {}
            }
        }
        // It looks like a break. Both commits have to say the same again, each time in a new copy.
        self.game.ui.event(Event::Notice(format!(
            "{} seems to break something. Testing it again.",
            self.all[i].short
        )));
        let (state, dir) = self.copy(&old_id)?;
        let began = Instant::now();
        let old = self.game.in_copy(&self.place, &dir, &line)?;
        // A test that fails every other time gets through two rounds by chance once in 64 times, and through
        // three once in 256 times.
        let rounds = if began.elapsed().as_secs() < 20 { 3 } else { 2 };
        self.same_as_before(&old, before, &short)?;
        let b = self.game.compare(&self.place, &dir, &line, &point, &state, now, &old)?;
        let b = self.game.with_limits(&line, now, &old, b);
        let b = self.game.with_extras(&line, None, now, &old, b);
        let broken = self.broken(now, &old, b, &changes, &short, &dir)?;
        for round in 0..rounds {
            let (_, dir) = self.copy(&id)?;
            let again = self.game.in_copy(&self.place, &dir, &line)?;
            let same = broken.1.iter().all(|t| again.check.failed.contains(t));
            if again.check.ok || !again.ended() || !same {
                if again.ended() {
                    let passed = broken.1.into_iter().filter(|t| !again.check.failed.contains(t));
                    self.flaky.extend(passed);
                }
                return Err("But not every time, so they are flaky.".into());
            }
            if round > 0 {
                let (_, dir) = self.copy(&old_id)?;
                let old = self.game.in_copy(&self.place, &dir, &line)?;
                self.same_as_before(&old, before, &short)?;
            }
        }
        Ok((Call::NoGood, broken.0, broken.1))
    }

    /// Whether the commit before gave the same answer in another run. An error says why that counts for nothing.
    fn same_as_before(&mut self, old: &Run, before: &Run, short: &str) -> Result<()> {
        self.flaky.extend(old.counts.flaky.iter().cloned());
        let set = |r: &Run| r.check.failed.iter().cloned().collect::<BTreeSet<_>>();
        if old.check.ok == before.check.ok && set(old) == set(before) {
            return Ok(());
        }
        // What the sandbox does not allow can fail in another way each time.
        if let Some(why) = outside(&old.check.text).or(outside(&before.check.text)) {
            return Err(format!("{why}."));
        }
        self.flaky.extend(set(old).symmetric_difference(&set(before)).cloned());
        Err(format!("But the tests of {short} are flaky: they gave two answers."))
    }

    /// Takes back the blame for tests that turned out to be flaky only at a commit that was looked at later.
    fn take_back(&self, r: &mut Row) {
        let steady: Vec<String> = r.failed.iter().filter(|t| !self.flaky.contains(*t)).cloned().collect();
        if r.call != Call::NoGood || steady.len() == r.failed.len() {
            return;
        }
        if steady.is_empty() {
            r.call = Call::NoCall;
            r.reason = format!(
                "{} But at another of these commits that changed from one run to the next, so it says nothing.",
                fails(&r.failed)
            );
            return;
        }
        let rest = r.reason.split_once(" that ").map_or("passed before.", |x| x.1);
        r.reason = match steady.len() {
            1 => format!("1 test fails that {rest}"),
            n => format!("{n} tests fail that {rest}"),
        };
        r.failed = steady;
    }

    /// What this commit surely broke.
    fn broken(
        &self,
        now: &Run,
        old: &Run,
        b: Before,
        changes: &Changes,
        short: &str,
        dir: &Path,
    ) -> Result<(String, Vec<String>)> {
        let text = &now.check.text;
        let mut did = "passed";
        let new = match b {
            Before::Passed if !now.check.failed.is_empty() => now.check.failed.clone(),
            // Something that failed there can have kept others from running, and then they are older than this.
            Before::Some { new, .. } if !new.is_empty() => {
                let all = all_ran(now, old);
                let there = |t: &String| self.game.passed_there(&self.place, dir, std::slice::from_ref(t));
                let ran: Vec<String> = new.into_iter().filter(|t| all || there(t).unwrap_or(false)).collect();
                if ran.is_empty() {
                    return Err(format!("At {short} other tests failed, and these may not have run there."));
                }
                did = if all { "did not fail" } else { "passed" };
                ran
            }
            // Tests of the same name in other places, or more failures than names.
            Before::Worse(why) if why.contains("cannot be read or built") => {
                return Ok((format!("The code cannot be read or built. At {short}, the tests ran."), vec![]));
            }
            Before::Worse(why) if changes.only_code && why.starts_with("only ") && all_ran(now, old) => {
                return Ok((format!("{} At {short}, {why}.", fails(&now.check.failed)), vec![]));
            }
            Before::Worse(why) => return Err(format!("At {short}, {why}.")),
            Before::Limit { line, .. } => {
                return Ok((
                    format!("A limit for coverage is missed: {line}. At {short}, it was not."),
                    vec![],
                ));
            }
            Before::Extra { what, .. } => {
                return Ok((
                    format!("Something outside of the tests fails: {what}. At {short}, that was not so."),
                    vec![],
                ));
            }
            Before::Passed if broken_code(text) => {
                return Ok((
                    format!("The code cannot be read or built. At {short}, all tests passed."),
                    vec![],
                ));
            }
            Before::Passed if changes.only_code && says_fail(text) => {
                return Ok((format!("Tests fail. At {short}, all of them passed."), vec![]));
            }
            Before::Passed if says_fail(text) => {
                return Err(format!(
                    "They passed at {short}, but the tests changed too, and the output does not name what fails."
                ));
            }
            Before::Passed => return Err("The output does not say that a test failed.".into()),
            Before::Unknown(why) => return Err(format!("Compared with {short}, {why}.")),
            Before::Some { .. } | Before::OnlyHere => return Err("The two runs do not fit together.".into()),
        };
        let steady: Vec<String> = new.iter().filter(|t| !self.flaky.contains(*t)).cloned().collect();
        if steady.is_empty() {
            return Err("But not every time, so they are flaky.".into());
        }
        let allowed = match outside(text) {
            Some(_) => self.free(now, &steady),
            None => steady,
        };
        if allowed.is_empty() {
            return Err(format!("{}.", outside(text).unwrap_or(NOT_ALLOWED)));
        }
        // As many tests as before, so none of them is one that did not run there.
        let ran = tally(&old.counts).zip(tally(&now.counts)).is_some_and(|(o, n)| o.0 >= n.0 && o.1 <= n.1);
        let more_skipped = skipped(old) > skipped(now);
        let sure: Vec<String> = allowed
            .into_iter()
            .filter(|t| {
                let Some(files) = changes.left_alone(self.eyes, t) else { return false };
                let ask = || self.game.passed_there(&self.place, dir, std::slice::from_ref(t));
                !changes.setting && (ran || !more_skipped && !files.is_empty() && !changes.names(&files))
                    || ask().unwrap_or(false)
            })
            .collect();
        if sure.is_empty() {
            return Err(match new.len() {
                1 => "This commit added or changed that test or how the tests run, so nobody knows whether it ever passed here.".into(),
                _ => "This commit added or changed those tests or how they run, so nobody knows whether they ever passed here.".to_string(),
            });
        }
        let reason = match sure.len() {
            1 => format!("1 test fails that {did} at {short}."),
            n => format!("{n} tests fail that {did} at {short}."),
        };
        Ok((reason, sure))
    }

    /// The first file that asks for other packages at `b`, or in the user's folder.
    fn other_needs(&self, a: &str, b: Option<&str>) -> Option<String> {
        let mut args = vec!["diff", "--no-ext-diff", "--no-textconv", "--no-renames", "--name-only", "-z", a];
        args.extend(b);
        args.push("--");
        let names = self.eyes.ask(&args).ok()?;
        let show = |c: &str, p: &str| self.eyes.ask(&["show", &format!("{c}:{p}")]).ok();
        let differs = |p: &&str| {
            let new = match b {
                Some(b) => show(b, p),
                None => fs::read_to_string(self.eyes.root.join(p)).ok(),
            };
            let read = |t: Option<String>| t.map(|t| needs(p, &t, b.is_some()));
            read(show(a, p)) != read(new)
        };
        list(&names).filter(|p| is_need(p, b.is_some())).find(differs).map(String::from)
    }

    /// The project asks for a newer Node or Python than there is here.
    fn too_old(&self, commit: &str, text: &str) -> Option<String> {
        let show = |p: &str| self.eyes.ask(&["show", &format!("{commit}:{p}")]).unwrap_or_default();
        let first = self.game.line.split_whitespace().next().unwrap_or("");
        let python = first.contains("python") || self.game.line.contains("pytest");
        let (name, program, wants) = match python {
            true => {
                let t: toml::Value =
                    toml::from_str(&show("pyproject.toml")).unwrap_or(toml::Value::Boolean(false));
                let own = t.get("project").and_then(|p| p.get("requires-python")?.as_str().map(String::from));
                let old = || {
                    let all = show("setup.cfg") + "\n" + &show("setup.py");
                    all.lines().find(|l| l.contains("python_requires")).map(String::from)
                };
                ("Python", if first.contains("python") { first } else { "python3" }, own.or_else(old))
            }
            false => {
                let v: serde_json::Value = serde_json::from_str(&show("package.json")).ok()?;
                ("Node", "node", v["engines"]["node"].as_str().map(String::from))
            }
        };
        let program = move_paths(program, Path::new("."), &self.game.root);
        let o = Command::new(&program).arg("--version").current_dir(&self.game.root).output().ok()?;
        let here = version(&String::from_utf8_lossy(&o.stdout))?;
        let Some(least) = wants.as_deref().and_then(least) else {
            // New words in the language look like a mistake to an old Python.
            let odd = ["SyntaxError", "unsupported operand type(s) for |"].iter().any(|w| text.contains(w));
            return (python && odd).then(|| {
                format!(
                    "Python {}.{} cannot read the code. That can be a mistake, or it needs a newer Python.",
                    here.0, here.1
                )
            });
        };
        (here < least).then(|| {
            format!("The project needs {name} {}.{}, and here is {}.{}.", least.0, least.1, here.0, here.1)
        })
    }

    /// A file that the tests did not find and that git ignores, such as something that a build makes.
    fn left_out(&self, text: &str) -> Option<String> {
        const SIGNS: &[&str] = &[
            "Cannot find module",
            "No such file or directory",
            "ENOENT",
            "no such file",
            "Could not resolve",
            "Failed to resolve",
            "Failed to load",
            "cannot open file",
            "cannot load such file",
            "ERR_MODULE_NOT_FOUND",
        ];
        let root = format!("{}/", self.game.root.display());
        let lines = text.lines().filter(|l| SIGNS.iter().any(|s| l.contains(s)));
        let words = lines.flat_map(|l| l.split(|c: char| c.is_whitespace() || "'\"`(),;:".contains(c)));
        let mut seen = BTreeSet::new();
        for w in words {
            let mut w = w.replace(&root, "");
            while let Some(r) = w.strip_prefix("./").or_else(|| w.strip_prefix("../")) {
                w = r.into();
            }
            let path = w.contains(['/', '.']) && !w.starts_with(['/', '-']) && w.trim_matches('.').len() > 1;
            if !path || !seen.insert(w.clone()) || seen.len() > 30 {
                continue;
            }
            if self.eyes.ask(&["check-ignore", "-q", "--no-index", "--", &w]).is_ok() {
                return Some(w);
            }
        }
        None
    }
}

/// `Run` has no copy of its own because nobody else needs one.
fn copy_of(r: &Run) -> Run {
    let c = &r.check;
    let check = Check {
        ok: c.ok,
        timed_out: c.timed_out,
        missing: c.missing,
        closed: c.closed,
        unfetched: c.unfetched.clone(),
        killed: c.killed,
        text: c.text.clone(),
        hint: c.hint.clone(),
        failed: c.failed.clone(),
    };
    Run { check, counts: r.counts.clone() }
}

/// A guess of the time that is left, if it is worth a word.
fn left(seconds: f64) -> String {
    match seconds {
        ..20.0 => String::new(),
        ..90.0 => " About a minute left.".into(),
        ..5400.0 => format!(" About {:.0} min left.", seconds / 60.0),
        _ => format!(" About {:.1} hours left.", seconds / 3600.0),
    }
}

/// The first two numbers of `v22.20.0` or `Python 3.9.6`.
fn version(s: &str) -> Option<(u32, u32)> {
    static V: OnceLock<Regex> = OnceLock::new();
    let c = V.get_or_init(|| Regex::new(r"(\d+)(?:\.(\d+))?").expect("built-in pattern")).captures(s)?;
    Some((c[1].parse().ok()?, c.get(2).map_or(0, |m| m.as_str().parse().unwrap_or(0))))
}

/// The oldest version that fits: of `^18.18 || >=20`, that is 18.18.
fn least(wants: &str) -> Option<(u32, u32)> {
    let one = |part: &str| if part.trim_start().starts_with('<') { None } else { version(part) };
    wants.split("||").filter_map(|p| p.split(',').filter_map(one).max()).min()
}

/// Files that decide what is installed. With `all` also those whose tools get the packages by themselves.
fn is_need(path: &str, all: bool) -> bool {
    const MORE: &[&str] = &[
        "Cargo.toml",
        "Cargo.lock",
        "go.mod",
        "go.sum",
        "pom.xml",
        "build.gradle",
        "build.gradle.kts",
        "settings.gradle",
        "settings.gradle.kts",
        "gradle-wrapper.properties",
        "libs.versions.toml",
        "Package.swift",
        "Package.resolved",
        "rust-toolchain",
        "rust-toolchain.toml",
        ".nvmrc",
        ".node-version",
        ".python-version",
        ".ruby-version",
        ".tool-versions",
        "global.json",
        "Directory.Packages.props",
    ];
    let name = path.rsplit('/').next().unwrap_or(path);
    let listed = WANTS.contains(&name) || name.starts_with("requirements") && name.ends_with(".txt");
    let more = MORE.contains(&name) || DOTNET.iter().any(|e| name.ends_with(e));
    // Small projects that tests work on are not this one.
    !results::is_test(path) && (listed || all && more)
}

/// The part of such a file that says what is needed. A new version of the project itself is no change.
fn needs(path: &str, text: &str, all: bool) -> String {
    use serde_json::Value as Json;
    let name = path.rsplit('/').next().unwrap_or(path);
    let raw = || {
        let own = |l: &&str| {
            let l = l.trim_start();
            !l.is_empty()
                && !l.starts_with(['#', '/'])
                && !l.trim_start_matches(['_', '"']).starts_with("version")
        };
        text.lines().filter(own).collect::<Vec<_>>().join("\n")
    };
    match name {
        "package.json" => {
            let Ok(v) = serde_json::from_str::<Json>(text) else { return raw() };
            let mut keys = vec![
                "dependencies",
                "devDependencies",
                "peerDependencies",
                "optionalDependencies",
                "overrides",
                "resolutions",
                "workspaces",
                "pnpm",
                "packageManager",
            ];
            if all {
                keys.extend(["engines", "volta"]);
            }
            let is_empty = |v: &Json| v.is_null() || v.as_object().is_some_and(|o| o.is_empty());
            keys.iter().filter(|k| !is_empty(&v[**k])).map(|k| format!("{k}={}\n", v[*k])).collect()
        }
        "package-lock.json" => {
            let Ok(v) = serde_json::from_str::<Json>(text) else { return raw() };
            // Those outside of node_modules are parts of the project itself.
            let all = v["packages"].as_object().or(v["dependencies"].as_object());
            let all = all
                .into_iter()
                .flatten()
                .filter(|(k, _)| v["packages"].is_null() || k.contains("node_modules/"));
            all.map(|(k, p)| format!("{k} {} {}\n", p["version"], p["resolved"])).collect()
        }
        "pyproject.toml" => {
            let Ok(t) = toml::from_str::<toml::Table>(text) else { return raw() };
            let get = |path: &[&str]| {
                let mut v = t.get(path[0])?;
                for p in &path[1..] {
                    v = v.get(p)?;
                }
                Some(format!("{path:?}={v}\n"))
            };
            let mut all_keys: Vec<&[&str]> = vec![
                &["project", "dependencies"],
                &["project", "optional-dependencies"],
                &["dependency-groups"],
                &["build-system"],
                &["tool", "poetry", "dependencies"],
                &["tool", "poetry", "dev-dependencies"],
                &["tool", "poetry", "group"],
                &["tool", "uv"],
            ];
            if all {
                all_keys.push(&["project", "requires-python"]);
            }
            all_keys.into_iter().filter_map(get).collect()
        }
        "Cargo.lock" | "uv.lock" => {
            let Ok(t) = toml::from_str::<toml::Table>(text) else { return raw() };
            let list = t.get("package").and_then(|p| p.as_array()).cloned().unwrap_or_default();
            let outside = |p: &&toml::Value| match p.get("source") {
                Some(toml::Value::Table(s)) => {
                    !["editable", "virtual", "directory"].iter().any(|k| s.contains_key(*k))
                }
                s => s.is_some(),
            };
            let one = |p: &toml::Value| {
                format!("{:?} {:?} {:?}\n", p.get("name"), p.get("version"), p.get("source"))
            };
            list.iter().filter(outside).map(one).collect()
        }
        "Cargo.toml" => {
            let Ok(mut t) = toml::from_str::<toml::Table>(text) else { return raw() };
            if let Some(p) = t.get_mut("package").and_then(|p| p.as_table_mut()) {
                p.retain(|k, _| matches!(k, "edition" | "rust-version" | "build" | "links"));
            }
            if let Some(p) = t.get_mut("workspace").and_then(|w| w.get_mut("package")?.as_table_mut()) {
                p.remove("version");
            }
            t.to_string()
        }
        // Each shard has a version of its own there, unlike the project's, which is not further in.
        "shard.lock" => text.into(),
        "shard.yml" => {
            let mut asks = false;
            let mut own = |l: &&str| {
                if !l.starts_with([' ', '#']) && !l.trim().is_empty() {
                    asks = l.starts_with("dependencies:")
                        || l.starts_with("development_dependencies:")
                        || all && l.starts_with("crystal:");
                }
                asks && !l.trim().is_empty() && !l.trim_start().starts_with('#')
            };
            text.lines().filter(|l| own(l)).collect::<Vec<_>>().join("\n")
        }
        _ => raw(),
    }
}

/// Whether npm installed other versions than the lock file asks for. It notes what it installed.
fn stale(root: &Path) -> bool {
    let read = |p: &str| {
        let text = fs::read_to_string(root.join(p)).ok()?;
        serde_json::from_str::<serde_json::Value>(&text).ok()?["packages"].as_object().cloned()
    };
    let (Some(wants), Some(has)) = (read("package-lock.json"), read("node_modules/.package-lock.json"))
    else {
        return false;
    };
    // One that is not there at all can be for another system, and a test that needs it says so.
    has.iter().any(|(k, p)| wants.get(k).is_some_and(|w| w["version"] != p["version"]))
}

/// What one commit did to the tests.
struct Changes {
    commit: String,
    /// Changed lines of each file, by their number in the new one.
    lines: HashMap<String, Vec<usize>>,
    /// Code that holds no tests, and nothing else.
    only_code: bool,
    /// Files that tests compare with or read.
    data: bool,
    /// Which tests run, or how.
    setting: bool,
    /// What it wrote into each file.
    added: Vec<(String, String)>,
}

impl Changes {
    fn read(eyes: &Eyes, old: &str, new: &str) -> Option<Changes> {
        let how = ["diff", "--no-ext-diff", "--no-textconv", "--no-color", "--no-renames"];
        let names = eyes.ask(&[&how[..], &["--name-status", "-z", old, new, "--"]].concat()).ok()?;
        let parts: Vec<&str> = list(&names).collect();
        let mut c = Changes {
            commit: new.into(),
            lines: HashMap::new(),
            only_code: true,
            data: false,
            setting: false,
            added: vec![],
        };
        let show = |id: &str, p: &str| eyes.ask(&["show", &format!("{id}:{p}")]).ok();
        for [kind, p] in parts.as_chunks::<2>().0 {
            // Words for people change no test.
            if crate::tools::is_prose(Path::new(p)) && !results::is_test(p) {
                continue;
            }
            let how_to = |id: &str| show(id, p).map(|t| how_tests_run(p, &t));
            c.setting |= (is_setting(p) || p.ends_with("__init__.py")) && how_to(old) != how_to(new);
            c.data |= !is_code(p) && (p.ends_with(".snap") || in_tests(p));
            c.only_code &= is_code(p) && !results::is_test(p) && !in_tests(p) && !is_setting(p);
            if *kind == "D" {
                continue;
            }
            let diff =
                eyes.ask(&[&["--literal-pathspecs"], &how[..], &["-U0", old, new, "--", p]].concat()).ok()?;
            c.added.push((
                p.to_string(),
                diff.lines().filter(|l| l.starts_with('+')).collect::<Vec<_>>().join("\n"),
            ));
            c.lines.insert(p.to_string(), touched(&diff));
            if p.ends_with(".rs") {
                let holds = |id: &str| {
                    show(id, p).is_some_and(|t| t.contains("#[cfg(test)]") || t.contains("#[test]"))
                };
                c.only_code &= !holds(old) && !holds(new);
            }
        }
        Some(c)
    }

    /// The files with this test, if it was there before, word for word, and nothing changed that it compares
    /// with. Without a file, it is made up while the tests run.
    fn left_alone(&self, eyes: &Eyes, test: &str) -> Option<BTreeSet<String>> {
        let mut files = BTreeSet::new();
        // The tool names the file when it cannot be loaded.
        if is_code(test) {
            let there = eyes.ask(&["cat-file", "-e", &format!("{}:{test}", self.commit)]).is_ok();
            files.insert(test.to_string());
            return (there && !self.lines.contains_key(test)).then_some(files);
        }
        let title = title(test);
        if !self.only_code && (self.data || title.len() < 3) {
            return None;
        }
        // `test_a.py::two` and `a.test.ts > two` say where it is.
        let own = test.split([' ', ':']).next().filter(|f| is_code(f));
        let args = ["grep", "-n", "-I", "-z", "-F", "-e", title, &self.commit, "--"];
        let found = eyes.ask(&args).unwrap_or_default();
        // `<commit>:<file>`, its line and the text, each with a zero byte after it, and the text with a new line.
        for l in found.lines() {
            let mut parts = l.split('\0');
            let (Some(file), Some(at)) = (parts.next(), parts.next().and_then(|n| n.parse::<usize>().ok()))
            else {
                continue;
            };
            let file = file.split_once(':').map_or(file, |x| x.1);
            if !is_code(file) || own.is_some_and(|o| !file.ends_with(o)) {
                continue;
            }
            let tests = results::is_test(file) || in_tests(file) || file.ends_with(".rs");
            if tests {
                files.insert(file.to_string());
            }
            let Some(changed) = self.lines.get(file).filter(|_| tests) else { continue };
            let text = eyes.ask(&["show", &format!("{}:{file}", self.commit)]).ok()?;
            let (from, to) = block(&text, at);
            if changed.iter().any(|n| (from..=to).contains(n)) {
                return None;
            }
        }
        (self.only_code || !files.is_empty()).then_some(files)
    }

    /// Whether the commit wrote the name of one of these files into another one, such as a list of tests to run.
    fn names(&self, files: &BTreeSet<String>) -> bool {
        files.iter().any(|f| {
            let name = f.rsplit('/').next().unwrap_or(f);
            let stem = name.split('.').next().unwrap_or(name);
            self.added.iter().any(|(p, text)| p != f && text.contains(stem))
        })
    }
}

/// The part of a file with settings that can decide which tests run.
fn how_tests_run(path: &str, text: &str) -> String {
    let version = |l: &&str| !l.trim_start().trim_start_matches(['_', '"']).starts_with("version");
    match path.rsplit('/').next().unwrap_or(path) {
        "package.json" => {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(text) else { return text.into() };
            let keys =
                ["scripts", "type", "workspaces", "jest", "mocha", "ava", "tap", "c8", "nyc", "vitest"];
            keys.iter().map(|k| format!("{k}={}\n", v[*k])).collect()
        }
        _ => text.lines().filter(version).collect::<Vec<_>>().join("\n"),
    }
}

/// Whether a file belongs to the tests by its folder.
fn in_tests(path: &str) -> bool {
    let is = |d: &str| {
        matches!(
            d,
            "test"
                | "tests"
                | "spec"
                | "specs"
                | "fixtures"
                | "testdata"
                | "__tests__"
                | "__snapshots__"
                | "__fixtures__"
        )
    };
    path.split('/').rev().skip(1).any(is)
}

/// The lines of the new file that a diff without context touches. Where lines are gone, the ones around.
fn touched(diff: &str) -> Vec<usize> {
    static HEAD: OnceLock<Regex> = OnceLock::new();
    let head = HEAD.get_or_init(|| Regex::new(r"^@@ -\S+ \+(\d+)(?:,(\d+))? @@").expect("built-in pattern"));
    let mut out = vec![];
    for c in diff.lines().filter_map(|l| head.captures(l)) {
        let n = |i: usize| c.get(i).map_or(1, |m| m.as_str().parse::<usize>().unwrap_or(0));
        match n(2) {
            0 => out.extend([n(1), n(1) + 1]),
            k => out.extend(n(1)..n(1) + k),
        }
    }
    out
}

/// RSpec writes `Cart#total` where Crystal has `Cart #total`.
fn joined(name: &str) -> String {
    name.replace(" #", "#").replace(" .", ".").replace(" ::", "::")
}

/// The full names of the tests in a file of RSpec or Crystal, by how far in each line is.
fn specs(text: &str) -> Vec<String> {
    static LINE: OnceLock<Regex> = OnceLock::new();
    let line =
        r#"^( *)(?:RSpec\.)?(describe|context|it|specify|example)[ (]+(?:"([^"]*)"|'([^']*)'|([\w:]+))"#;
    let line = LINE.get_or_init(|| Regex::new(line).expect("built-in pattern"));
    let (mut groups, mut names) = (Vec::<(usize, &str)>::new(), vec![]);
    for c in text.lines().filter_map(|l| line.captures(l)) {
        let deep = c[1].len();
        let name = c.get(3).or(c.get(4)).or(c.get(5)).map_or("", |m| m.as_str());
        groups.retain(|g| g.0 < deep);
        groups.push((deep, name));
        if !matches!(&c[2], "describe" | "context") {
            names.push(joined(&groups.iter().map(|g| g.1).collect::<Vec<_>>().join(" ")));
        }
    }
    names
}

/// What the source calls this test: the last part of its name.
fn title(test: &str) -> &str {
    // `test_add (test_calc.T)` and `test_add[1-2]`.
    let t = match test.split_once(" (") {
        Some((a, b)) if b.ends_with(')') && !a.contains(' ') => a,
        _ => test,
    };
    let t = match t.find('[') {
        Some(at) if t.ends_with(']') && t.contains("::") => &t[..at],
        _ => t,
    };
    let t = [" › ", " > ", "::"].iter().fold(t, |n, s| n.rsplit(s).next().unwrap_or(n));
    // `TestParse/empty_input`: Go changes the last part.
    let t = if t.starts_with("Test") && !t.contains(' ') { t.split('/').next().unwrap_or(t) } else { t };
    let t = if t.contains(' ') { t } else { t.rsplit(['.', '#']).next().unwrap_or(t) };
    t.trim_end_matches("()").trim()
}

/// The lines of the test whose title stands in line `at`: until the next one that is not further in.
fn block(text: &str, at: usize) -> (usize, usize) {
    let lines: Vec<&str> = text.lines().collect();
    let deep = |l: &str| l.len() - l.trim_start().len();
    let mut from = at.clamp(1, lines.len().max(1));
    // `test(` can stand alone on the line before.
    while from > 1 && lines[from - 2].trim_end().ends_with('(') {
        from -= 1;
    }
    let edge = lines.get(from - 1).map_or(0, |l| deep(l));
    let rest = lines.iter().enumerate().skip(at.max(from));
    let to = rest
        .filter(|(_, l)| !l.trim().is_empty())
        .find(|(_, l)| deep(l) <= edge)
        .map_or(lines.len(), |(i, _)| i + 1);
    // What stands right above belongs to it, such as `#[case(1)]` or `@parametrize`.
    while from > 1 && lines[from - 2].trim_start().starts_with(['#', '@']) {
        from -= 1;
    }
    (from, to)
}

#[cfg(test)]
mod tests {
    #[test]
    fn guesses_the_time_left() {
        let said = [3.0, 40.0, 100.0, 1200.0, 7200.0].map(super::left);
        let min =
            [" About a minute left.", " About 2 min left.", " About 20 min left.", " About 2.0 hours left."];
        assert_eq!(said[0], "");
        assert_eq!(said[1..], min);
    }
}
