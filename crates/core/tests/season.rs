//! `touchdown ref --last`: a verdict for each commit, and none that is wrong.

mod common;
use common::*;
use std::fs;
use std::path::Path;
use std::process::Command;
use touchdown_core::referee::Call::{self, *};
use touchdown_core::referee::season::{Record, season};
use touchdown_core::{Event, Options};
use touchdown_models::Cancel;

const GOOD: &str = "def add(a, b):\n    return a + b\n\n\ndef sub(a, b):\n    return a - b\n";
const TESTS: &str = "import unittest\nimport calc\n\n\nclass T(unittest.TestCase):\n    def test_add(self):\n        self.assertEqual(calc.add(1, 2), 3)\n\n    def test_sub(self):\n        self.assertEqual(calc.sub(3, 2), 1)\n";

fn put(b: &Bed, name: &str, text: &str) {
    let p = b.project.join(name);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, text).unwrap();
}

fn commit(b: &Bed, message: &str, files: &[(&str, &str)]) {
    files.iter().for_each(|(name, text)| put(b, name, text));
    git(&b.project, &["add", "-A"]);
    git(&b.project, &["commit", "--allow-empty", "-qm", message]);
}

fn calc() -> Bed {
    let b = Bed::script(&[("calc.py", GOOD), ("test_calc.py", TESTS)], vec![]);
    git(&b.project, &["add", "-A"]);
    git(&b.project, &["commit", "--allow-empty", "-qm", "first"]);
    b
}

fn bad() -> String {
    GOOD.replace("a + b", "a * b")
}

fn record_with(b: &Bed, last: usize, f: impl FnOnce(&mut Options)) -> Record {
    let mut o = Options::new(&b.project);
    f(&mut o);
    let r = season(b.router.clone(), b.ui.clone(), Cancel::default(), &o, last).unwrap();
    assert!(b.fake.chats().is_empty(), "no model is asked");
    r
}

fn record(b: &Bed, last: usize) -> Record {
    record_with(b, last, |_| {})
}

fn calls(r: &Record) -> Vec<Call> {
    assert!(r.why.is_none(), "{r:?}");
    r.rows.iter().map(|r| r.call).collect()
}

/// Everything that git knows about the project, and its files.
fn state(b: &Bed) -> Vec<String> {
    let ask = |args: &[&str]| {
        let o = Command::new("git").args(args).current_dir(&b.project).output().unwrap();
        String::from_utf8(o.stdout).unwrap()
    };
    let index = fs::read(b.project.join(".git/index")).unwrap();
    vec![
        ask(&["status", "--porcelain=v2", "--branch", "--ignored"]),
        ask(&["for-each-ref"]),
        ask(&["stash", "list"]),
        ask(&["worktree", "list"]),
        ask(&["count-objects", "-v"]),
        fs::read_to_string(b.project.join("calc.py")).unwrap(),
        format!("{index:?}"),
    ]
}

#[test]
fn finds_the_break_and_its_repair_and_changes_nothing() {
    needs!("python3");
    let b = calc();
    commit(&b, "Faster adding", &[("calc.py", &bad())]);
    commit(&b, "Words", &[("README.md", "hello")]);
    commit(&b, "Repair it", &[("calc.py", GOOD)]);
    put(&b, "stashed.txt", "x");
    git(&b.project, &["stash", "-q", "-u"]);
    // Open work counts for nothing.
    put(&b, "calc.py", "broken(");
    put(&b, "new.py", "x");
    git(&b.project, &["add", "new.py"]);
    let before = state(&b);
    let r = record(&b, 20);
    assert_eq!(calls(&r), [Touchdown, NoGood, FailedBefore, Touchdown], "{r:?}");
    assert_eq!(state(&b), before);
    let broke = &r.rows[1];
    assert_eq!((broke.subject.as_str(), broke.failed.len()), ("Faster adding", 1));
    assert!(broke.failed[0].contains("test_add"), "{r:?}");
    assert_eq!(broke.repaired, Some((r.rows[3].commit.clone(), 2)));
    assert_eq!((r.streak(), r.call(), r.call().code()), (1, NoGood, 2));
    // Only the last ones, and the one before them still tells old failures from new ones.
    let r = record(&b, 2);
    assert_eq!(calls(&r), [FailedBefore, Touchdown], "{r:?}");
    assert_eq!(r.call(), FailedBefore);
    assert_eq!(calls(&record(&b, 1)), [Touchdown]);
}

#[test]
fn the_first_commit_has_nothing_to_compare_with() {
    let b = Bed::script(&[("calc.py", &bad()), ("test_calc.py", TESTS)], vec![]);
    git(&b.project, &["add", "-A"]);
    git(&b.project, &["commit", "--allow-empty", "-qm", "first"]);
    let r = record(&b, 5);
    assert_eq!(r.rows.last().unwrap().call, NoCall, "{r:?}");
    assert_eq!(r.call().code(), 4);
}

#[test]
fn a_merge_is_one_commit_and_counts_all_that_it_brought() {
    needs!("python3");
    let b = calc();
    git(&b.project, &["checkout", "-qb", "side"]);
    commit(&b, "Break on the side", &[("calc.py", &bad())]);
    commit(&b, "More on the side", &[("other.py", "x = 1\n")]);
    git(&b.project, &["checkout", "-q", "-"]);
    commit(&b, "Words", &[("README.md", "hello")]);
    let message = "Merge pull request #7 from somebody/side\n\nAdd by @somebody";
    git(&b.project, &["merge", "-q", "--no-ff", "-m", message, "side"]);
    let r = record(&b, 2);
    assert_eq!(calls(&r), [Touchdown, NoGood], "{r:?}");
    assert!(r.rows[1].merge && !r.rows[0].merge);
    assert_eq!(r.rows[1].subject, "Merge #7: Add");
    assert!(!r.rows.iter().any(|r| r.subject.contains("side")), "{r:?}");
}

#[test]
fn nobody_is_named() {
    let b = calc();
    commit(&b, "Change a\n\nCo-Authored-By: Zaphod <zaphod@example.com>", &[("calc.py", &bad())]);
    commit(&b, "Merge branch 'zaphod/fix' of https://example.com/zaphod/x", &[("a.md", "1")]);
    commit(&b, "Merge remote-tracking branch 'zaphod/main'", &[("a.md", "2")]);
    commit(&b, "Speed up (thanks to @zaphod)", &[("a.md", "3")]);
    commit(&b, "Move from @types/node", &[("a.md", "4")]);
    git(
        &b.project,
        &["commit", "--amend", "--no-edit", "-q", "--author", "Zaphod Beeblebrox <z@example.com>"],
    );
    let r = record(&b, 5);
    let text = format!("{r:?}").replace(&b.project.display().to_string(), "").to_lowercase();
    assert!(!text.contains("zaphod") && !text.contains("beeblebrox"), "{text}");
    let s: Vec<&str> = r.rows.iter().map(|r| r.subject.as_str()).collect();
    let good = [
        "Change a",
        "Merge branch 'fix'",
        "Merge remote-tracking branch 'main'",
        "Speed up",
        "Move from @types/node",
    ];
    assert_eq!(s, good);
}

#[test]
fn a_new_test_that_fails_is_no_break() {
    needs!("python3");
    let b = calc();
    let more = format!("{TESTS}\n    def test_more(self):\n        self.assertEqual(calc.add(2, 2), 5)\n");
    commit(&b, "A test", &[("test_calc.py", &more)]);
    let changed = TESTS.replace("calc.add(1, 2), 3", "calc.add(1, 2), 4");
    commit(&b, "Take it back", &[("test_calc.py", TESTS)]);
    commit(&b, "Another answer", &[("test_calc.py", &changed)]);
    // A break stays one, also if tests that it does not break are new.
    commit(&b, "Back", &[("test_calc.py", TESTS)]);
    let fine = more
        .replace(", 5)", ", 4)")
        .replace("test_more", "test_again")
        .replace("add(2, 2), 4", "sub(6, 2), 4");
    commit(&b, "Break it", &[("test_calc.py", &fine), ("calc.py", &bad())]);
    let r = record(&b, 5);
    assert_eq!(calls(&r), [NoCall, Touchdown, NoCall, Touchdown, NoGood], "{r:?}");
    assert!(r.rows[0].reason.contains("added or changed that test"), "{r:?}");
}

#[test]
fn code_that_cannot_be_read_is_a_break() {
    needs!("python3");
    let b = calc();
    commit(&b, "Oops", &[("calc.py", "def add(a, b:\n")]);
    let r = record_with(&b, 1, |_| {});
    // Python 3.9 cannot say whether a newer one could read it. With a stated version it can.
    assert_ne!(calls(&r), [Touchdown], "{r:?}");
    let b = calc();
    commit(&b, "Say it", &[("pyproject.toml", "[project]\nname = \"x\"\nrequires-python = \">=3.6\"\n")]);
    commit(&b, "Oops", &[("calc.py", "def add(a, b:\n")]);
    let r = record(&b, 2);
    assert_eq!(calls(&r), [Touchdown, NoGood], "{r:?}");
}

#[test]
fn other_packages_or_a_newer_program_are_no_call() {
    needs!("python3");
    let b = calc();
    commit(&b, "Needs", &[("requirements.txt", "six==1.0\n")]);
    commit(&b, "Other needs", &[("requirements.txt", "six==2.0\n"), ("calc.py", &bad())]);
    let r = record(&b, 3);
    assert_eq!(calls(&r), [NoCall, NoCall, NoCall], "{r:?}");
    assert!(
        r.rows[1].reason.contains("other packages") && r.rows[1].reason.contains("requirements.txt"),
        "{r:?}"
    );
    let b = calc();
    commit(&b, "New", &[("pyproject.toml", "[project]\nname = \"x\"\nrequires-python = \">=3.99\"\n")]);
    commit(&b, "Break", &[("calc.py", &bad())]);
    let r = record(&b, 1);
    assert_eq!(calls(&r), [NoCall], "{r:?}");
    assert!(r.rows[0].reason.contains("needs Python 3.99"), "{r:?}");
}

/// A release changes the version in these files, and nothing that is installed.
#[test]
fn a_new_version_of_the_project_is_no_other_package() {
    needs!("python3");
    let b = calc();
    let of = |v: &str| {
        format!(
            "[project]\nname = \"x\"\nversion = \"{v}\"\nrequires-python = \">=3.6\"\ndependencies = []\n"
        )
    };
    commit(&b, "1.0", &[("pyproject.toml", &of("1.0"))]);
    commit(&b, "1.1", &[("pyproject.toml", &of("1.1")), ("calc.py", &bad())]);
    let r = record(&b, 2);
    assert_eq!(calls(&r), [Touchdown, NoGood], "{r:?}");
}

#[test]
fn flaky_tests_are_no_call() {
    let b = calc();
    let flaky = TESTS
        .replace("import calc\n", "import calc\nimport time\n")
        .replace("self.assertEqual(calc.sub(3, 2), 1)", "self.assertEqual(time.time_ns() // 1000 % 2, 0)");
    commit(&b, "Flaky from here", &[("test_calc.py", &flaky)]);
    for i in 0..6 {
        commit(&b, "Words", &[("calc.py", &format!("{GOOD}# {i}\n"))]);
    }
    let r = record(&b, 6);
    // Either verdict of one run would be a coin toss, but none of these commits broke or repaired anything.
    assert_eq!(r.count(NoGood), 0, "{r:?}");
}

#[test]
fn what_the_sandbox_forbids_is_not_called_flaky() {
    needs!("python3");
    // The name of what fails is another one each time, and another test fails only because of it.
    let odd = "import unittest\nimport uuid\n\n\nclass T(unittest.TestCase):\n    def test_plain(self):\n        self.assertEqual(1, 2)\n\n\ndef no(self):\n    raise PermissionError(1, 'Operation not permitted', '.env')\n\n\nsetattr(T, 'test_' + uuid.uuid4().hex, no)\n";
    let b = Bed::script(&[("calc.py", GOOD), ("test_calc.py", odd)], vec![]);
    git(&b.project, &["add", "-A"]);
    git(&b.project, &["commit", "--allow-empty", "-qm", "first"]);
    commit(&b, "Words", &[("calc.py", &format!("{GOOD}# 1\n"))]);
    let r = record(&b, 1);
    assert_eq!(calls(&r), [NoCall], "{r:?}");
    assert!(!r.rows[0].reason.contains("flaky") && r.rows[0].reason.contains("sandbox"), "{r:?}");
}

#[test]
fn no_tests_at_all_and_other_commands() {
    needs!("python3");
    let b = Bed::script(&[("a.txt", "1")], vec![]);
    git(&b.project, &["add", "-A"]);
    git(&b.project, &["commit", "--allow-empty", "-qm", "first"]);
    let r = record(&b, 5);
    assert!(r.why.as_deref().unwrap().contains("no tests here") && r.call() == NoCall, "{r:?}");
    // Before the tests came, there were none.
    commit(&b, "Tests", &[("calc.py", GOOD), ("test_calc.py", TESTS)]);
    let r = record(&b, 2);
    assert_eq!(calls(&r), [NoCall, Touchdown], "{r:?}");
}

#[test]
fn a_shallow_clone_works() {
    needs!("python3");
    let b = calc();
    commit(&b, "Break", &[("calc.py", &bad())]);
    commit(&b, "More", &[("a.md", "1")]);
    let to = b.dir.join("shallow");
    let from = format!("file://{}", b.project.display());
    git(&b.dir, &["clone", "-q", "--depth", "2", &from, to.to_str().unwrap()]);
    let r = record_with(&b, 20, |o| o.dir = to.clone());
    assert!(r.shallow);
    assert_eq!(calls(&r), [NoCall, FailedBefore], "{r:?}");
    assert!(r.rows[0].reason.contains("shallow"), "{r:?}");
}

/// Two commits with the same files need one run. The check writes down each of its runs in a place outside.
#[test]
fn nothing_runs_twice_without_need() {
    needs!("python3");
    let b = calc();
    commit(&b, "Other", &[("calc.py", &format!("{GOOD}#\n"))]);
    commit(&b, "Back", &[("calc.py", GOOD)]);
    commit(&b, "Empty", &[]);
    let r = record(&b, 4);
    assert_eq!(calls(&r), [Touchdown; 4], "{r:?}");
    let events = b.ui.events.lock().unwrap();
    let said: Vec<&String> =
        events.iter().filter_map(|e| if let Event::Notice(n) = e { Some(n) } else { None }).collect();
    let runs = said.iter().filter(|n| n.starts_with("Commit ")).count();
    assert_eq!(runs, 2, "{said:?}");
    assert!(!said.iter().any(|n| n.contains("left.")), "these take a moment: {said:?}");
}

#[test]
fn a_stopped_record_leaves_nothing() {
    let b = calc();
    let cancel = Cancel::default();
    let other = cancel.clone();
    put(&b, "slow.sh", "sleep 60\n");
    commit(&b, "Slow", &[]);
    let t = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(2));
        other.stop();
    });
    let mut o = Options::new(&b.project);
    o.check = Some("sh slow.sh".into());
    let began = std::time::Instant::now();
    let r = season(b.router.clone(), b.ui.clone(), cancel, &o, 3).unwrap();
    t.join().unwrap();
    assert!(r.stopped && r.rows.is_empty() && r.call().code() == 130, "{r:?}");
    assert!(began.elapsed().as_secs() < 30);
    assert!(Path::new(&b.project).join("calc.py").exists());
}

/// What the tests of a file say while it cannot be loaded is nothing. A break behind that belongs to the commit
/// that made it, and not to the one that shows it.
#[test]
fn a_break_that_was_hidden_is_not_blamed_on_the_wrong_commit() {
    needs!("python3");
    let b = calc();
    let half = |code: &str| format!("{code}\nx = (\n");
    commit(&b, "Say it", &[("pyproject.toml", "[project]\nname = \"x\"\nrequires-python = \">=3.6\"\n")]);
    commit(&b, "Does not load", &[("calc.py", &half(GOOD))]);
    commit(&b, "Break it, unseen", &[("calc.py", &half(&bad()))]);
    commit(&b, "Loads again", &[("calc.py", &bad())]);
    commit(&b, "Repair", &[("calc.py", GOOD)]);
    let r = record(&b, 5);
    assert_eq!((r.rows[0].call, r.rows[1].call), (Touchdown, NoGood), "{r:?}");
    assert_ne!(r.rows[2].call, Touchdown, "{r:?}");
    assert_eq!((r.rows[3].call, r.rows[4].call), (NoCall, Touchdown), "{r:?}");
    // It loads two commits later, but only the third one passes.
    assert_eq!(r.rows[1].repaired, Some((r.rows[4].commit.clone(), 3)), "{r:?}");
}

/// A setup that fails hides its tests, and there can be just as many failures after it.
#[test]
fn a_setup_that_failed_hides_its_tests() {
    needs!("python3");
    let b = calc();
    let tests = "import unittest\nimport calc\n\n\nclass T(unittest.TestCase):\n    @classmethod\n    def setUpClass(cls):\n        calc.start()\n\n    def test_add(self):\n        self.assertEqual(calc.add(1, 2), 3)\n";
    let code =
        |add: &str, start: &str| format!("def add(a, b):\n    return {add}\n\n\ndef start():\n    {start}\n");
    commit(&b, "Start", &[("test_calc.py", tests), ("calc.py", &code("a + b", "pass"))]);
    commit(&b, "Cannot start, and a break", &[("calc.py", &code("a * b", "raise OSError(5)"))]);
    commit(&b, "Starts again", &[("calc.py", &code("a * b", "pass"))]);
    let r = record(&b, 2);
    assert_eq!(calls(&r), [NoGood, NoCall], "{r:?}");
}

/// A test that is only run since this commit can have failed for years.
#[test]
fn a_test_that_did_not_run_before_is_no_break() {
    needs!("python3");
    let b = calc();
    let old = "import unittest\n\n\nclass Old(unittest.TestCase):\n    def test_old_thing(self):\n        self.assertEqual(1, 2)\n";
    let run = |more: &str| format!("import unittest\nfrom test_calc import *\n{more}\nunittest.main()\n");
    commit(&b, "Not in the list", &[("tests/old_ones.py", old), ("run_all.py", &run(""))]);
    let list = "import sys; sys.path.insert(0, 'tests')\nfrom old_ones import *";
    commit(&b, "In the list", &[("run_all.py", &run(list))]);
    let r = record_with(&b, 2, |o| o.check = Some("python3 run_all.py".into()));
    assert_eq!(calls(&r), [Touchdown, NoCall], "{r:?}");
}

#[test]
fn a_deleted_test_is_no_repair() {
    needs!("python3");
    let b = calc();
    commit(&b, "Break", &[("calc.py", &bad())]);
    let less = TESTS.replace("    def test_add(self):\n        self.assertEqual(calc.add(1, 2), 3)\n\n", "");
    commit(&b, "Delete the test", &[("test_calc.py", &less)]);
    let r = record(&b, 2);
    assert_eq!(calls(&r), [NoGood, Touchdown], "{r:?}");
    assert_eq!(r.rows[0].repaired, None, "{r:?}");
}

/// They fail in every commit, but only here. Nobody may read that as a project with broken tests.
#[test]
fn what_the_sandbox_stops_is_no_old_failure() {
    needs!("python3");
    let b = calc();
    let more = "\n    def test_one(self):\n        raise PermissionError(1, 'Operation not permitted')\n\n    def test_two(self):\n        self.assertEqual(calc.add(1, 1), 3)\n";
    commit(&b, "Two more", &[("test_calc.py", &format!("{TESTS}{more}"))]);
    commit(&b, "Words", &[("calc.py", &format!("{GOOD}#\n"))]);
    let r = record(&b, 1);
    assert_eq!(calls(&r), [NoCall], "{r:?}");
    assert!(r.rows[0].reason.contains("sandbox or this computer does not allow"), "{r:?}");
}

#[test]
fn a_commit_whose_packages_cannot_be_downloaded_broke_nothing() {
    if !touchdown_core::sandbox::available() {
        return;
    }
    let plain = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[workspace]\n";
    let far = "[dependencies]\nmade-up = { version = \"1\", registry = \"far\" }\n";
    let list = "[registries.far]\nindex = \"sparse+http://made-up.invalid/\"\n";
    let b = Bed::script(&[], vec![]);
    commit(
        &b,
        "first",
        &[
            ("Cargo.toml", plain),
            (".cargo/config.toml", list),
            (".gitignore", "target\nCargo.lock\n"),
            ("src/lib.rs", "#[test]\nfn adds() {}\n"),
        ],
    );
    commit(&b, "needs it", &[("Cargo.toml", &format!("{plain}{far}"))]);
    commit(&b, "needs it no more", &[("Cargo.toml", plain)]);
    let r = record_with(&b, 3, |o| o.check = Some("cargo test -q".into()));
    assert_eq!(calls(&r), [Touchdown, NoCall, Touchdown], "{r:?}");
    assert!(r.rows[1].reason.contains("Cargo could not get packages such as `made-up`"), "{r:?}");
    // The same when another part ran before it.
    let r = record_with(&b, 3, |o| o.check = Some("echo 3 passed in 0.1s && cargo test -q".into()));
    assert_eq!(calls(&r), [Touchdown, NoCall, Touchdown], "{r:?}");
    assert!(r.rows[1].reason.starts_with("The first part passes"), "{r:?}");
}

#[test]
fn a_commit_that_breaks_crystal_code_is_named() {
    let run = "grep -q broken src/cart.cr && { printf 'In src/cart.cr:1:1\\n\\nError: undefined method\\n'; exit 1; }\ngrep -q bad src/cart.cr && { printf '\\n2 examples, 1 failures, 0 errors, 0 pending\\n\\nFailed examples:\\n\\ncrystal spec spec/cart_spec.cr:4 # Cart %s adds them up\\n' '#total'; exit 1; }\nprintf '\\n2 examples, 0 failures, 0 errors, 0 pending\\n'\n";
    let spec =
        "describe Cart do\n  describe \"#total\" do\n    it \"adds them up\" do\n    end\n  end\nend\n";
    let yml = |version: &str| {
        format!(
            "name: cart\nversion: {version}\n\ndependencies:\n  tax:\n    github: a/tax\n    version: 1.0.{version}\n"
        )
    };
    let b = Bed::script(&[("run.sh", run), ("src/cart.cr", "good"), ("spec/cart_spec.cr", spec)], vec![]);
    commit(&b, "first", &[("shard.yml", &yml("1"))]);
    commit(&b, "Faster", &[("src/cart.cr", "bad")]);
    commit(&b, "Repair it", &[("src/cart.cr", "good")]);
    commit(&b, "Tidy", &[("src/cart.cr", "broken")]);
    commit(&b, "Repair that", &[("src/cart.cr", "good")]);
    let r = record_with(&b, 5, |o| o.check = Some("sh run.sh".into()));
    assert_eq!(calls(&r), [Touchdown, NoGood, Touchdown, NoGood, Touchdown], "{r:?}");
    assert_eq!(r.rows[1].failed, ["Cart #total adds them up"]);
    assert_eq!(r.rows[1].repaired, Some((r.rows[2].commit.clone(), 1)));
    // Another version of a shard can be the reason too.
    commit(&b, "Newer tax", &[("src/cart.cr", "bad"), ("shard.yml", &yml("2"))]);
    let r = record_with(&b, 1, |o| o.check = Some("sh run.sh".into()));
    assert!(calls(&r) == [NoCall] && r.rows[0].reason.contains("shard.yml"), "{r:?}");
}

#[test]
fn a_crystal_spec_that_is_gone_is_no_repair() {
    let run = "grep -q adds spec/cart_spec.cr && { printf '\\n1 examples, 1 failures, 0 errors, 0 pending\\n\\nFailed examples:\\n\\ncrystal spec spec/cart_spec.cr:3 # Cart %s adds up\\n' '#total'; exit 1; }\nprintf '\\n1 examples, 0 failures, 0 errors, 0 pending\\n'\n";
    let good = "printf '\\n1 examples, 0 failures, 0 errors, 0 pending\\n'\n";
    let spec = |name: &str| {
        format!("describe Cart do\n  describe \"#total\" do\n    {name} do\n    end\n  end\nend\n")
    };
    let run = format!("if grep -q bad src/cart.cr; then\n{run}fi\n{good}");
    let first = [("run.sh", &*run), ("src/cart.cr", "good"), ("spec/cart_spec.cr", &spec("it \"adds up\""))];
    let b = Bed::script(&first, vec![]);
    commit(&b, "first", &[]);
    commit(&b, "Faster", &[("src/cart.cr", "bad")]);
    // The same last words in another group are another test.
    let other = spec("it \"sums up\"") + "it \"adds up\" do\nend\n";
    commit(&b, "Another one", &[("src/cart.cr", "good"), ("spec/cart_spec.cr", &other)]);
    let r = record_with(&b, 3, |o| o.check = Some("sh run.sh".into()));
    assert_eq!(calls(&r), [Touchdown, NoGood, Touchdown], "{r:?}");
    assert_eq!(r.rows[1].repaired, None, "{r:?}");
}

/// The script must not hold a whole name, because the search looks in every file.
#[test]
fn an_rspec_test_that_passes_again_is_a_repair_and_one_that_is_gone_is_not() {
    let run = r#"grep -q bad lib/cart.rb || { printf '\n2 examples, 0 failures\n'; exit 0; }
printf '\n2 examples, 2 failures\n\nFailed examples:\n\nrspec ./spec/cart_spec.rb:3 # Cart%s adds up\nrspec ./spec/cart_spec.rb:7 # Cart when %s is zero\n' '#total' empty
exit 1
"#;
    let spec = |name: &str| {
        format!(
            "RSpec.describe Cart do\n  describe '#total' do\n    {name} do\n    end\n  end\n  context \"when empty\" do\n    it('is zero') do\n    end\n  end\nend\n"
        )
    };
    let (there, skipped) = (spec("it 'adds up'"), spec("xit 'adds up'"));
    let first = [("run.sh", run), ("lib/cart.rb", "good"), ("spec/cart_spec.rb", &*there)];
    let b = Bed::script(&first, vec![]);
    commit(&b, "first", &[]);
    commit(&b, "Faster", &[("lib/cart.rb", "bad")]);
    commit(&b, "Repair it", &[("lib/cart.rb", "good")]);
    commit(&b, "Tidy", &[("lib/cart.rb", "bad")]);
    commit(&b, "Skip it", &[("lib/cart.rb", "good"), ("spec/cart_spec.rb", &skipped)]);
    let r = record_with(&b, 5, |o| o.check = Some("sh run.sh".into()));
    assert_eq!(calls(&r), [Touchdown, NoGood, Touchdown, NoGood, Touchdown], "{r:?}");
    assert_eq!(r.rows[1].failed, ["Cart#total adds up", "Cart when empty is zero"]);
    assert_eq!(r.rows[1].repaired, Some((r.rows[2].commit.clone(), 1)));
    assert_eq!(r.rows[3].repaired, None, "{r:?}");
}
