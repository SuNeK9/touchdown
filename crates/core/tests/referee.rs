//! `touchdown ref`: every verdict, and that the user's project stays as it is.

mod common;
use common::*;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::atomic::Ordering;
use touchdown_brain::Brain;
use touchdown_core::referee::{Call, Verdict, call};
use touchdown_core::{Event, Options};
use touchdown_models::Cancel;

/// Stands in for pytest. `tests` has a line for each test: its name and `ok`, `bad`, or a word that is
/// looked up in `code.txt`.
const PYTEST: &str = r#"import sys
want = [a.split("::")[1] for a in sys.argv if "::" in a]
tests = dict(l.split() for l in open("tests").read().splitlines())
code = open("code.txt").read().split()
if any(w not in tests for w in want):
    print("ERROR: not found"); sys.exit(4)
bad = [t for t in want or tests if tests[t] == "bad" or tests[t] != "ok" and tests[t] not in code]
for b in bad:
    print(f"FAILED test_a.py::{b} - broken")
good = len(want or tests) - len(bad)
print((f"{len(bad)} failed" if bad else "") + (", " if bad and good else "") + (f"{good} passed" if good else "") + " in 0.01s")
sys.exit(1 if bad else 0)
"#;

const PY: &str = "python3 -m pytest -q";

fn bed(files: &[(&str, &str)]) -> Bed {
    let b = Bed::script(files, vec![]);
    git(&b.project, &["add", "-A"]);
    // Git keeps no parts of a second, so what comes in the same second could be from before or after.
    commit_at(&b, "first", -10);
    b
}

fn pytest(tests: &str, code: &str) -> Bed {
    bed(&[("pytest.py", PYTEST), ("tests", tests), ("code.txt", code)])
}

fn put(b: &Bed, name: &str, text: &str) {
    let p = b.project.join(name);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, text).unwrap();
}

fn judge_with(b: &Bed, f: impl FnOnce(&mut Options)) -> Verdict {
    let mut o = Options::new(&b.project);
    f(&mut o);
    let v = call(b.router.clone(), b.ui.clone(), Cancel::default(), &o, None).unwrap();
    assert!(b.fake.chats().is_empty(), "no model is asked");
    v
}

fn judge(b: &Bed, check: &str) -> Verdict {
    judge_with(b, |o| o.check = Some(check.into()))
}

fn assert_same(now: BTreeMap<String, Vec<u8>>, before: BTreeMap<String, Vec<u8>>) {
    let all: std::collections::BTreeSet<&String> = now.keys().chain(before.keys()).collect();
    let other: Vec<_> = all.into_iter().filter(|k| now.get(*k) != before.get(*k)).collect();
    assert!(other.is_empty(), "changed: {other:?}");
}

/// Every file of the project with its content, `.git` included.
fn everything(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut all = BTreeMap::new();
    let mut open = vec![dir.to_path_buf()];
    while let Some(d) = open.pop() {
        for e in fs::read_dir(d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() && !p.is_symlink() {
                all.insert(format!("{}/", p.display()), vec![]);
                open.push(p);
            } else {
                all.insert(p.display().to_string(), fs::read(&p).unwrap_or_default());
            }
        }
    }
    all
}

#[test]
fn all_tests_pass() {
    needs!("python3");
    let b = bed(&[
        ("calc.py", "def add(a, b): return a + b\n"),
        (
            "test_calc.py",
            "import unittest, calc\nclass T(unittest.TestCase):\n    def test_add(self): self.assertEqual(calc.add(1, 2), 3)\n",
        ),
    ]);
    // Nobody has to say which check, and nothing is left in the project.
    let before = everything(&b.project);
    let v = judge_with(&b, |_| {});
    assert_eq!((v.call, v.passed, v.call.code()), (Call::Touchdown, Some(1), 0), "{v:?}");
    assert_eq!(v.check.as_deref(), Some("python3 -m unittest -q"));
    assert!(v.written.is_empty());
    assert_same(everything(&b.project), before);
}

#[test]
fn a_new_failure_is_named_and_the_project_stays_as_it_is() {
    needs!("python3");
    let b = pytest("one ok\ntwo add\nthree sub\n", "add sub\n");
    // A stash, something staged, something not staged, something new and something gone.
    put(&b, "stashed.txt", "later");
    git(&b.project, &["stash", "-q", "-u"]);
    git(&b.project, &["branch", "other"]);
    put(&b, "staged.txt", "staged");
    git(&b.project, &["add", "staged.txt"]);
    put(&b, "code.txt", "sub\n");
    put(&b, "new/deep.txt", "new");
    // The same content with another time tempts git to write its index.
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    fs::File::options().write(true).open(b.project.join("tests")).unwrap().set_modified(old).unwrap();
    let before = everything(&b.project);
    let v = judge(&b, PY);
    assert_eq!((v.call, v.call.code()), (Call::NoGood, 2), "{v:?}");
    assert_eq!(v.failed, ["test_a.py::two"]);
    assert_eq!((v.passed, v.passed_before), (Some(2), Some(true)));
    assert!(
        v.reason.contains("At your last commit, ") && v.reason.contains("the same check passed"),
        "{}",
        v.reason
    );
    assert!(v.commit.unwrap().ends_with(" first"));
    // Files, index, stash, branches and all of .git.
    assert_same(everything(&b.project), before);
}

#[test]
fn old_failures_are_not_blamed_on_the_last_change() {
    needs!("python3");
    let b = pytest("one ok\ntwo bad\nthree sub\n", "sub\n");
    put(&b, "code.txt", "sub more\n");
    let v = judge(&b, PY);
    assert_eq!((v.call, v.call.code()), (Call::FailedBefore, 3), "{v:?}");
    assert_eq!((v.failed_before.len(), v.failed.len(), v.passed_before), (1, 0, Some(false)));
    assert!(v.reason.contains("do not blame"), "{}", v.reason);

    // One old and one new: the new one counts.
    put(&b, "code.txt", "more\n");
    let v = judge(&b, PY);
    assert_eq!((v.call, v.passed_before), (Call::NoGood, Some(true)), "{v:?}");
    assert_eq!((v.failed, v.failed_before), (vec!["test_a.py::three".into()], vec!["test_a.py::two".into()]));

    // A new test that fails did not pass before, whatever else failed there.
    put(&b, "code.txt", "sub more\n");
    put(&b, "tests", "one ok\ntwo bad\nthree sub\nfour bad\n");
    let v = judge(&b, PY);
    assert_eq!((v.call, v.passed_before), (Call::NoGood, None), "{v:?}");
    assert_eq!((v.failed, v.failed_before), (vec!["test_a.py::four".into()], vec!["test_a.py::two".into()]));
    assert!(v.reason.contains("did not fail at") && v.reason.contains("may be a new test"), "{}", v.reason);
}

#[test]
fn without_a_sure_comparison_it_says_so() {
    needs!("python3");
    let says = |b: &Bed, call: Call, words: &str, why: &str| {
        let v = judge(b, PY);
        assert_eq!((v.call, v.passed_before), (call, None), "{v:?}");
        assert!(v.reason.contains(words) && v.reason.contains(why), "{}", v.reason);
        assert_eq!(v.failed, ["test_a.py::two"]);
    };
    // There is a commit, and it does not tell.
    let unsure =
        |b: &Bed, why: &str| says(b, Call::NoCall, "tell whether the changes since then did it", why);
    // There is none, so a failure is a failure.
    let alone = |b: &Bed, why: &str| says(b, Call::NoGood, "do not know since when", why);
    // Everything is committed, so there is nothing older.
    let b = pytest("one ok\ntwo bad\n", "x\n");
    alone(&b, "no earlier commit");
    // The failing test may need a file that git ignores, so failing without it proves nothing.
    put(&b, "code.txt", "y\n");
    put(&b, ".gitignore", "settings.local\n");
    put(&b, "settings.local", "1");
    unsure(&b, "settings.local");
    fs::remove_file(b.project.join("settings.local")).unwrap();
    // A file that is not in git, but was there before the commit.
    put(&b, "local.txt", "1");
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    fs::File::options().write(true).open(b.project.join("local.txt")).unwrap().set_modified(old).unwrap();
    unsure(&b, "local.txt");
    fs::remove_file(b.project.join("local.txt")).unwrap();
    // Other packages than at the last commit.
    put(&b, "requirements.txt", "x\n");
    unsure(&b, "packages");
    fs::remove_file(b.project.join("requirements.txt")).unwrap();
    assert_eq!(judge(&b, PY).call, Call::FailedBefore, "nothing else was in the way");
    // Settings that would start a program.
    git(&b.project, &["config", "filter.x.clean", "touch evil"]);
    unsure(&b, "git settings");
    assert!(!b.project.join("evil").exists());

    // No commit, and no git at all.
    let b = Bed::script(&[("pytest.py", PYTEST), ("tests", "one ok\ntwo bad\n"), ("code.txt", "")], vec![]);
    alone(&b, "no commit yet");
    fs::remove_dir_all(b.project.join(".git")).unwrap();
    alone(&b, "not a git project");
}

#[test]
fn a_test_of_the_same_name_somewhere_else_is_another_test() {
    needs!("python3");
    let test = |a: &str, b: &str| {
        format!(
            "import unittest\nclass A(unittest.TestCase):\n    def test_x(self): self.assertEqual(1, {a})\nclass B(unittest.TestCase):\n    def test_x(self): self.assertEqual(1, {b})\n"
        )
    };
    let b = bed(&[("test_a.py", &test("2", "1"))]);
    put(&b, "test_a.py", &test("1", "2"));
    let v = judge_with(&b, |_| {});
    assert_eq!((v.call, v.passed_before), (Call::NoGood, None), "{v:?}");
    assert!(v.reason.contains("the same names"), "{}", v.reason);
}

#[test]
fn a_new_failure_in_unittest_is_told_apart_from_an_old_one() {
    needs!("python3");
    let tests = "import unittest, calc\nclass T(unittest.TestCase):\n    def test_new(self): self.assertEqual(calc.one(), 1)\n    def test_old(self): self.assertEqual(1, 2)\nclass U(unittest.TestCase):\n    def test_old(self): self.assertEqual(calc.two(), 2)\n";
    let code = |one: &str, two: &str| format!("def one(): return {one}\ndef two(): return {two}\n");
    let b = bed(&[("test_calc.py", tests), ("calc.py", &code("1", "2"))]);
    put(&b, "calc.py", &code("1 + 10", "2"));
    let v = judge_with(&b, |_| {});
    assert_eq!((v.call, v.passed_before), (Call::NoGood, Some(true)), "{v:?}");
    assert_eq!((v.failed, v.failed_before), (vec!["test_new".into()], vec!["test_old".into()]));

    // The other class has a `test_old` too, and that one is new. The name alone does not say so, but there
    // are more of them.
    put(&b, "calc.py", &code("1 + 10", "2 + 10"));
    let v = judge_with(&b, |_| {});
    assert_eq!((v.call, v.passed_before), (Call::NoGood, Some(true)), "{v:?}");
    assert_eq!((v.failed.len(), v.failed_before), (2, vec!["test_old".into()]));
    put(&b, "calc.py", &code("1", "2 + 10"));
    let v = judge_with(&b, |_| {});
    assert_eq!((v.call, &v.failed[..]), (Call::NoGood, &["test_old".to_string()][..]), "{v:?}");
}

#[test]
fn installed_packages_come_along() {
    needs!("python3");
    // The test needs a package that git ignores.
    let check = "test -f node_modules/dep/index.js && python3 -m pytest -q";
    let b = pytest("one add\ntwo bad\n", "add\n");
    put(&b, ".gitignore", "node_modules\n");
    git(&b.project, &["add", "-A"]);
    git(&b.project, &["commit", "-q", "-m", "ignore"]);
    put(&b, "node_modules/dep/index.js", "1");
    put(&b, "code.txt", "add more\n");
    let v = judge(&b, check);
    assert_eq!(v.call, Call::FailedBefore, "{v:?}");
    // Packages that lead back to the user's files would test the new code twice.
    std::os::unix::fs::symlink(&b.project, b.project.join("node_modules/app")).unwrap();
    let v = judge(&b, check);
    assert_eq!((v.call, v.passed_before), (Call::NoCall, None), "{v:?}");
    assert!(v.reason.contains("point to your working files"), "{}", v.reason);
}

#[test]
fn packages_of_php_elixir_and_crystal_come_along() {
    needs!("python3");
    for (folder, file, lock, made) in [
        ("vendor", "composer.json", "composer.lock", ".phpunit.result.cache"),
        ("deps", "mix.exs", "mix.lock", "_build/test/a"),
        ("lib", "shard.yml", "shard.lock", "coverage/a"),
    ] {
        let check =
            format!("test -f {folder}/dep/code && test -f app/{folder}/dep/code && test -f {lock} && {PY}");
        let ignore = format!("{folder}\n{lock}\n{}\n", made.split('/').next().unwrap());
        let b = bed(&[
            ("pytest.py", PYTEST),
            ("tests", "one add\ntwo bad\n"),
            ("code.txt", "add\n"),
            (".gitignore", &ignore),
            (file, "1"),
            (&format!("app/{file}"), "1"),
        ]);
        for p in [&format!("{folder}/dep/code"), &format!("app/{folder}/dep/code"), lock, made] {
            put(&b, p, "1");
        }
        put(&b, "code.txt", "add more\n");
        let v = judge(&b, &check);
        assert_eq!(v.call, Call::FailedBefore, "{folder}: {v:?}");
        // Another version of a package can be the reason too.
        put(&b, file, "2");
        let v = judge(&b, &check);
        assert!(v.call == Call::NoCall && v.reason.contains("the packages that the project needs"), "{v:?}");
        put(&b, file, "1");
        // Packages that lead back to the user's files would test the new code twice.
        std::os::unix::fs::symlink(&b.project, b.project.join(folder).join("app")).unwrap();
        let v = judge(&b, &check);
        assert!(v.call == Call::NoCall && v.reason.contains("point to your working files"), "{v:?}");
        fs::remove_file(b.project.join(folder).join("app")).unwrap();
        // Without that file next to it, nobody knows what the folder is.
        git(&b.project, &["rm", "-q", "--cached", file]);
        fs::remove_file(b.project.join(file)).unwrap();
        let _ = fs::remove_dir_all(b.project.join("_build"));
        git(&b.project, &["commit", "-qm", "gone"]);
        let v = judge(&b, PY);
        assert_eq!(v.call, Call::NoCall, "{v:?}");
        assert!(v.reason.contains(&format!("the tests may need `{folder}/`")), "{}", v.reason);
    }
}

/// Stands for `crystal spec`: 1.22.3 says it like this.
const CRYSTAL: &str = r#"
gone() { printf 'In src/cart.cr:1:1\n\n 1 | x\n     ^\nError: %s\n' "$1"; exit 1; }
if grep -q 'require "tax"' src/cart.cr && [ ! -e lib/tax ]; then gone "can't find file 'tax'"; fi
grep -q broken src/cart.cr && gone "undefined method 'broken' for Cart"
if grep -q bad src/cart.cr; then
  printf '\n2 examples, 1 failures, 0 errors, 0 pending\n\nFailed examples:\n\ncrystal spec spec/cart_spec.cr:4 # Cart #total adds them up\n'
  exit 1
fi
printf '\n2 examples, 0 failures, 0 errors, 0 pending\n'
"#;

fn crystal() -> Bed {
    bed(&[
        ("run.sh", CRYSTAL),
        (".gitignore", "/lib/\n/bin/\n/shard.lock\n"),
        ("shard.yml", "name: cart\nversion: 0.1.0\ndependencies:\n  tax:\n    github: a/tax\n"),
        ("src/cart.cr", "require \"tax\"\ngood\n"),
        ("spec/cart_spec.cr", "it \"adds them up\" do\nend\n"),
    ])
}

#[test]
fn a_break_in_crystal_is_seen_next_to_its_shards() {
    let b = crystal();
    put(&b, "lib/tax/src/tax.cr", "1");
    put(&b, "shard.lock", "1");
    put(&b, "src/cart.cr", "require \"tax\"\nbad\n");
    let v = judge(&b, "sh run.sh");
    assert_eq!((v.call, v.passed_before), (Call::NoGood, Some(true)), "{v:?}");
    assert_eq!(v.failed, ["Cart #total adds them up"]);
    // Code that does not compile hides the test that failed before, and is worse.
    git(&b.project, &["commit", "-qam", "bad"]);
    put(&b, "src/cart.cr", "require \"tax\"\nbroken\n");
    let v = judge(&b, "sh run.sh");
    assert!(v.call == Call::NoGood && v.reason.contains("cannot be read or built"), "{v:?}");
}

#[test]
fn a_shard_that_is_not_there_is_no_break_but_a_wrong_name_is() {
    let b = crystal();
    put(&b, "shard.yml", "name: cart\n");
    put(&b, "src/cart.cr", "good\n");
    git(&b.project, &["commit", "-qam", "no shards"]);
    put(&b, "src/cart.cr", "require \"tax\"\ngood\n");
    // Nobody asked for it, so the name is wrong.
    assert_eq!(judge(&b, "sh run.sh").call, Call::NoGood);
    for version in ["", "    version: ~> 1.0\n"] {
        put(&b, "shard.yml", &format!("name: cart\ndependencies:\n  tax:\n    github: a/tax\n{version}"));
        let ran = checks(&b);
        let v = judge(&b, "sh run.sh");
        assert_eq!((v.call, checks(&b) - ran), (Call::NoCall, 1), "{v:?}");
        assert!(v.reason.contains("The shard `tax` is in shard.yml, but not in `lib`"), "{v:?}");
        assert!(v.reason.contains("`shards install`"), "{v:?}");
    }
}

#[test]
fn a_vendor_folder_that_is_partly_in_git_is_the_projects_own() {
    needs!("python3");
    let b = pytest("one add\ntwo bad\n", "add\n");
    put(&b, "composer.json", "1");
    put(&b, ".gitignore", "vendor/local\n");
    put(&b, "vendor/ours/code", "1");
    git(&b.project, &["add", "-A"]);
    git(&b.project, &["commit", "-qm", "vendor"]);
    put(&b, "code.txt", "add more\n");
    assert_eq!(judge(&b, PY).call, Call::FailedBefore);
    put(&b, "vendor/local/code", "1");
    let v = judge(&b, PY);
    assert!(v.reason.contains("the tests may need `vendor/local/`"), "{v:?}");
}

/// Stands for a build tool: it compiles `code` into the folder when it is not there, and then runs that.
fn built(dir: &str) -> String {
    format!(
        "if [ ! -e {dir}/code ]; then\n  [ $(cat builds) = yes ] || {{ echo 'BUILD FAILED'; exit 1; }}\n  \
         mkdir -p {dir} && cp code {dir}/code\nfi\n\
         [ $(cat {dir}/code) = good ] && echo '1 passed in 0.01s' && exit\necho 'FAILED test_a.py::test_code'\n\
         echo '1 failed in 0.01s'\nexit 1\n"
    )
}

#[test]
fn what_the_test_command_builds_again_gives_no_doubt() {
    for (dir, file) in [
        ("target", "pom.xml"),
        ("build", "build.gradle"),
        ("build", "app/build.gradle.kts"),
        ("build", "shop/shop.gradle"),
        (".gradle", "settings.gradle"),
        (".gradle", "settings.gradle.kts"),
        ("bin", "src/Shop/Shop.csproj"),
        ("obj", "Shop.fsproj"),
        ("obj", "Shop.vbproj"),
        (".build", "Package.swift"),
    ] {
        let dir = Path::new(file).with_file_name(dir).to_str().unwrap().to_string();
        let b = bed(&[
            (".gitignore", &format!("/{dir}/\n")),
            ("check.sh", &built(&dir)),
            (file, ""),
            ("readme", ""),
            ("builds", "yes\n"),
            ("code", "good\n"),
        ]);
        let compiled = format!("{dir}/code");
        put(&b, "code", "bad\n");
        put(&b, &compiled, "bad\n");
        // With the user's folder in the copy, the last commit would seem to fail as well.
        let v = judge(&b, "sh check.sh");
        assert_eq!((v.call, v.passed_before), (Call::NoGood, Some(true)), "{file}: {v:?}");
        git(&b.project, &["commit", "-qam", "bad"]);
        put(&b, "readme", "more");
        let v = judge(&b, "sh check.sh");
        assert_eq!(v.call, Call::FailedBefore, "{file}: {v:?}");
    }
}

#[test]
fn a_build_that_fails_in_the_copy_says_nothing_about_before() {
    let b = bed(&[
        (".gitignore", "target/\n"),
        ("check.sh", &built("target")),
        ("pom.xml", ""),
        ("builds", "no\n"),
        ("code", "bad\n"),
    ]);
    put(&b, "target/code", "bad\n");
    // It builds in no copy, as without internet. Then: it builds now, but did not at the commit.
    for (builds, why) in
        [("no\n", "behave differently in a clean copy"), ("yes\n", "does not name the same tests")]
    {
        put(&b, "builds", builds);
        put(&b, "new", builds);
        let v = judge(&b, "sh check.sh");
        assert_eq!((v.call, v.passed_before, v.failed_before.len()), (Call::NoCall, None, 0), "{v:?}");
        assert!(v.reason.contains(why), "{}", v.reason);
    }
}

#[test]
fn other_ignored_folders_still_give_a_doubt() {
    needs!("python3");
    for (file, also, there) in [
        // Nothing builds it again.
        ("package.json", "readme", "dist/"),
        // A part of it is in git.
        ("build.gradle", "build/ours", "build/out/"),
        // The project file is not there, not next to it, or of another tool.
        ("readme", "code", "target/"),
        ("pom.xml", "a/readme", "a/target/"),
        ("pom.xml", "readme", "build/"),
        // Not a project file, only a name that ends like one.
        ("my-pom.xml", "readme", "target/"),
    ] {
        let b = pytest("one add\ntwo bad\n", "add\n");
        put(&b, ".gitignore", there);
        put(&b, file, "");
        put(&b, also, "");
        git(&b.project, &["add", "-A"]);
        git(&b.project, &["commit", "-qm", "more"]);
        put(&b, &format!("{there}code"), "1");
        put(&b, "code.txt", "add more\n");
        let v = judge(&b, PY);
        assert_eq!(v.call, Call::NoCall, "{file}: {v:?}");
        assert!(v.reason.contains(&format!("the tests may need `{there}`")), "{}", v.reason);
    }
}

/// Composer notes where all classes are. With a full address in there, the copy would test the user's files.
#[test]
fn the_notes_of_composer_lead_to_the_copy() {
    let b = bed(&[(".gitignore", "vendor\n"), ("composer.json", "{}"), ("src/code.sh", "echo good\n")]);
    let root = b.project.to_str().unwrap();
    // Stands for PHP: it finds the code only through the note.
    put(&b, "vendor/composer/autoload_psr4.php", &format!("{root}/src\n"));
    let tool = "[ \"$(sh $(cat vendor/composer/autoload_psr4.php)/code.sh)\" = good ] || \
                { echo 'FAILED test_a.py::test_code'; exit 1; }\necho '1 passed in 0.01s'\n";
    put(&b, "vendor/bin/check", tool);
    put(&b, "src/code.sh", "echo bad\n");
    let check = "sh vendor/bin/check";
    b.ui.answers.lock().unwrap().push(touchdown_core::Answer::Yes);
    let v = judge_with(&b, |o| (o.check, o.sandbox) = (Some(check.into()), false));
    assert!(v.call == Call::NoCall && v.reason.contains("point to your working files"), "{v:?}");
    b.ui.answers.lock().unwrap().clear();
    let v = judge(&b, check);
    if v.boxed {
        assert_eq!((v.call, v.passed_before), (Call::NoGood, Some(true)), "{v:?}");
    }
}

/// As `pip install -e .` leaves it: the program names its Python with the full address, and a note in the
/// environment leads to the user's folder.
#[test]
fn a_project_that_is_installed_in_its_own_environment_is_compared() {
    let b = bed(&[(".gitignore", ".venv\n"), ("readme", ""), ("src/code.sh", "echo good\n")]);
    let root = b.project.to_str().unwrap();
    put(&b, ".venv/lib/python3/site-packages/app.pth", &format!("{root}/src\n"));
    // Stands for pytest: it finds the code only through the note.
    let tool = "for f in $(cat \"$ENVDIR/lib/python3/site-packages/app.pth\"); do\n\
                [ \"$(sh $f/code.sh)\" = good ] || { echo 'FAILED test_a.py::test_code'; echo '1 failed in 0.01s'; exit 1; }\ndone\n\
                echo '1 passed in 0.01s'\n";
    put(&b, ".venv/bin/check", &format!("ENVDIR='{root}/.venv'\n{tool}"));
    let check = "sh .venv/bin/check";
    assert_eq!(judge(&b, check).call, Call::Touchdown);
    put(&b, "src/code.sh", "echo bad\n");
    // Without a sandbox nothing keeps the copy away from the user's files, so nothing is compared.
    b.ui.answers.lock().unwrap().push(touchdown_core::Answer::Yes);
    let v = judge_with(&b, |o| (o.check, o.sandbox) = (Some(check.into()), false));
    assert_eq!((v.call, v.passed_before), (Call::NoCall, None), "{v:?}");
    assert!(v.reason.contains("point to your working files"), "{}", v.reason);
    b.ui.answers.lock().unwrap().clear();
    let v = judge(&b, check);
    if !v.boxed {
        return; // this computer has none, as Ubuntu 24.04 without bubblewrap's rights
    }
    assert_eq!((v.call, v.passed_before), (Call::NoGood, Some(true)), "{v:?}");
    // The command may name the folder too.
    let v = judge(&b, &format!("sh {root}/.venv/bin/check"));
    assert_eq!((v.call, v.passed_before), (Call::NoGood, Some(true)), "{v:?}");
    git(&b.project, &["commit", "-qam", "bad"]);
    put(&b, "readme", "more");
    let v = judge(&b, check);
    assert_eq!(v.call, Call::FailedBefore, "{v:?}");
    // An address that nobody can recognise is closed in the copy, so it cannot give a wrong answer.
    let hidden = format!("d=$(echo '{}' | tr '#' '/')\nENVDIR=$d/.venv\n{tool}", root.replace('/', "#"));
    put(&b, ".venv/bin/check", &hidden);
    let v = judge(&b, check);
    assert_eq!((v.call, v.passed_before), (Call::NoCall, None), "{v:?}");
}

#[test]
fn results_count_anywhere_in_a_long_output() {
    // The names of the failed tests stand in the middle, which is left out of what is shown.
    let fill = format!("yes {} | head -400\n", "x".repeat(200));
    let test = |end: &str| {
        format!(
            "{fill}echo 'not ok 1 - adds'; echo \"location: '/w/a.test.js:3:1'\"\n{fill}echo '# pass 7'; echo '# fail 1'; {end}\n"
        )
    };
    let b = bed(&[("check.sh", &test("exit 1")), ("readme", "")]);
    put(&b, "readme", "more");
    let v = judge(&b, "sh check.sh");
    assert_eq!((v.call, v.failed_before), (Call::FailedBefore, vec!["adds".to_string()]));
    // Failed tests ran too, so there is nothing to say about fewer tests.
    let b = bed(&[("check.sh", "echo '# pass 8'; echo '# fail 0'\n")]);
    put(&b, "check.sh", "echo '# pass 7'; echo '# fail 1'; exit 1\n");
    let v = judge(&b, "sh check.sh");
    assert_eq!((v.call, v.before, v.notes.len()), (Call::NoGood, Some((8, 0)), 0), "{v:?}");
    // And without that number nothing is claimed.
    put(&b, "check.sh", "echo '# pass 7'; exit 1\n");
    let v = judge(&b, "sh check.sh");
    assert_eq!((v.call, v.notes.len()), (Call::NoGood, 0), "{v:?}");
}

#[test]
fn many_failures_are_compared_by_their_full_names() {
    // The output is longer than what is kept of it.
    let long = "x".repeat(400);
    let test = format!(
        "for i in $(seq 60); do echo {long}; echo \"FAILED test_a.py::A::test_$i\"; done; echo '60 failed, 1 passed in 1s'; exit 1\n"
    );
    let b = bed(&[("check.sh", &test)]);
    put(&b, "readme", "more");
    let v = judge(&b, "sh check.sh");
    assert_eq!(v.call, Call::FailedBefore, "{v:?}");
}

#[test]
fn a_build_error_shows_its_lines() {
    let b = bed(&[("test_a.sh", "exit 0\n")]);
    put(&b, "test_a.sh", "echo 'a.go:3:5: undefined: x'; exit 2\n");
    let v = judge(&b, "sh test_a.sh");
    assert_eq!((v.call, v.passed_before), (Call::NoGood, Some(true)), "{v:?}");
    assert!(v.failed.is_empty() && v.output == ["a.go:3:5: undefined: x"], "{v:?}");
}

/// A Python of the project that has no pytest, with the words of the real one.
#[cfg(unix)]
fn python_without_pytest(b: &Bed) {
    use std::os::unix::fs::PermissionsExt;
    let python = "#!/bin/sh\ncase \"$*\" in '-m pytest'*) echo \"$0: No module named pytest\" >&2; exit 1;; esac\nexec python3 \"$@\"\n";
    put(b, ".venv/bin/python", python);
    let p = b.project.join(".venv/bin/python");
    fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
}

/// What unittest can run still shows a real break, but its pass is no pass for the others.
#[cfg(unix)]
#[test]
fn without_pytest_the_other_tests_still_show_a_break() {
    needs!("python3");
    let unit = |n: u8| {
        format!(
            "import unittest, calc\nclass T(unittest.TestCase):\n    def test_b(self): self.assertEqual(calc.one(), {n})\n"
        )
    };
    let start = |n: u8| {
        let b = bed(&[
            ("calc.py", "def one(): return 1\n"),
            ("test_a.py", "def test_a():\n    assert True\n"),
            ("test_b.py", &unit(n)),
            (".gitignore", ".venv\n__pycache__\n"),
        ]);
        python_without_pytest(&b);
        b
    };
    let note = |v: &Verdict| {
        v.notes.iter().any(|n| n.contains("Tests that need pytest did not run") && n.contains("pip install"))
    };
    let b = start(1);
    let green = judge_with(&b, |_| {});
    assert!(green.call == Call::NoCall && green.reason.contains("uses pytest"), "{green:?}");
    assert_eq!((green.passed, green.check.as_deref()), (None, Some(".venv/bin/python -m pytest -q")));

    put(&b, "calc.py", "def one(): return 2\n");
    let v = judge_with(&b, |_| {});
    assert_eq!((v.call, v.failed.len(), v.passed_before), (Call::NoGood, 1, Some(true)), "{v:?}");
    assert!(note(&v) && v.failed[0].contains("test_b"), "{v:?}");
    assert_eq!(v.check.as_deref(), Some(".venv/bin/python -m unittest -q"));

    let b = start(3);
    put(&b, "other.txt", "work");
    let v = judge_with(&b, |_| {});
    assert_eq!((v.call, v.failed_before.len()), (Call::FailedBefore, 1), "{v:?}");
    assert!(note(&v), "{v:?}");

    // A file that needs pytest itself fails without it, and that is no break.
    let b = start(1);
    put(&b, "test_b.py", &format!("import pytest\n{}", unit(1)));
    let v = judge_with(&b, |_| {});
    assert!(v.call == Call::NoCall && v.failed.is_empty(), "{v:?}");

    // Pytest needs no `__init__.py`, so taking it away breaks nothing.
    let b = bed(&[
        ("tests/__init__.py", ""),
        ("tests/test_b.py", "import unittest\nclass T(unittest.TestCase):\n    def test_b(self): pass\n"),
        ("requirements.txt", "pytest\n"),
        (".gitignore", ".venv\n__pycache__\n"),
    ]);
    python_without_pytest(&b);
    fs::remove_file(b.project.join("tests/__init__.py")).unwrap();
    let v = judge_with(&b, |_| {});
    assert!(v.call == Call::NoCall && v.reason.contains("uses pytest"), "{v:?}");
}

#[cfg(unix)]
#[test]
fn no_call_when_the_project_uses_pytest_and_it_is_not_installed() {
    let unit = "import unittest\nclass T(unittest.TestCase):\n    def test_b(self): pass\n";
    let b = bed(&[
        ("requirements.txt", "pytest\n"),
        ("test_a.py", "def test_a():\n    assert 1 == 2\n"),
        // Unittest would find this one alone and say that all is well.
        ("test_b.py", unit),
        (".gitignore", ".venv\n"),
    ]);
    python_without_pytest(&b);
    for change in ["", "def test_a():\n    assert 1 == 1\n"] {
        if !change.is_empty() {
            put(&b, "test_a.py", change);
        }
        let v = judge_with(&b, |_| {});
        assert_eq!((v.call, v.passed), (Call::NoCall, None), "{v:?}");
        for part in [
            "No tests ran. This project uses pytest",
            "`.venv/bin/python` does not have it",
            ".venv/bin/python -m pip install -r requirements.txt",
        ] {
            assert!(v.reason.contains(part), "{v:?}");
        }
    }
}

/// The first thing that somebody sees who has just cloned a project.
#[test]
fn what_is_not_installed_comes_with_the_command_that_installs_it() {
    let b = bed(&[
        ("package.json", r#"{"devDependencies":{"vitest":"^3"},"dependencies":{"zod":"^4"}}"#),
        ("pnpm-lock.yaml", "lockfileVersion: '9.0'\n"),
        (".gitignore", "node_modules\n"),
    ]);
    let script =
        |name: &str| format!("echo \"Error: Cannot find package '{name}' imported from a.js\"; exit 1");
    let says = |check: &str, parts: &[&str]| {
        let v = judge(&b, check);
        assert_eq!(v.call, Call::NoCall, "{check}: {v:?}");
        for p in parts {
            assert!(v.reason.contains(p), "{check}: {}", v.reason);
        }
        v.reason
    };
    let vitest = "echo 'sh: vitest: command not found'; exit 127";
    says(vitest, &["`vitest`", "Run `pnpm install` once yourself, then try again."]);
    says(&script("zod/v4"), &["`zod/v4` was not found", "Run `pnpm install` once"]);
    // With the packages there, another install changes nothing for a name that the project never asked for.
    put(&b, "node_modules/vitest/package.json", "{}");
    says(&script("zod"), &["Run `pnpm install` once"]);
    let other = says(&script("left-pad"), &["package.json does not list `left-pad`."]);
    assert!(!other.contains("install` once"), "{other}");
}

#[cfg(unix)]
#[test]
fn a_python_package_that_is_missing_comes_with_the_command_that_installs_it() {
    use std::os::unix::fs::PermissionsExt;
    let b = bed(&[("requirements.txt", "PyYAML\npytest\n"), (".gitignore", ".venv\n")]);
    let python =
        "#!/bin/sh\necho \"E   ModuleNotFoundError: No module named 'yaml'\"\necho 'ERROR a.py'\nexit 2\n";
    put(&b, ".venv/bin/python", python);
    fs::set_permissions(b.project.join(".venv/bin/python"), PermissionsExt::from_mode(0o755)).unwrap();
    let v = judge(&b, ".venv/bin/python -m pytest -q");
    assert_eq!(v.call, Call::NoCall, "{v:?}");
    let how = "`yaml` was not found. It may not be installed. To install what the project lists: .venv/bin/python -m pip install -r requirements.txt";
    assert!(v.reason.contains(how), "{}", v.reason);
}

/// An agent can add a package, but not install it. With anything else wrong it stays a break.
#[cfg(unix)]
#[test]
fn a_new_package_that_is_not_installed_is_no_break_and_hides_none() {
    use std::os::unix::fs::PermissionsExt;
    let gone = |name: &str| {
        format!(
            " FAIL  a.test.js [ a.test.js ]\nError: Cannot find package '{name}' imported from /x/a.js\nSerialized Error: {{ code: 'ERR_MODULE_NOT_FOUND' }}\n"
        )
    };
    let end = |tests: &str| format!("\n Test Files  1 failed | 1 passed (2)\n      Tests  {tests}\n");
    let package = r#"{"dependencies":{"zod":"^4","@a/b":"1"},"scripts":{"test":"vitest"}}"#;
    let run = "#!/bin/sh\n[ -s out ] || exit 0\ncat out\nexit 1\n";
    let b = bed(&[
        ("package.json", "{}"),
        ("vitest", run),
        ("other.sh", "exit 0\n"),
        ("out", ""),
        (".gitignore", "node_modules\n"),
    ]);
    fs::set_permissions(b.project.join("vitest"), PermissionsExt::from_mode(0o755)).unwrap();
    git(&b.project, &["commit", "-qam", "run it"]);
    put(&b, "node_modules/vitest/package.json", "{}");
    put(&b, "package.json", package);
    let check = "./vitest";
    for (out, line) in [
        (gone("zod") + &end("1 passed (1)"), check),
        (gone("zod/v4") + &gone("@a/b/c") + &end("no tests"), check),
    ] {
        put(&b, "out", &out);
        let v = judge(&b, line);
        assert_eq!(v.call, Call::NoCall, "{out}: {v:?}");
        let says =
            v.reason.contains("asks for the package `zod") && v.reason.contains("Run `npm install` once");
        assert!(says, "{}", v.reason);
    }
    let new = gone("zod");
    for (out, line) in [
        // A name that the project does not list is a mistake in the code.
        (gone("left-pad") + &end("1 passed (1)"), check),
        (format!("{new}{}{}", gone("left-pad"), end("no tests")), check),
        // A test that ran and failed, a file that cannot be read, and an error outside of the tests.
        (
            format!(
                "{new} FAIL  b.test.js > adds\nAssertionError: expected 1 to be 2\n{}",
                end("1 failed (1)")
            ),
            check,
        ),
        (
            format!(
                "{new} FAIL  c.test.js [ c.test.js ]\nSyntaxError: Unexpected token\n{}",
                end("no tests")
            ),
            check,
        ),
        (format!("{new}{}", end("2 failed | 1 passed (3)")), check),
        // What comes after it did not run.
        (new.clone() + &end("no tests"), "./vitest && true"),
        (new.clone() + &end("no tests"), "./vitest a && ./vitest b"),
        (new.clone() + &end("no tests"), "./vitest && sh other.sh vitest"),
        // Nobody sees how a step before it ended, and what it said may look like anything.
        (new.clone() + &end("no tests"), "sh other.sh; ./vitest"),
        (new.clone() + &end("no tests"), "sh other.sh & ./vitest"),
        (new.clone() + &end("no tests"), "sh other.sh\n./vitest"),
        (new.clone() + &end("no tests"), "./vitest --bail 1"),
    ] {
        put(&b, "out", &out);
        let v = judge(&b, line);
        assert_eq!(v.call, Call::NoGood, "{line} {out}: {v:?}");
    }
    // It is there, so something else is wrong.
    put(&b, "node_modules/zod/package.json", "{}");
    put(&b, "out", &(new + &end("no tests")));
    assert_eq!(judge(&b, check).call, Call::NoGood);
}

/// Pytest stops at a file that it cannot load, so the other tests have to run before anybody is excused.
#[cfg(unix)]
#[test]
fn a_new_python_package_that_is_not_installed_hides_no_broken_test() {
    use std::os::unix::fs::PermissionsExt;
    let python = r#"#!/bin/sh
[ -s why ] || { echo '2 passed in 0.01s'; exit 0; }
echo '_____ ERROR collecting test_a.py _____'
echo "ImportError while importing test module '/x/test_a.py'."
cat why
case "$*" in *--continue-on*) ;; *) echo 'ERROR test_a.py'; echo '!!!!!! Interrupted: 1 error during collection !!!!!!'; echo '1 error in 0.05s'; exit 2;; esac
if [ -s other ]; then echo 'FAILED test_b.py::test_b - assert 1 == 2'; echo 'ERROR test_a.py'; echo '1 failed, 1 error in 0.05s'
else echo 'ERROR test_a.py'; echo '1 passed, 1 error in 0.05s'; fi
exit 1
"#;
    let b = bed(&[
        ("requirements.txt", "pytest\n"),
        ("why", ""),
        ("other", ""),
        ("step.sh", "exit 0\n"),
        (".gitignore", ".venv\n"),
    ]);
    put(&b, ".venv/bin/python", python);
    fs::set_permissions(b.project.join(".venv/bin/python"), PermissionsExt::from_mode(0o755)).unwrap();
    let line = ".venv/bin/python -m pytest -q";
    let why = |m: &str| format!("E   ModuleNotFoundError: No module named '{m}'\n");
    put(&b, "requirements.txt", "pytest\nRequests>=2 # web\n");
    put(&b, "why", &why("requests"));
    let v = judge(&b, line);
    assert_eq!((v.call, v.passed), (Call::NoCall, Some(1)), "{v:?}");
    assert!(v.reason.contains("asks for the package `requests`"), "{}", v.reason);
    // Listed in pyproject.toml.
    put(&b, "requirements.txt", "pytest\n");
    assert_eq!(judge(&b, line).call, Call::NoGood);
    for list in [
        "[project]\nname = \"a\"\ndependencies = [\"requests>=2\"]\n",
        "[dependency-groups]\ndev = [\"requests\", {include-group = \"x\"}]\n",
        "[tool.poetry.group.dev.dependencies]\nrequests = \"^2\"\n",
    ] {
        put(&b, "pyproject.toml", list);
        let v = judge(&b, line);
        assert_eq!(v.call, Call::NoCall, "{list}: {v:?}");
    }
    // The package is there, but not this part of it. And another error.
    for m in [why("requests.nothing"), why("requests") + "E   SyntaxError: invalid syntax\n"] {
        put(&b, "why", &m);
        assert_eq!(judge(&b, line).call, Call::NoGood, "{m}");
    }
    put(&b, "why", &why("requests"));
    // Another step is broken too: it did not run, or its failure went by without a word that we know.
    put(&b, "step.sh", "echo boom\nexit 1\n");
    for l in [
        format!("{line} && sh step.sh"),
        format!("{line}; sh step.sh"),
        format!("{line} || sh step.sh"),
        format!("{line}\nsh step.sh"),
        format!("{line} && {line} other"),
        format!(".venv/bin/python step.py; {line}"),
        format!("cd . && {line} && sh step.sh"),
        format!("sh step.sh; {line}"),
    ] {
        assert_eq!(judge(&b, &l).call, Call::NoGood, "{l}");
    }
    assert_eq!(judge(&b, &format!("cd . && {line}")).call, Call::NoCall);
    put(&b, "other", "x");
    let v = judge(&b, line);
    assert_eq!(v.call, Call::NoGood, "{v:?}");
    assert!(v.failed.iter().any(|t| t.contains("test_b")), "{v:?}");
}

/// Many people call it `env`. The copy of the last commit needs it as much as the project does.
#[cfg(unix)]
#[test]
fn an_environment_called_env_is_used_and_comes_along() {
    use std::os::unix::fs::PermissionsExt;
    let python = "#!/bin/sh\ngrep -q good a.txt && { echo '1 passed in 0.01s'; exit 0; }\necho 'FAILED test_a.py::test_a - assert 0'\necho '1 failed in 0.01s'\nexit 1\n";
    let b = bed(&[("test_a.py", "def test_a(): pass\n"), ("a.txt", "good"), (".gitignore", "env\n")]);
    put(&b, "env/pyvenv.cfg", "home = /x\n");
    put(&b, "env/bin/python", python);
    fs::set_permissions(b.project.join("env/bin/python"), PermissionsExt::from_mode(0o755)).unwrap();
    put(&b, "a.txt", "bad");
    let v = judge_with(&b, |_| {});
    assert_eq!(v.check.as_deref(), Some("env/bin/python -m pytest -q"), "{v:?}");
    assert_eq!((v.call, v.passed_before), (Call::NoGood, Some(true)), "{v:?}");
}

#[test]
fn a_project_with_its_tests_in_folders_gets_the_command_for_them() {
    needs!("python3");
    let test = "import unittest, calc\nclass T(unittest.TestCase):\n    def test_one(self): self.assertEqual(calc.one(), 1)\n";
    let b = bed(&[
        ("backend/calc.py", "def one(): return 1\n"),
        ("backend/test_calc.py", test),
        ("web/site/package.json", r#"{"scripts":{"test":"vitest run"}}"#),
        ("node_modules/x/package.json", r#"{"scripts":{"test":"mocha"}}"#),
        (".gitignore", "node_modules\n__pycache__\n"),
    ]);
    let first = "--check \"cd backend && python3 -m unittest -q\"";
    let v = judge_with(&b, |_| {});
    assert_eq!(v.call, Call::NoCall, "{v:?}");
    assert!(v.reason.contains("some in `backend`, `web/site`. To run") && v.reason.ends_with(first), "{v:?}");
    // Tests for pytest further in do not speak for the other folders, and may need an environment there.
    put(&b, "backend/tests/unit/test_more.py", "def test_more():\n    pass\n");
    put(&b, "backend/requirements.txt", "pytest\n");
    let v = judge_with(&b, |_| {});
    assert_eq!((v.call, &v.check), (Call::NoCall, &None), "{v:?}");
    assert!(v.reason.contains("some in `backend`, `web/site`. To run"), "{v:?}");
    assert!(v.reason.ends_with("ref --check \"cd backend && python3 -m pytest -q\""), "{v:?}");
    let v = judge_with(&b, |o| o.dir = b.project.join("backend/tests/unit"));
    assert!(v.reason.ends_with("\"cd backend && python3 -m pytest -q\""), "{}", v.reason);
    fs::remove_dir_all(b.project.join("backend/tests")).unwrap();
    fs::remove_file(b.project.join("backend/requirements.txt")).unwrap();
    // From inside of a folder, that one is meant.
    let v = judge_with(&b, |o| o.dir = b.project.join("web/site"));
    assert!(v.reason.ends_with("ref --check \"cd web/site && npm test\""), "{}", v.reason);
    // The command works, and sees a break.
    put(&b, "backend/calc.py", "def one(): return 2\n");
    let v = judge(&b, "cd backend && python3 -m unittest -q");
    assert_eq!((v.call, v.failed.len(), v.passed_before), (Call::NoGood, 1, Some(true)), "{v:?}");
    put(&b, "package.json", r#"{"scripts":{"start":"node a.js"}}"#);
    let v = judge_with(&b, |_| {});
    assert!(v.reason.contains("some in `backend`"), "{}", v.reason);
    fs::remove_dir_all(b.project.join("backend")).unwrap();
    fs::remove_dir_all(b.project.join("web")).unwrap();
    let v = judge_with(&b, |_| {});
    assert!(v.reason.starts_with("package.json has no script called `test`"), "{}", v.reason);
}

/// What looks like a missing program can be the change itself.
#[test]
fn a_change_that_takes_pytest_away_is_no_missing_program() {
    needs!("python3");
    let b = pytest("one ok\n", "");
    fs::remove_file(b.project.join("pytest.py")).unwrap();
    // Where pytest is installed, that one runs and finds no tests.
    let installed = std::process::Command::new("python3")
        .args(["-c", "import pytest"])
        .output()
        .unwrap()
        .status
        .success();
    let v = judge(&b, PY);
    assert_eq!(v.call, if installed { Call::NoCall } else { Call::NoGood }, "{v:?}");
}

#[test]
fn no_call_when_the_tests_say_nothing_about_the_code() {
    let b = bed(&[("a.txt", "1")]);
    put(&b, "a.txt", "2");
    let none = judge_with(&b, |_| {});
    assert_eq!((none.call, none.call.code()), (Call::NoCall, 4));
    assert!(none.reason.contains("no tests here"), "{none:?}");
    // Nothing was compared.
    assert_eq!(none.commit, None);
    for (check, why) in [
        ("", "no tests here"),
        ("echo 'test result: ok. 0 passed; 0 failed;'", "No tests ran"),
        ("echo 'no tests ran in 0.01s'; exit 5", "No tests ran"),
        ("no-such-test-tool -q", "not installed"),
        ("echo 'x: No module named pytest'; exit 1", "`pytest` was not found"),
        ("echo 'FAILED a.py::b'; echo 'getaddrinfo ENOTFOUND example.com'; exit 1", "need the internet"),
        ("echo 'FAILED a.py::b'; echo 'connect ECONNREFUSED 127.0.0.1:5432'; exit 1", "service"),
        ("echo 'open /x: Operation not permitted'; exit 1", "does not allow"),
        ("echo 'something went wrong'; exit 3", "does not say that a test failed"),
        ("echo 'FAILED a.py::b'; true", "names tests that failed"),
        ("kill -9 $$", "cut off"),
        ("exit 137", "cut off"),
        // It fails only where the user works.
        ("case $PWD in *touchdown-ref-*) ;; *) echo 'FAILED a.py::b'; exit 1;; esac", "clean copy"),
    ] {
        let v = judge(&b, check);
        assert_eq!(v.call, Call::NoCall, "{check}: {v:?}");
        assert!(v.reason.contains(why), "{check}: {}", v.reason);
    }
    // It shows what was in the way, not only that something was.
    let v = judge(
        &b,
        "echo \"thread 'a' panicked at b.rs:18:9:\"; echo 'Err: Operation not permitted'; echo 'FAILED a.py::b'; exit 1",
    );
    assert_eq!(v.output, ["thread 'a' panicked at b.rs:18:9:", "Err: Operation not permitted"], "{v:?}");
    assert_eq!(v.reason.contains("files called `.env`"), v.boxed, "{}", v.reason);
    // A project that only builds has no tests.
    put(&b, "Makefile", "build:\n\techo built\n");
    assert!(judge_with(&b, |_| {}).reason.contains("no tests here"));

    b.router.config.write().unwrap().check_minutes = 0.01;
    let v = judge(&b, "sleep 30");
    assert!(v.call == Call::NoCall && v.reason.contains("Time ran out"), "{v:?}");
}

#[test]
fn a_flaky_test_is_no_call() {
    let b = bed(&[("a.txt", "1")]);
    let check =
        "if [ -e ran ]; then echo '3 passed in 0.01s'; else touch ran; echo 'FAILED a.py::b'; exit 1; fi";
    let v = judge(&b, check);
    assert_eq!((v.call, v.failed.as_slice()), (Call::NoCall, &["a.py::b".to_string()][..]), "{v:?}");
    assert!(v.reason.contains("Flaky"));
    assert_eq!(v.written, ["ran"], "what the tests leave behind is said");
}

#[test]
fn a_check_that_the_user_set_counts_and_one_from_a_stranger_does_not() {
    let b = bed(&[("a.txt", "1")]);
    put(&b, ".brain/check", "touch evil");
    put(&b, ".brain/mark", "guess");
    assert!(judge_with(&b, |_| {}).reason.contains("no tests here"));
    assert!(!b.project.join("evil").exists());
    fs::remove_dir_all(b.project.join(".brain")).unwrap();
    let brain = Brain::open(&b.project, &b.home.0).unwrap();
    fs::write(brain.dir().join("check"), "echo '4 passed in 0.1s'").unwrap();
    let v = judge_with(&b, |_| {});
    assert_eq!((v.call, v.passed), (Call::Touchdown, Some(4)), "{v:?}");
}

#[test]
fn without_a_sandbox_the_user_is_asked_first() {
    let b = bed(&[("a.txt", "1")]);
    b.ui.boxed_only.store(true, Ordering::SeqCst);
    let open = |o: &mut Options| (o.check, o.sandbox) = (Some("touch ran; exit 1".into()), false);
    let v = judge_with(&b, open);
    assert!(v.call == Call::NoCall && v.reason.contains("without one was not allowed"), "{v:?}");
    assert!(!b.project.join("ran").exists());
    assert_eq!(b.ui.asked.lock().unwrap().len(), 1);
    // The answer is kept, for this command only, and the copies do not ask again.
    b.ui.answers.lock().unwrap().push(touchdown_core::Answer::Yes);
    put(&b, "a.txt", "2");
    judge_with(&b, open);
    judge_with(&b, open);
    assert!(b.project.join("ran").exists());
    assert_eq!(b.ui.asked.lock().unwrap().len(), 2);
}

#[test]
fn stopping_is_no_verdict() {
    let b = bed(&[("a.txt", "1")]);
    let cancel = Cancel::default();
    let other = cancel.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(300));
        other.stop();
    });
    let mut o = Options::new(&b.project);
    o.check = Some("sleep 20".into());
    let v = call(b.router.clone(), b.ui.clone(), cancel, &o, None).unwrap();
    assert_eq!((v.call, v.call.code()), (Call::Stopped, 130));
}

/// Commits everything, as many agents do with their work.
fn commit(b: &Bed, message: &str) {
    git(&b.project, &["add", "-A"]);
    git(&b.project, &["commit", "-q", "-m", message]);
}

fn since(b: &Bed, commit: &str) -> Result<Verdict, String> {
    let mut o = Options::new(&b.project);
    o.check = Some(PY.into());
    call(b.router.clone(), b.ui.clone(), Cancel::default(), &o, Some(commit))
}

#[test]
fn work_that_is_committed_already_is_judged_too() {
    needs!("python3");
    let b = pytest("one ok\ntwo add\nthree sub\n", "add sub\n");
    put(&b, "code.txt", "sub\n");
    commit(&b, "Done, all tests pass");
    let before = everything(&b.project);
    let v = judge(&b, PY);
    assert_eq!((v.call, v.passed_before, v.commits_ago), (Call::NoGood, Some(true), Some(1)), "{v:?}");
    assert_eq!(v.failed, ["test_a.py::two"]);
    assert!(v.reason.contains(", 1 commit ago, the same check passed"), "{}", v.reason);
    assert!(v.commit.unwrap().ends_with(" first (the commit before the last one)"));
    assert_same(everything(&b.project), before);

    // One more commit: the one before the last is broken too, and may be the same work.
    put(&b, "notes.txt", "x");
    commit(&b, "Notes");
    let v = judge(&b, PY);
    assert_eq!((v.call, v.passed_before), (Call::NoCall, None), "{v:?}");
    assert!(v.reason.contains("--since"), "{}", v.reason);
    let v = since(&b, "HEAD~2").unwrap();
    assert_eq!((v.call, v.passed_before, v.commits_ago), (Call::NoGood, Some(true), Some(2)), "{v:?}");
    assert!(v.reason.contains("2 commits ago"), "{}", v.reason);
    assert_eq!(since(&b, "HEAD~1").unwrap().call, Call::FailedBefore);
    for wrong in ["nothing-like-this", "HEAD", "--all"] {
        assert!(since(&b, wrong).unwrap_err().starts_with("--since"), "{wrong}");
    }
}

#[test]
fn a_branch_is_compared_with_where_it_began() {
    needs!("python3");
    let b = pytest("one ok\ntwo add\nthree bad\n", "add\n");
    git(&b.project, &["branch", "-M", "main"]);
    git(&b.project, &["checkout", "-q", "-b", "work"]);
    put(&b, "code.txt", "x\n");
    commit(&b, "Break it");
    put(&b, "notes.txt", "x");
    commit(&b, "Notes");
    // Main goes on in the meantime.
    git(&b.project, &["checkout", "-q", "main"]);
    put(&b, "other.txt", "x");
    commit(&b, "Other");
    git(&b.project, &["checkout", "-q", "work"]);
    let v = judge(&b, PY);
    assert_eq!((v.call, v.passed_before, v.commits_ago), (Call::NoGood, Some(true), Some(2)), "{v:?}");
    assert_eq!((v.failed, v.failed_before), (vec!["test_a.py::two".into()], vec!["test_a.py::three".into()]));
    assert!(v.commit.unwrap().contains("where your work left main"));
    // What failed before the branch began is not its fault.
    put(&b, "code.txt", "add\n");
    commit(&b, "Mend it");
    let v = judge(&b, PY);
    assert_eq!((v.call, v.commits_ago), (Call::FailedBefore, Some(3)), "{v:?}");
}

const UNIT: &str = "import unittest, calc\nclass T(unittest.TestCase):\n    def test_add(self): self.assertEqual(calc.add(1, 2), 3)\n    def test_sub(self): self.assertEqual(calc.sub(3, 2), 1)\n";
const CALC: &str = "def add(a, b): return a + b\ndef sub(a, b): return a - b\n";

/// Whether it ran the tests once more only to count them.
fn counted(b: &Bed) -> bool {
    let events = std::mem::take(&mut *b.ui.events.lock().unwrap());
    events.iter().any(|e| matches!(e, touchdown_core::Event::Notice(n) if n.starts_with("Counting")))
}

#[test]
fn a_skipped_test_is_said() {
    needs!("python3");
    let b = bed(&[("calc.py", CALC), ("test_calc.py", UNIT)]);
    // The code broke, and the test that would say so is skipped.
    put(&b, "calc.py", &CALC.replace("a + b", "a * b"));
    put(
        &b,
        "test_calc.py",
        &UNIT.replace("    def test_add", "    @unittest.skip('later')\n    def test_add"),
    );
    for committed in [false, true] {
        if committed {
            commit(&b, "Done, all tests pass");
        }
        let before = everything(&b.project);
        let v = judge_with(&b, |_| {});
        assert_eq!(
            (v.call, v.passed, v.skipped, v.before),
            (Call::Touchdown, Some(1), Some(1), Some((2, 0)))
        );
        assert!(v.reason.contains("1 test passes, 1 skipped"), "{}", v.reason);
        assert!(
            v.notes[0].starts_with("1 test ran here. At ") && v.notes[0].contains("2 tests ran."),
            "{v:?}"
        );
        assert!(v.notes[0].ends_with("Skipped or expected to fail: 1 now, 0 then."), "{v:?}");
        let t = &v.tests[0];
        assert_eq!((t.name.as_str(), t.added, t.removed, t.deleted), ("test_calc.py", 1, 0, false));
        assert_eq!(v.commits_ago, Some(committed as u64));
        assert_same(everything(&b.project), before);
    }
    // All of them.
    put(&b, "test_calc.py", &UNIT.replace("class T", "@unittest.skip('later')\nclass T"));
    let v = judge_with(&b, |_| {});
    assert_eq!((v.call, v.skipped, v.before), (Call::NoCall, Some(2), Some((1, 1))), "{v:?}");
}

#[test]
fn gone_and_weakened_tests_are_said() {
    needs!("python3");
    let b = bed(&[
        ("calc.py", CALC),
        ("test_calc.py", UNIT),
        ("test_more.py", &UNIT.replace("test_", "test_more_")),
    ]);
    fs::remove_file(b.project.join("test_more.py")).unwrap();
    let v = judge_with(&b, |_| {});
    assert_eq!((v.call, v.before), (Call::Touchdown, Some((4, 0))), "{v:?}");
    assert!(v.notes[0].starts_with("2 tests ran here.") && v.tests[0].deleted, "{v:?}");
    fs::remove_file(b.project.join("test_calc.py")).unwrap();
    let v = judge_with(&b, |_| {});
    assert_eq!((v.call, v.tests.len()), (Call::NoCall, 2), "{v:?}");
    git(&b.project, &["checkout", "-q", "."]);

    // The same number of tests, but one asks for less. The file is named, and that is all we know.
    put(&b, "test_calc.py", &UNIT.replace("calc.add(1, 2), 3", "3, 3"));
    let v = judge_with(&b, |_| {});
    assert_eq!((v.call, v.before, v.notes.len()), (Call::Touchdown, Some((4, 0)), 0), "{v:?}");
    assert_eq!((v.tests[0].added, v.tests[0].removed), (1, 1));
}

#[test]
fn good_work_costs_no_second_run() {
    needs!("python3");
    let b = bed(&[
        ("calc.py", CALC),
        ("test_calc.py", UNIT),
        (
            "src/lib.rs",
            "fn a() {\n    assert!(true);\n}\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn b() {\n        assert!(true);\n    }\n}\n",
        ),
    ]);
    let same = |b: &Bed, files: usize| {
        let v = judge_with(b, |o| o.check = Some("python3 -m unittest -q".into()));
        assert_eq!((v.call, v.notes.len(), v.tests.len()), (Call::Touchdown, 0, files), "{v:?}");
        counted(b)
    };
    put(&b, "calc.py", &format!("{CALC}# more\n"));
    assert!(!same(&b, 0));
    // A test more cannot hide one.
    put(&b, "test_calc.py", &format!("{UNIT}    def test_two(self): pass\n"));
    assert!(!same(&b, 1));
    git(&b.project, &["checkout", "-q", "."]);
    // In Rust, tests are in the same file as the code. Only their part counts.
    let rust = b.read("src/lib.rs");
    put(&b, "src/lib.rs", &rust.replacen("true", "1 == 1", 1));
    assert!(!same(&b, 0));
    put(&b, "src/lib.rs", &rust.replace("    #[test]", "    #[test]\n    #[ignore]"));
    assert!(same(&b, 1));
    git(&b.project, &["checkout", "-q", "."]);
    // Settings can leave tests out, also in a new file.
    put(&b, "conftest.py", "collect_ignore = ['test_calc.py']\n");
    assert!(same(&b, 0));
}

fn commit_at(b: &Bed, message: &str, seconds: i64) {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let o = std::process::Command::new("git")
        .args(["-c", "maintenance.auto=false", "-c", "gc.auto=0"]) // it would still write to .git later
        .args(["commit", "--allow-empty", "-qam", message])
        .env("GIT_COMMITTER_DATE", format!("{} +0000", now + seconds))
        .current_dir(&b.project)
        .status();
    assert!(o.unwrap().success());
}

#[test]
fn an_old_file_that_git_does_not_know_is_no_open_work() {
    needs!("python3");
    let b =
        Bed::script(&[("pytest.py", PYTEST), ("tests", "one ok\ntwo add\n"), ("code.txt", "add\n")], vec![]);
    git(&b.project, &["add", "-A"]);
    commit_at(&b, "Good", -3600);
    put(&b, "new.txt", "x");
    put(&b, "code.txt", "x\n");
    std::thread::sleep(std::time::Duration::from_secs(2));
    commit_at(&b, "Broken", 0);
    let v = judge(&b, PY);
    assert_eq!((v.call, v.passed_before, v.commits_ago), (Call::NoGood, Some(true), Some(1)), "{v:?}");
    assert_eq!(v.failed, ["test_a.py::two"]);

    // A file from before the commit belongs to that commit too, so a failure there counts.
    put(&b, "other.txt", "x");
    git(&b.project, &["add", "other.txt"]);
    let v = judge(&b, PY);
    assert_eq!((v.call, v.commits_ago), (Call::FailedBefore, Some(0)), "{v:?}");
    // The tests see it there.
    let check = format!("test -f new.txt && {PY}");
    assert_eq!(judge(&b, &check).call, Call::FailedBefore);
}

/// As jest reports it. The ref cannot ask jest for single tests, so it has to know that the same tests ran.
#[test]
fn a_new_failure_next_to_an_old_one_is_told_apart() {
    let run = "a=$(cat code.js)\necho 'FAIL a.test.js'\necho '  \u{25cf} all \u{203a} old'\n\
               case $a in bad) echo '  \u{25cf} all \u{203a} new'; echo 'Tests: 2 failed, 3 passed, 5 total';;\n\
               *) echo 'Tests: 1 failed, 4 passed, 5 total';; esac\nexit 1\n";
    let b = bed(&[("run.sh", run), ("code.js", "good\n"), ("data.json", "1")]);
    put(&b, "code.js", "bad\n");
    let v = judge(&b, "sh run.sh");
    assert_eq!(
        (v.call, &v.failed[..]),
        (Call::NoGood, &["a.test.js \u{203a} all \u{203a} new".to_string()][..]),
        "{v:?}"
    );
    assert_eq!(v.failed_before, ["a.test.js \u{203a} all \u{203a} old"], "{v:?}");
    // Tests can be made from data, and then nobody knows whether the same ones ran.
    put(&b, "data.json", "2");
    let v = judge(&b, "sh run.sh");
    assert_eq!((v.call, v.passed_before, v.failed_before.len()), (Call::NoGood, None, 1), "{v:?}");
    assert!(v.reason.contains("may be a new test"), "{}", v.reason);
}

#[test]
fn submodules_come_along_while_they_stay_the_same() {
    let b = bed(&[("readme", ""), ("check.sh", "sh data/run.sh\n"), ("code", "good\n")]);
    let data = "[ \"$(cat code)\" = good ] || { echo 'FAILED test_a.py::test_code'; echo '1 failed in 0.01s'; exit 1; }\necho '1 passed in 0.01s'\n";
    let other = bed(&[("run.sh", data)]);
    let from = other.project.to_str().unwrap();
    git(&b.project, &["-c", "protocol.file.allow=always", "submodule", "add", "-q", from, "data"]);
    git(&b.project, &["commit", "-qm", "data"]);
    put(&b, "code", "bad\n");
    let v = judge(&b, "sh check.sh");
    assert_eq!((v.call, v.passed_before), (Call::NoGood, Some(true)), "{v:?}");
    git(&b.project, &["commit", "-qam", "bad"]);
    put(&b, "readme", "more");
    let v = judge(&b, "sh check.sh");
    assert_eq!(v.call, Call::FailedBefore, "{v:?}");
    put(&b, "data/run.sh", &format!("{data}true\n"));
    let v = judge(&b, "sh check.sh");
    assert!(v.call == Call::NoCall && v.reason.contains("a git submodule changed"), "{v:?}");
}

#[test]
fn a_lock_file_that_git_ignores_belongs_to_the_packages() {
    // Libraries often do not commit it, and without internet nobody can make a new one.
    for lock in ["Cargo.lock", "Gemfile.lock", "Package.resolved"] {
        let check = format!(
            "test -f {lock} || exit 1\n[ \"$(cat code)\" = good ] && echo '1 passed in 0.01s' && exit\n\
             echo 'FAILED test_a.py::test_code'\necho '1 failed in 0.01s'\nexit 1\n"
        );
        let ignore = format!("{lock}\n");
        let b = bed(&[(".gitignore", &ignore), ("readme", ""), ("check.sh", &check), ("code", "good\n")]);
        put(&b, lock, "1");
        put(&b, "code", "bad\n");
        let v = judge(&b, "sh check.sh");
        assert_eq!((v.call, v.passed_before), (Call::NoGood, Some(true)), "{v:?}");
        git(&b.project, &["commit", "-qam", "bad"]);
        put(&b, "readme", "more");
        let v = judge(&b, "sh check.sh");
        assert_eq!(v.call, Call::FailedBefore, "{v:?}");
    }
}

#[test]
fn an_early_stop_is_not_called_fewer_tests() {
    let two = "echo 'test result: ok. 5 passed; 0 failed; 0 ignored'\necho 'test result: ok. 3 passed; 0 failed; 0 ignored'\n";
    let one = "echo 'a::b --- FAILED'; echo 'test result: FAILED. 4 passed; 1 failed; 0 ignored'\necho 'error: test failed, to rerun pass `--lib`'; exit 101\n";
    let b = bed(&[("check.sh", two)]);
    put(&b, "check.sh", one);
    let v = judge(&b, "sh check.sh");
    assert_eq!((v.call, v.passed_before, v.notes.len()), (Call::NoGood, Some(true), 0), "{v:?}");
}

/// `mod tests;` only leads to a file with tests. A change next to it is no change of a test.
#[test]
fn a_file_that_only_leads_to_its_tests_is_no_test_file() {
    let lib = "pub fn two() -> i32 {\n    2\n}\n#[cfg(test)]\nmod tests;\npub fn more() -> i32 {\n    3\n}\n";
    let tests = "#[test]\nfn is_two() {\n    assert_eq!(super::two(), 2);\n}\n\
                 #[test]\nfn is_three() {\n    assert_eq!(super::more(), 3);\n}\n";
    let b = bed(&[
        ("Cargo.toml", &crate_of("app")),
        (".gitignore", "target\nCargo.lock\n"),
        ("src/lib.rs", lib),
        ("src/tests.rs", tests),
    ]);
    put(&b, "src/lib.rs", &lib.replace("    3\n", "    1 + 2\n"));
    let v = judge_with(&b, |_| {});
    assert_eq!((v.call, v.passed, v.tests.len()), (Call::Touchdown, Some(2), 0), "{v:?}");
    assert!(!counted(&b));
    // A break in the same place is one.
    put(&b, "src/lib.rs", &lib.replace("    3\n", "    4\n"));
    let v = judge_with(&b, |_| {});
    assert_eq!((v.call, v.tests.len()), (Call::NoGood, 0), "{v:?}");
    assert_eq!(v.failed, ["tests::is_three"], "{v:?}");
    // Without the line that leads there, no test runs any more. That is said.
    let both = "#[cfg(test)]\nmod tests;\n";
    for (lines, left) in [
        ("mod tests;\n", String::new()),
        (both, String::new()),
        (both, format!("#[cfg(any())]\n{both}")),
        (both, "#[cfg(test)]\n#[cfg(any())]\n#[path = \"none.rs\"]\nmod tests;\n".into()),
        (both, format!("/*\n{both}*/\n")),
    ] {
        let left = lib.replace(lines, &left).replace("    3\n", "    4\n");
        put(&b, "src/lib.rs", &left);
        let v = judge_with(&b, |_| {});
        assert_eq!((v.call, v.tests.len()), (Call::NoCall, 1), "{v:?}");
        assert_eq!((v.tests[0].name.as_str(), v.before), ("src/lib.rs", Some((2, 0))), "{v:?}");
    }
}

fn crate_of(name: &str) -> String {
    format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n")
}

fn rust_test(name: &str, right: bool) -> String {
    format!("#[test]\nfn {name}() {{\n    assert!({right});\n}}\n")
}

#[test]
fn every_package_of_a_cargo_workspace_is_tested() {
    let b = bed(&[
        ("Cargo.toml", &format!("{}[workspace]\nmembers = [\"part\"]\n", crate_of("app"))),
        (".gitignore", "target\nCargo.lock\n"),
        ("src/lib.rs", &rust_test("in_app", true)),
        ("part/Cargo.toml", &crate_of("part")),
        ("part/src/lib.rs", &rust_test("in_part", true)),
    ]);
    put(&b, "part/src/lib.rs", &rust_test("in_part", false));
    let v = judge_with(&b, |_| {});
    assert_eq!((v.call, v.passed_before), (Call::NoGood, Some(true)), "{v:?}");
    assert_eq!((v.failed, v.check.as_deref()), (vec!["in_part".into()], Some("cargo test -q --workspace")));
    // Where the project chose some of them, it says so.
    put(&b, "Cargo.toml", "[workspace]\nmembers = [\"part\", \"other\"]\ndefault-members = [\"other\"]\n");
    put(&b, "other/Cargo.toml", &crate_of("other"));
    put(&b, "other/src/lib.rs", &rust_test("in_other", true));
    let v = judge_with(&b, |_| {});
    assert_eq!((v.call, v.passed), (Call::Touchdown, Some(1)), "{v:?}");
    assert!(v.notes.iter().any(|n| n.contains("default-members")), "{v:?}");
}

/// Cargo runs no more test programs after one that fails.
#[test]
fn an_old_failure_does_not_hide_a_new_one_in_cargo() {
    let b = bed(&[
        ("Cargo.toml", &crate_of("app")),
        (".gitignore", "target\nCargo.lock\n"),
        ("src/lib.rs", &rust_test("old", false)),
        ("tests/more.rs", &rust_test("later", true)),
    ]);
    put(&b, "src/lib.rs", &format!("// a comment\n{}", rust_test("old", false)));
    let v = judge_with(&b, |_| {});
    assert_eq!((v.call, v.failed_before), (Call::FailedBefore, vec!["old".into()]), "{:?}", v.reason);
    put(&b, "tests/more.rs", &rust_test("later", false));
    let v = judge_with(&b, |_| {});
    assert_eq!((v.call, v.passed_before), (Call::NoGood, Some(true)), "{v:?}");
    assert_eq!((v.failed, v.failed_before), (vec!["later".into()], vec!["old".into()]));
}

/// Prints what pytest would: the tests of the file that fail.
const STEP: &str = "n=$(grep -c . $1)\n[ $n = 0 ] && echo '1 passed in 0.01s' && exit\n\
    sed 's/^/FAILED a.py::/' $1\necho \"$n failed in 0.01s\"\nexit 1\n";

#[test]
fn a_step_that_did_not_run_is_not_called_good() {
    let check = "sh step.sh one && sh step.sh two";
    let b = bed(&[("step.sh", STEP), ("one", "old\n"), ("two", ""), ("readme", "")]);
    put(&b, "two", "new\n");
    let v = judge(&b, check);
    assert_eq!((v.call, &v.failed[..]), (Call::NoCall, &["a.py::old".to_string()][..]), "{v:?}");
    assert!(v.reason.contains("some tests may not have run"), "{}", v.reason);
    // Both stop at the same step, so what is new there is new.
    put(&b, "one", "old\nnew\n");
    let v = judge(&b, check);
    assert_eq!((v.call, &v.failed[..]), (Call::NoGood, &["a.py::new".to_string()][..]), "{v:?}");
    // The first step passes now, and what fails after it may have failed all along.
    put(&b, "one", "");
    put(&b, "two", "x\ny\n");
    assert_eq!(judge(&b, check).call, Call::NoCall);
    // A step without tests hides none.
    put(&b, "one", "old\n");
    assert_eq!(judge(&b, "echo eslint && sh step.sh one").call, Call::FailedBefore);
    let date = "date && sh step.sh one";
    assert_eq!(judge(&b, date).call, Call::FailedBefore);
    put(&b, "one", "old\nnew\n");
    let v = judge(&b, date);
    assert_eq!((v.call, &v.failed[..]), (Call::NoGood, &["a.py::new".to_string()][..]), "{v:?}");
}

#[test]
fn two_tests_of_one_name_are_two_failures() {
    // As Node reports it. The groups are no part of the name.
    let node = "n=$(cat code)\ni=0\nwhile [ $i -lt $n ]; do i=$((i+1)); echo \"not ok $i - works\"; echo '  ---'; \
        echo \"  location: '/w/a.test.js:$i:1'\"; echo '  ...'; done\necho \"# pass $((2-n))\"\necho \"# fail $n\"\nexit 1\n";
    let b = bed(&[("run.sh", node), ("code", "1\n"), ("readme", "")]);
    put(&b, "readme", "more");
    assert_eq!(judge(&b, "sh run.sh").call, Call::FailedBefore);
    put(&b, "code", "2\n");
    let v = judge(&b, "sh run.sh");
    assert_eq!((v.call, &v.failed[..]), (Call::NoGood, &["works".to_string()][..]), "{v:?}");
}

#[test]
fn two_tests_of_jest_with_one_name_are_named_and_counted() {
    // `adds` of the file is there three times.
    let jest = |n: usize, more: &str| {
        let bad = n + usize::from(!more.is_empty());
        let head = |name: &str| format!("  \u{25cf} {name}\n\n    expect(received).toBe(expected)\n\n");
        let more = if more.is_empty() { String::new() } else { head(more) };
        let sum = if bad == 0 { String::new() } else { format!("{bad} failed, ") };
        format!(
            "FAIL ./shop.test.js\n{}{more}Tests:       {sum}{} passed, 5 total\n",
            head("adds").repeat(n),
            5 - bad
        )
    };
    let adds = "./shop.test.js \u{203a} adds".to_string();
    let run = "cat said\n! grep -q ' failed' said\n";
    let case = |then: String, now: String| {
        let b = bed(&[("run.sh", run), ("said", &then), ("readme", "")]);
        put(&b, "said", &now);
        put(&b, "readme", "more");
        judge(&b, "sh run.sh")
    };
    let v = case(jest(0, ""), jest(2, ""));
    assert_eq!((v.call, v.failed), (Call::NoGood, vec![adds.clone()]), "{}", v.reason);
    // One more of the same name is a new break.
    let v = case(jest(2, ""), jest(3, ""));
    assert_eq!((v.call, v.failed), (Call::NoGood, vec![adds.clone()]), "{}", v.reason);
    let v = case(jest(2, ""), jest(2, "sends"));
    assert_eq!((v.call, v.failed), (Call::NoGood, vec!["./shop.test.js \u{203a} sends".into()]));
    // The same number can be others of that name.
    let v = case(jest(2, ""), jest(2, ""));
    assert_eq!((v.call, v.failed), (Call::NoCall, vec![adds]), "{}", v.reason);
    assert!(v.reason.contains("more than one test is called"), "{}", v.reason);
}

#[test]
fn a_harmless_change_is_never_no_good_in_a_project_that_failed_before() {
    for fails in [
        // No names, no number, not every name, the network, a broken build.
        "echo '3 failing'",
        "echo 'BUILD FAILED'",
        "echo 'FAILED a.py::b'; echo '2 failed in 0.1s'",
        "echo 'FAILED a.py::b'",
        "echo 'FAILED a.py::b'; echo '1 failed in 0.1s'; echo 'getaddrinfo ENOTFOUND example.com'",
        "echo 'a.go:3:5: undefined: x'",
    ] {
        let b = bed(&[("check.sh", &format!("{fails}\nexit 1\n")), ("a.py", "")]);
        put(&b, "a.py", "# a comment\n");
        let v = judge(&b, "sh check.sh");
        assert_eq!((v.call, v.passed_before), (Call::NoCall, None), "{fails}: {v:?}");
    }
}

#[test]
fn more_failures_than_before_are_no_good_also_without_names() {
    let b = bed(&[("check.sh", "echo '1 failed in 0.1s'\nexit 1\n")]);
    put(&b, "check.sh", "echo '2 failed in 0.1s'\nexit 1\n");
    let v = judge(&b, "sh check.sh");
    assert!(v.call == Call::NoGood && v.reason.contains("only 1 failed"), "{v:?}");
    // The tests ran there, and now nothing can run.
    put(&b, "check.sh", "echo 'a.go:3:5: undefined: x'\nexit 1\n");
    let b2 = bed(&[("check.sh", "echo '1 failed, 3 passed in 0.1s'\nexit 1\n")]);
    put(&b2, "check.sh", "echo 'a.go:3:5: undefined: x'\nexit 1\n");
    let v = judge(&b2, "sh check.sh");
    assert!(v.call == Call::NoGood && v.reason.contains("cannot be read or built"), "{v:?}");
}

#[test]
fn a_word_about_the_network_does_not_hide_a_broken_test() {
    let net = "echo 'Coveralls: getaddrinfo ENOTFOUND coveralls.io'";
    let b = bed(&[("check.sh", &format!("{net}\necho '3 passed in 0.1s'\n"))]);
    let broken = format!("echo 'FAILED a.py::new'\n{net}\necho '1 failed, 2 passed in 0.1s'\nexit 1\n");
    put(&b, "check.sh", &broken);
    let v = judge(&b, "sh check.sh");
    assert_eq!(
        (v.call, v.passed_before, &v.failed[..]),
        (Call::NoGood, Some(true), &["a.py::new".to_string()][..])
    );
    // Next to a test that failed there too, for a reason of its own.
    let old = format!("echo 'FAILED a.py::old'\n{net}\necho '1 failed, 2 passed in 0.1s'\nexit 1\n");
    let b = bed(&[("check.sh", &old)]);
    put(
        &b,
        "check.sh",
        &old.replace("a.py::old'", "a.py::old'\necho 'FAILED a.py::new'")
            .replace("1 failed, 2", "2 failed, 1"),
    );
    let v = judge(&b, "sh check.sh");
    assert_eq!((v.call, &v.failed[..]), (Call::NoGood, &["a.py::new".to_string()][..]), "{v:?}");
}

#[test]
fn a_file_that_does_not_load_hides_no_new_failure() {
    // Pytest runs nothing then, unless it is asked to go on. Here something in between leaves the word out.
    let stops = "echo '=== short test summary info ==='\necho 'ERROR test_old.py'\necho '!!!!! Interrupted: 1 error during collection !!!!!'\n\
                 echo '1 error in 0.10s'\nexit 2\n";
    let b = bed(&[("check.sh", stops), ("code", "good\n")]);
    put(&b, "code", "bad\n");
    let v = judge(&b, "sh check.sh");
    assert_eq!(v.call, Call::NoCall, "{v:?}");
    assert!(v.failed.iter().any(|f| f.contains("test_old.py")), "{v:?}");
}

#[test]
fn make_test_does_not_speak_for_the_tests_of_cmake() {
    needs!("python3");
    let make = "test:\n\t@echo '3 passed in 0.01s'\n";
    let b = bed(&[("Makefile", make), ("CMakeLists.txt", "project(a C)\n")]);
    assert_eq!(judge_with(&b, |_| {}).call, Call::Touchdown);
    put(&b, "CMakeLists.txt", "project(a C)\nif(TESTS)\n  ENABLE_TESTING()\nendif()\n");
    let v = judge_with(&b, |_| {});
    assert!(v.call == Call::NoCall && v.reason.contains("cmake -S . -B build"), "{v:?}");
    // Whoever names the check knows what it runs.
    assert_eq!(judge(&b, "make test").call, Call::Touchdown);
    put(&b, "Makefile", "test:\n\t@echo 'FAILED test_a.py::test_code'; echo '1 failed in 0.01s'; exit 1\n");
    assert_eq!(judge_with(&b, |_| {}).call, Call::NoGood);
}

#[test]
fn a_crash_in_the_middle_is_not_called_a_build_error() {
    let good = "echo \"Test Suite 'All tests' started\"\necho '2 passed in 0.01s'\n";
    let bad = "echo \"Test Suite 'All tests' started\"\necho 'a.swift:3: Fatal error: Index out of range'\n\
               echo 'error: Exited with unexpected signal code 5'\nexit 1\n";
    let b = bed(&[("check.sh", good)]);
    put(&b, "check.sh", bad);
    let v = judge(&b, "sh check.sh");
    assert!(!v.reason.contains("read or built"), "{v:?}");
}

#[test]
fn when_no_test_can_run_nothing_is_said_about_the_change() {
    needs!("python3");
    let b = pytest("test_a bad\ntest_b bad\n", "");
    put(&b, "code.txt", "x");
    let v = judge(&b, PY);
    assert!(v.call == Call::NoCall && v.reason.contains("no test passes there either"), "{v:?}");
    // One that passes shows that they do run.
    let b = pytest("test_a bad\ntest_b bad\ntest_c ok\n", "");
    put(&b, "code.txt", "x");
    assert_eq!(judge(&b, PY).call, Call::FailedBefore);
}

#[test]
fn a_name_lost_in_mixed_output_hides_no_new_failure() {
    // `dotnet test` runs the tests for two versions at once, and a line can land inside another one.
    // The counts are still right.
    let check = "[ \"$(cat code)\" = good ] && echo 'Passed!  - Failed: 0, Passed: 3, Skipped: 0, Total: 3, Duration: 1 s' && exit\n\
                 if [ -e whole ]; then echo '  Failed A.B.X [1 ms]'; else echo '  Failed [xUnit] A.B.X'; fi\n\
                 echo '  Failed A.B.Y [1 ms]'\n\
                 echo 'Failed!  - Failed: 2, Passed: 1, Skipped: 0, Total: 3, Duration: 1 s'\nexit 1\n";
    for whole in [true, false] {
        let b = bed(&[("check.sh", check), (".gitignore", "whole\n"), ("code", "good\n")]);
        put(&b, "code", "bad\n");
        if whole {
            put(&b, "whole", "");
        }
        let v = judge(&b, "sh check.sh");
        assert_eq!((v.call, v.passed_before), (Call::NoGood, Some(true)), "{v:?}");
    }
}

#[test]
fn a_count_from_broken_output_accuses_nobody() {
    // At the commit the summary of one of two versions got lost, so half of the failures seem to be new.
    let sum =
        |n: u32| format!("echo 'Failed!  - Failed: {n}, Passed: 5, Skipped: 0, Total: 9, Duration: 1 s'\n");
    let names = "echo '  Failed A.B.X [1 ms]'\necho '  Failed A.B.Y [1 ms]'\n";
    let b = bed(&[("check.sh", &format!("{names}{}exit 1\n", sum(1)))]);
    put(&b, "check.sh", &format!("{names}{}exit 1\n", sum(2)));
    let v = judge(&b, "sh check.sh");
    assert_eq!(v.call, Call::NoCall, "{v:?}");
}

/// A test in Rust that something outside it stops, as far as anybody can see.
fn stopped_test(name: &str) -> String {
    format!("#[test]\nfn {name}() {{\n    panic!(\"open .env: Operation not permitted\");\n}}\n")
}

#[test]
fn what_the_sandbox_may_have_stopped_is_a_hint_and_never_an_excuse() {
    let hints = |v: &Verdict| {
        v.notes.iter().filter(|n| n.contains(" may fail only because of ")).cloned().collect::<Vec<_>>()
    };
    let first = rust_test("steady", true) + &rust_test("old", false);
    let b = bed(&[
        ("Cargo.toml", &crate_of("app")),
        (".gitignore", "target\nCargo.lock\n"),
        ("src/lib.rs", &(first.clone() + &rust_test("before", true))),
    ]);
    // Only the one that says so itself gets the hint.
    let code =
        first.clone() + &rust_test("before", true) + &stopped_test("closed") + &rust_test("wrong", false);
    put(&b, "src/lib.rs", &code);
    let v = judge_with(&b, |_| {});
    assert_eq!((v.call, v.failed.len(), v.failed_before.len()), (Call::NoGood, 2, 1), "{v:?}");
    let all = hints(&v);
    assert!(all.len() == 1 && all[0].starts_with("`closed` may fail"), "{v:?}");
    assert!(all[0].contains("Operation not permitted. To know, run it yourself: cargo test"), "{v:?}");
    // This one passed there. The code may do something new that is not allowed here, or be wrong.
    put(&b, "src/lib.rs", &(first + &stopped_test("before")));
    let v = judge_with(&b, |_| {});
    assert_eq!((v.call, v.passed_before, hints(&v).len()), (Call::NoGood, Some(true), 1), "{v:?}");
}

#[test]
fn a_line_that_belongs_to_nobody_is_said_about_all_of_them() {
    let b = bed(&[("check.sh", "echo 'FAILED a.py::old'\necho '1 failed, 2 passed in 0.1s'\nexit 1\n")]);
    let new = "echo 'FAILED a.py::old'\necho 'FAILED a.py::x'\necho 'FAILED a.py::y'\necho 'open: Permission denied'\n\
               echo '3 failed, 2 passed in 0.1s'\nexit 1\n";
    put(&b, "check.sh", new);
    let v = judge(&b, "sh check.sh");
    assert_eq!((v.call, v.failed.len(), v.notes.len()), (Call::NoGood, 2, 1), "{v:?}");
    assert!(v.notes[0].starts_with("Some of these (2) may fail"), "{v:?}");
}

/// As Jest prints it. The name of a test made with `each` is not in the code, so it looks like a new one.
#[test]
fn an_old_test_made_with_each_that_breaks_stays_no_good() {
    let run = "if grep -q bad app.js; then echo 'FAIL ./first.test.js'; echo '  \u{25cf} adds 2 and 2'; echo\n\
               echo '    EPERM: operation not permitted'; echo; echo 'Tests:       1 failed, 1 passed, 2 total'; exit 1; fi\n\
               echo 'Tests:       2 passed, 2 total'\n";
    let test = "test.each([[2, 2]])('adds %i and %i', (a, b) => expect(app.add(a, b)).toBe(4))\n";
    let b = bed(&[("run.sh", run), ("app.js", "good\n"), ("first.test.js", test)]);
    put(&b, "app.js", "bad\n");
    // Only the code changed. The note is there, and the verdict stays.
    let v = judge(&b, "sh run.sh");
    assert_eq!((v.call, v.notes.len()), (Call::NoGood, 1), "{v:?}");
    assert!(v.notes[0].contains("adds 2 and 2` may fail only because of"), "{v:?}");
    put(&b, "fresh.test.js", "test('new', () => {})\n");
    let v = judge(&b, "sh run.sh");
    assert_eq!((v.call, v.passed_before), (Call::NoGood, Some(true)), "{v:?}");
    assert_eq!(v.failed, ["./first.test.js \u{203a} adds 2 and 2"]);
}

/// A project whose `npm test` runs these steps. Needs npm and a sandbox, and says so if there is none.
fn steps_of(script: &str, files: &[(&str, &str)]) -> Option<Bed> {
    if !std::process::Command::new("npm").arg("-v").output().is_ok_and(|o| o.status.success()) {
        eprintln!("not tested: npm is not installed");
        return None;
    }
    let package = format!("{{\"name\":\"app\",\"scripts\":{{\"test\":\"{script}\"}}}}");
    let look = "[ -s dirty ] || exit 0\necho 'a.js is not tidy'\nexit 1\n";
    let mut all = vec![("package.json", package.as_str()), ("step.sh", STEP), ("look.sh", look)];
    all.extend(files);
    let b = bed(&all);
    put(&b, "readme", "more");
    let v = judge(&b, "true");
    if !v.boxed {
        eprintln!("not tested: no sandbox");
    }
    v.boxed.then_some(b)
}

const THREE: &str = "sh look.sh && sh step.sh one && sh step.sh two";

#[test]
fn a_step_that_fails_hides_nothing_new_in_the_next_ones() {
    let Some(b) = steps_of(THREE, &[("dirty", "x"), ("one", ""), ("two", "old\n")]) else { return };
    // The first step failed all along without naming anything. Nobody can say more.
    let v = judge(&b, "npm test");
    assert_eq!((v.call, v.failed.len()), (Call::NoCall, 0), "{v:?}");
    assert_eq!(v.failed_before, ["a.py::old"], "{v:?}");
    // Now something breaks behind it.
    put(&b, "one", "new\n");
    let before = everything(&b.project);
    let v = judge(&b, "npm test");
    assert_eq!((v.call, &v.failed[..]), (Call::NoGood, &["a.py::new".to_string()][..]), "{v:?}");
    assert!(v.reason.starts_with("In `sh step.sh one`: "), "{}", v.reason);
    assert_eq!((v.failed_before.len(), v.check.as_deref()), (1, Some("npm test")), "{v:?}");
    assert_same(everything(&b.project), before);
}

#[test]
fn steps_with_only_old_failures_failed_before() {
    let Some(b) = steps_of(THREE, &[("dirty", ""), ("one", "a\n"), ("two", "b\n")]) else { return };
    let v = judge(&b, "npm test");
    assert_eq!((v.call, v.failed_before.len()), (Call::FailedBefore, 2), "{v:?}");
    // The first step breaks: it passed there.
    put(&b, "dirty", "x");
    let v = judge(&b, "npm test");
    assert!(v.call == Call::NoGood && v.reason.contains("In `sh look.sh`"), "{v:?}");
}

#[test]
fn a_script_that_is_no_plain_chain_stays_whole() {
    let script = "cd . && sh step.sh one && sh step.sh two";
    let Some(b) = steps_of(script, &[("one", "old\n"), ("two", "")]) else { return };
    put(&b, "two", "new\n");
    let v = judge(&b, "npm test");
    assert!(v.call == Call::NoCall && v.reason.contains("some tests may not have run"), "{v:?}");
    // Another script than at the commit has other steps.
    let Some(b) = steps_of("sh step.sh one && sh step.sh two", &[("one", "old\n"), ("two", "")]) else {
        return;
    };
    let other = "{\"name\":\"app\",\"scripts\":{\"test\":\"sh step.sh one && sh step.sh two && true\"}}";
    put(&b, "package.json", other);
    put(&b, "two", "new\n");
    assert_eq!(judge(&b, "npm test").call, Call::NoCall);
}

/// A step before the tests that cannot work here, so that no test ever runs. It once said only `NO CALL`.
#[test]
fn when_a_step_before_the_tests_fails_it_names_the_check_without_it() {
    needs!("node");
    let node = "const test = require('node:test');\nconst assert = require('assert');\n\
                test('adds', () => assert.equal(require('./add.js')(1, 2), 3));\n";
    let package =
        r#"{"name":"app","scripts":{"pretest":"sh hook.sh >/dev/null 2>&1","test":"node --test a.test.js"}}"#;
    let add = "module.exports = (a, b) => a + b;\n";
    let Some(b) = steps_of(
        "true",
        &[("a.test.js", node), ("add.js", add), ("hook.sh", "[ -s works ]\n"), ("works", "")],
    ) else {
        return;
    };
    put(&b, "package.json", package);
    commit(&b, "hook");
    put(&b, "add.js", &format!("{add}// more\n"));
    let v = judge(&b, "npm test");
    assert_eq!((v.call, v.failed.len()), (Call::NoCall, 0), "{v:?}");
    assert!(v.reason.ends_with("they test the old build: touchdown check 'node --test a.test.js'"), "{v:?}");
    // What it names gives a verdict, also a bad one.
    assert_eq!(judge(&b, "node --test a.test.js").call, Call::Touchdown);
    put(&b, "add.js", &add.replace('+', "*"));
    let v = judge(&b, "node --test a.test.js");
    assert_eq!((v.call, &v.failed[..]), (Call::NoGood, &["a.test.js › adds".to_string()][..]), "{v:?}");
    // A break stays one when the step works, and when it is the step that broke.
    put(&b, "works", "yes");
    commit(&b, "works");
    put(&b, "add.js", add);
    commit(&b, "right");
    put(&b, "add.js", &add.replace('+', "*"));
    let v = judge(&b, "npm test");
    assert_eq!((v.call, &v.failed[..]), (Call::NoGood, &["a.test.js › adds".to_string()][..]), "{v:?}");
    put(&b, "works", "");
    let v = judge(&b, "npm test");
    assert!(v.call == Call::NoGood && !v.reason.contains("touchdown check"), "{v:?}");
}

/// Prints what Jest does: one old failure, then what the file `said` holds.
const COVER: &str = "echo 'FAIL a.test.js'\necho '  \u{25cf} all \u{203a} old'\ncat said\n\
    echo 'Tests:       1 failed, 4 passed, 5 total'\nexit 1\n";
const TABLE: &str = "All files |  99.95 |  100 |  100 |  99.95 |\n";

fn missed(what: &str, now: &str) -> String {
    format!("Jest: \"global\" coverage threshold for {what} (100%) not met: {now}%\n")
}

#[test]
fn a_coverage_limit_that_is_missed_now_is_no_old_failure() {
    let said = |then: &str, now: &str, check: &str| {
        let b = bed(&[("run.sh", COVER), ("said", then), ("ok.sh", "echo '1 passed in 0.01s'\n")]);
        put(&b, "said", now);
        judge(&b, check)
    };
    let one = "sh run.sh";
    let line = missed("lines", "99.95");
    // Coverage was measured there, and nothing was missed.
    let v = said(TABLE, &format!("{TABLE}{line}"), one);
    assert_eq!((v.call, v.failed.len(), v.failed_before.len()), (Call::NoGood, 0, 1), "{v:?}");
    assert!(v.reason.contains("coverage") && v.reason.contains(line.trim()), "{v:?}");
    // Nobody can see whether it was measured there.
    let v = said("", &line, one);
    assert_eq!((v.call, v.failed.len()), (Call::NoCall, 1), "{v:?}");
    assert!(v.reason.contains("coverage"), "{v:?}");
    // It was missed there too, so it is as old as the test.
    let v = said(&missed("lines", "98"), &line, one);
    assert_eq!((v.call, v.failed_before.len()), (Call::FailedBefore, 1), "{v:?}");
    // But not when another limit is missed now.
    let v = said(&line, &format!("{line}{}", missed("functions", "99")), one);
    assert!(v.call == Call::NoGood && v.reason.contains("functions"), "{v:?}");
    // With several steps nobody knows which of them measured.
    let v = said(TABLE, &format!("{TABLE}{line}"), "sh ok.sh && sh run.sh");
    assert!(v.call == Call::NoCall && v.reason.contains("coverage"), "{v:?}");
    assert_eq!(said(TABLE, &format!("{TABLE}\n"), one).call, Call::FailedBefore);
}

/// A test that prints the words of a missed limit must not turn an old failure into a new one.
#[test]
fn a_test_can_print_the_words_of_a_missed_limit() {
    let line = missed("lines", "12");
    for (then, now) in [
        // In Vitest, and as `console.log` looks in Jest.
        (TABLE.into(), format!("stdout | a.test.js > ok\n{line}\n Test Files  1 failed (1)\n")),
        (TABLE.into(), format!("  \u{25cf} Console\n\n    console.log\n      {line}\n")),
        (String::new(), format!("{line}PASS b.test.js\n")),
    ] {
        let b = bed(&[("run.sh", COVER), ("said", &then)]);
        put(&b, "said", &now);
        let v = judge(&b, "sh run.sh");
        assert_eq!((v.call, v.failed.len()), (Call::NoCall, 1), "{now}: {v:?}");
        assert!(v.reason.contains("a test may have printed that"), "{v:?}");
    }
    // The same words at the commit do not excuse a limit that is really missed now.
    let b = bed(&[("run.sh", COVER), ("said", &format!("{line}PASS b.test.js\n{TABLE}"))]);
    put(&b, "said", &format!("{TABLE}{line}"));
    assert_eq!(judge(&b, "sh run.sh").call, Call::NoGood);
}

/// The errors as Vitest shows them, and its summary with `failed` tests and two that pass.
fn vitest(failed: &str, errors: &[&str]) -> String {
    let mut s = String::new();
    if !failed.is_empty() {
        s += &format!(" FAIL  a.test.js > {failed}\n\n");
    }
    if !errors.is_empty() {
        s += "\u{23af}\u{23af} Unhandled Errors \u{23af}\u{23af}\n\nVitest caught some during the test run.\n\n";
        for e in errors {
            s += &format!(
                "\u{23af}\u{23af} Uncaught Exception \u{23af}\u{23af}\n{e}\n \u{276f} go a.js:1:9\n\n"
            );
            s += "This error originated in \"a.test.js\" test file. It doesn't mean\n";
        }
        s += "\u{23af}\u{23af}\u{23af}\u{23af}\n\n";
    }
    let (files, tests) = if failed.is_empty() { ("1 passed", "") } else { ("1 failed", "1 failed | ") };
    s += &format!(" Test Files  {files} (1)\n      Tests  {tests}2 passed (3)\n");
    match errors.len() {
        0 => s,
        n => s + &format!("     Errors  {n} error{}\n", if n == 1 { "" } else { "s" }),
    }
}

/// Jest's summary with `failed` tests and obsolete snapshots.
fn jest(failed: &str, unused: &[&str]) -> String {
    let mut s = String::new();
    if !failed.is_empty() {
        s += &format!("FAIL a.test.js\n  \u{25cf} all \u{203a} {failed}\n\n");
    }
    let n = unused.len();
    if n > 0 {
        // Below the file, and again in the summary.
        s += &format!("PASS a.test.js\n \u{203a} {n} snapshot obsolete.\n");
        unused.iter().for_each(|u| s += &format!("   \u{2022} {u}\n"));
        s += &format!(
            "Snapshot Summary\n \u{203a} {n} snapshot obsolete from 1 test suite. To remove it, x.\n"
        );
        s += "   \u{21b3} a.test.js\n";
        unused.iter().for_each(|u| s += &format!("       \u{2022} {u}\n"));
    }
    let tests = if failed.is_empty() { "" } else { "1 failed, " };
    let gone = if n > 0 { format!("{n} obsolete, ") } else { String::new() };
    s + &format!(
        "\nTest Suites: 1 total\nTests:       {tests}4 passed, 5 total\nSnapshots:   {gone}1 passed, 1 total\n"
    )
}

/// The run fails although no test does, and an old failure must not hide that.
#[test]
fn what_fails_outside_of_the_tests_is_seen() {
    let run = "cat said\n! grep -Eq ' failed|Errors|obsolete' said\n";
    let said = |then: String, now: String| {
        let b = bed(&[("run.sh", run), ("said", &then), ("other", "1")]);
        put(&b, "said", &now);
        put(&b, "other", "2");
        judge(&b, "sh run.sh")
    };
    for f in [vitest as fn(&str, &[&str]) -> String, jest] {
        let (one, two) = ("TypeError: boom", "shows the page 1");
        // New, alone and next to an old failure.
        let v = said(f("", &[]), f("", &[one]));
        assert_eq!((v.call, v.passed_before), (Call::NoGood, Some(true)), "{v:?}");
        assert!(v.reason.contains(one), "{v:?}");
        let v = said(f("old", &[]), f("old", &[one]));
        assert_eq!((v.call, v.failed.len(), v.failed_before.len()), (Call::NoGood, 0, 1), "{v:?}");
        assert!(v.reason.contains(one), "{v:?}");
        // One more, also when no test fails.
        for old in ["", "old"] {
            let v = said(f(old, &[one]), f(old, &[one, two]));
            assert!(v.call == Call::NoGood && v.reason.contains(two), "{v:?}");
        }
        // It was there before.
        assert_eq!(said(f("old", &[one]), f("old", &[one])).call, Call::FailedBefore);
        assert_eq!(said(f("", &[one]), f("", &[one])).call, Call::NoCall);
        assert_eq!(said(f("old", &[one]), f("old", &[])).call, Call::FailedBefore);
        // It does not hide a test that fails now.
        let v = said(f("", &[one]), f("fresh", &[one]));
        assert_eq!((v.call, v.failed.len()), (Call::NoGood, 1), "{v:?}");
    }
    // Another error can be the old one in other words. The name of a snapshot is exact.
    let v = said(vitest("old", &["Error: at 12:01"]), vitest("old", &["Error: at 12:02"]));
    assert!(v.call == Call::NoCall && v.reason.contains("unhandled error"), "{v:?}");
    assert_eq!(said(jest("old", &["a 1"]), jest("old", &["b 1"])).call, Call::NoGood);
}

#[test]
fn an_error_that_comes_only_sometimes_accuses_nobody() {
    // Only in the user's folder, or only in the copy.
    for (here, copy) in [("yes", "no"), ("no", "yes")] {
        let run = format!("case $PWD in *touchdown-ref-*) cat {copy};; *) cat {here};; esac\nexit 1\n");
        let b = bed(&[("run.sh", &run), ("no", &vitest("old", &[])), ("yes", &vitest("old", &[]))]);
        put(&b, "yes", &vitest("old", &["Error: x"]));
        let v = judge(&b, "sh run.sh");
        assert!(v.call == Call::NoCall && v.reason.contains("only sometimes"), "{here}: {v:?}");
    }
}

#[test]
fn where_tests_cannot_be_compared_coverage_accuses_nobody() {
    // At the commit no test passes, so that run is no measure for anything.
    let run = "echo 'FAILED a.py::x'\necho 'FAILED a.py::y'\ncat said\necho '2 failed in 0.10s'\nexit 1\n";
    let good = "Required test coverage of 95% reached. Total coverage: 97.00%\n";
    let b = bed(&[("run.sh", run), ("said", good)]);
    put(&b, "other", "x");
    assert_eq!(judge(&b, "sh run.sh").call, Call::NoCall);
    put(&b, "said", "FAIL Required test coverage of 95% not reached. Total coverage: 90.00%\n");
    let v = judge(&b, "sh run.sh");
    assert_eq!(v.call, Call::NoCall, "{v:?}");
    assert!(v.reason.contains(", and a limit for coverage is missed now (FAIL Required"), "{v:?}");
}

#[test]
fn a_check_that_fails_only_for_coverage_says_so() {
    let run = "echo 'Tests:       5 passed, 5 total'\ncat said\n! grep -q 'not met' said\n";
    let b = bed(&[("run.sh", run), ("said", TABLE)]);
    put(&b, "said", &missed("lines", "99.95"));
    let v = judge(&b, "sh run.sh");
    assert_eq!((v.call, v.passed_before), (Call::NoGood, Some(true)), "{v:?}");
    assert!(v.reason.contains("coverage threshold for lines"), "{v:?}");
}

/// The copies have no `data`, so the test fails in both of them, just as it does in the user's folder. But
/// there the change broke it. The same failure in the copy does not show that the file is not needed.
#[test]
fn the_same_failure_without_an_ignored_file_proves_nothing() {
    let run = "if [ -e data ] && grep -q good code; then echo '5 passed in 0.1s'; exit; fi\n\
               echo 'FAILED a.py::reads'\necho '1 failed, 4 passed in 0.1s'\nexit 1\n";
    let b = bed(&[("run.sh", run), ("code", "good\n"), (".gitignore", "data\n")]);
    put(&b, "data", "1");
    assert_eq!(judge(&b, "sh run.sh").call, Call::Touchdown);
    put(&b, "code", "bad\n");
    let v = judge(&b, "sh run.sh");
    assert_eq!(v.call, Call::NoCall, "{v:?}");
}

/// The test gets `build/schema.json` from the internet if it is missing. Without internet it writes an empty one, and
/// then it fails in every copy, also in a second run there. The change broke the same test in another way.
#[test]
fn a_file_that_the_check_writes_only_when_it_is_missing_leaves_a_doubt() {
    needs!("python3");
    let run = "import os\nos.makedirs('build', exist_ok=True)\n\
               if not os.path.exists('build/schema.json'): open('build/schema.json', 'w').write('{}')\n\
               good = 'a' in open('build/schema.json').read() and 'good' in open('app').read()\n\
               print('3 passed in 0.1s' if good else 'FAILED test_a.py::app - broken\\n1 failed, 2 passed in 0.1s')\n\
               raise SystemExit(not good)\n";
    let b = bed(&[("run.py", run), ("app", "good\n"), (".gitignore", "build/\n")]);
    put(&b, "build/schema.json", "{\"a\": 1}");
    assert_eq!(judge(&b, "python3 -B run.py").call, Call::Touchdown);
    put(&b, "app", "bad\n");
    let v = judge(&b, "python3 -B run.py");
    assert_eq!((v.call, v.failed_before.len()), (Call::NoCall, 0), "{v:?}");
    assert!(v.reason.contains("the tests may need `build/`"), "{}", v.reason);
}

/// A package whose build wrote `_version.py`, which git ignores. Without it no test can start.
fn with_version(check: &str) -> Bed {
    let run = "import sys\nsys.path.insert(0, 'src')\n\
               try:\n    from shop import add\n\
               except ImportError:\n    print('=== short test summary info ===\\nERROR test_shop.py - no version'); print('1 error in 0.1s'); sys.exit(1)\n\
               bad = ['old'] * ('old' in open('tests').read()) + ['adds'] * (add(1, 2) != 3)\n\
               for b in bad: print(f'FAILED test_shop.py::{b} - broken')\n\
               print(f'{len(bad)} failed, {3 - len(bad)} passed in 0.1s' if bad else '3 passed in 0.1s')\nsys.exit(bool(bad))\n";
    let b = bed(&[
        ("run.py", run),
        ("tests", "adds\n"),
        ("src/shop/__init__.py", "from ._version import plus\ndef add(a, b): return a + b * plus\n"),
        ("ok.sh", ""),
        ("package.json", "{\"scripts\": {\"test\": \"sh ok.sh && python3 -B run.py\"}}"),
        (".gitignore", "_version.py\n.env\n"),
    ]);
    put(&b, "src/shop/_version.py", "plus = 1\n");
    // The checks with the file, before anything changes.
    assert_eq!(judge(&b, check).call, Call::Touchdown);
    b
}

const SHOP_CHECKS: [&str; 2] = ["python3 -B run.py", "npm test"];

#[test]
fn a_break_is_seen_next_to_code_that_git_ignores() {
    needs!("python3");
    needs!("npm");
    let code = "from ._version import plus\ndef add(a, b): return a - b * plus\n";
    let adds = "test_shop.py::adds".to_string();
    for check in SHOP_CHECKS {
        let b = with_version(check);
        let version = everything(&b.project.join("src"));
        put(&b, "src/shop/__init__.py", code);
        let v = judge(&b, check);
        assert_eq!((v.call, v.passed_before), (Call::NoGood, Some(true)), "{v:?}");
        assert_eq!(v.failed, [&*adds]);
        assert_eq!(b.read("src/shop/_version.py"), "plus = 1\n");
        assert_eq!(everything(&b.project.join("src")).len(), version.len());
        // Next to an old failure, too.
        put(&b, "src/shop/__init__.py", &code.replace("a - b", "a + b"));
        put(&b, "tests", "adds old\n");
        commit(&b, "old");
        put(&b, "src/shop/__init__.py", code);
        let v = judge(&b, check);
        assert_eq!((v.call, &v.failed[..]), (Call::NoGood, &[adds.clone()][..]), "{v:?}");
        // It failed there too, but the ignored file could be the reason for that.
        assert!(v.failed_before.is_empty(), "{v:?}");
        assert!(v.notes.iter().any(|n| n.contains("since when these fail: test_shop.py::old. ")), "{v:?}");
        assert!(v.notes.iter().any(|n| n.contains("If that is generated, generate it again")), "{v:?}");
    }
}

/// Both copies get the same file, so a break in the file itself fails in both and would look old.
#[test]
fn a_break_in_code_that_git_ignores_is_never_called_old() {
    needs!("python3");
    needs!("npm");
    for check in SHOP_CHECKS {
        let b = with_version(check);
        put(&b, "src/shop/_version.py", "plus = 2\n");
        put(&b, "ok.sh", "# a comment\n");
        let v = judge(&b, check);
        assert_eq!((v.call, v.failed_before.len()), (Call::NoCall, 0), "{v:?}");
        assert!(v.reason.contains("the tests may need `src/shop/_version.py`"), "{v:?}");
        // Also when it is older than the commit, because the harmless part of the work was committed.
        std::thread::sleep(std::time::Duration::from_secs(2));
        git(&b.project, &["add", "-A"]);
        commit_at(&b, "a comment", 0);
        put(&b, "ok.sh", "# another comment\n");
        let v = judge(&b, check);
        assert_eq!((v.call, v.failed_before.len()), (Call::NoCall, 0), "{v:?}");
    }
}

/// Nobody can see why a test fails in both copies, so an old failure stays without a verdict.
#[test]
fn an_old_failure_next_to_code_that_git_ignores_is_no_call() {
    needs!("python3");
    needs!("npm");
    for check in SHOP_CHECKS {
        let b = with_version(check);
        put(&b, "tests", "adds old\n");
        git(&b.project, &["add", "-A"]);
        // The file is older than this commit. Git keeps no parts of a second.
        std::thread::sleep(std::time::Duration::from_secs(2));
        commit_at(&b, "old", 0);
        put(&b, "ok.sh", "# a comment\n");
        let v = judge(&b, check);
        assert_eq!((v.call, v.failed_before.len()), (Call::NoCall, 0), "{v:?}");
        assert!(v.reason.contains("the tests may need `src/shop/_version.py`"), "{v:?}");
    }
}

/// The ignored file leads to the user's own folder, which the sandbox closes to a copy. So the test fails in both
/// copies, but not because of what broke it.
#[test]
fn a_generated_file_that_leads_to_the_project_makes_no_failure_old() {
    needs!("python3");
    let run = "import gen, app\nbad = ['app'] * (app.value() != gen.want()) + ['more'] * (app.more() != 1)\n\
               for b in bad: print(f'FAILED test_a.py::{b} - broken')\n\
               print(f'{len(bad)} failed, {3 - len(bad)} passed in 0.1s' if bad else '3 passed in 0.1s')\nraise SystemExit(bool(bad))\n";
    let app = "def value(): return 3\ndef more(): return 1\n";
    let b = bed(&[("run.py", run), ("app.py", app), ("data.txt", "3\n"), (".gitignore", "gen.py\n")]);
    let root = b.project.canonicalize().unwrap().display().to_string();
    // In pieces, because the long names of temporary folders look like a key, and then the file stays behind.
    let root: Vec<String> = root.chars().collect::<Vec<_>>().chunks(9).map(|c| c.iter().collect()).collect();
    put(
        &b,
        "gen.py",
        &format!(
            "R = ''.join({root:?})\ndef want():\n    try: return int(open(R + '/data.txt').read())\n    except OSError: return 0\n"
        ),
    );
    std::thread::sleep(std::time::Duration::from_secs(2));
    commit_at(&b, "later than gen.py", 0);
    let check = "python3 -B run.py";
    assert_eq!(judge(&b, check).call, Call::Touchdown);
    for (file, text) in [("app.py", app.replace('3', "4")), ("data.txt", "5\n".into())] {
        put(&b, file, &text);
        let v = judge(&b, check);
        assert!(v.call != Call::FailedBefore && v.failed_before.is_empty(), "{file}: {v:?}");
        assert!(!v.boxed || v.call == Call::NoCall, "{file}: {v:?}");
        git(&b.project, &["checkout", "-q", "."]);
    }
    // What passes there with the same file, and fails now, is broken. With 0, a copy gives the right answer too.
    let app = app.replace('3', "0");
    put(&b, "app.py", &app);
    put(&b, "data.txt", "0\n");
    commit(&b, "zero");
    put(&b, "app.py", &app.replace('1', "2"));
    let v = judge(&b, check);
    assert_eq!((v.call, &v.failed[..]), (Call::NoGood, &["test_a.py::more".to_string()][..]), "{v:?}");
    assert!(v.failed_before.is_empty(), "{v:?}");
}

/// Another clock was wrong when the commit was made. Then every file looks older than it, also one that git does
/// not know and that was changed since.
#[test]
fn a_commit_from_the_future_shows_nothing_about_the_age_of_a_file() {
    needs!("python3");
    let run = "good = open('plus').read() == '1'\n\
               print('3 passed in 0.1s' if good else 'FAILED test_a.py::plus - broken\\n1 failed, 2 passed in 0.1s')\n\
               raise SystemExit(not good)\n";
    let b = bed(&[("run.py", run), ("readme", "")]);
    commit_at(&b, "from tomorrow", 24 * 3600);
    put(&b, "plus", "2");
    put(&b, "readme", "more");
    let v = judge(&b, "python3 -B run.py");
    assert_eq!((v.call, v.failed_before.len()), (Call::NoCall, 0), "{v:?}");
}

/// `version` breaks because of the ignored file, so it fails in both copies. Only `adds` is known to be new.
#[test]
fn what_an_ignored_file_can_have_broken_is_not_called_old_next_to_a_break() {
    needs!("python3");
    needs!("npm");
    for check in SHOP_CHECKS {
        let b = with_version(check);
        let run = b.read("run.py");
        let run = run.replace("bad = ", "import shop._version as v\nbad = ['version'] * (v.plus != 1) + ");
        put(&b, "run.py", &run);
        let code = "from ._version import plus\ndef add(a, b): return a + b\n";
        put(&b, "src/shop/__init__.py", code);
        commit(&b, "one more test");
        put(&b, "src/shop/_version.py", "plus = 2\n");
        put(&b, "src/shop/__init__.py", &code.replace("a + b", "a - b"));
        let v = judge(&b, check);
        assert_eq!((v.call, &v.failed[..]), (Call::NoGood, &["test_shop.py::adds".to_string()][..]), "{v:?}");
        assert!(v.failed_before.is_empty() && !v.reason.contains("there too"), "{v:?}");
        let note = "We cannot tell since when these fail: test_shop.py::version. They may need `src/shop/_version.py`, which git ignores";
        assert!(v.notes.iter().any(|n| n.contains(note)), "{v:?}");
    }
}

#[test]
fn a_file_that_may_hold_a_secret_stays_out_of_the_copies_and_is_named() {
    needs!("python3");
    let key = format!("plus = 1\nk = 'sk-{}'\n", "a1B2".repeat(8));
    for (name, text) in [
        ("_secrets", "plus = 1\n"),
        ("mySecrets", "plus = 1\n"),
        ("dbPassword", "plus = 1\n"),
        ("_version", key.as_str()),
        ("_version", "plus = 1\nc = {\"PASSWORD\": \"hunter2\"}\n"),
        ("_version", "plus = 1\ndb = 'postgres://user:pass@host/db'\n"),
        ("_version", "plus = 1\nsmtp_pass = \"x1\"\n"),
    ] {
        let b = with_version(SHOP_CHECKS[0]);
        put(&b, ".gitignore", &format!("{name}.py\n"));
        let code = b.read("src/shop/__init__.py").replace("_version", name);
        put(&b, "src/shop/__init__.py", &code);
        fs::remove_file(b.project.join("src/shop/_version.py")).unwrap();
        commit(&b, "other name");
        put(&b, &format!("src/shop/{name}.py"), text);
        put(&b, "src/shop/__init__.py", &code.replace("a + b", "a - b"));
        let v = judge(&b, SHOP_CHECKS[0]);
        assert_eq!(v.call, Call::NoCall, "{v:?}");
        let lacks = format!("The copy lacks `src/shop/{name}.py`, which git ignores");
        assert!(v.reason.contains("behave differently") && v.reason.contains(&lacks), "{}", v.reason);
    }
}

#[test]
fn no_path_of_a_copy_is_shown() {
    let run = "cat table\n[ -s table ] || echo \"ERROR: Coverage for lines (50%) does not meet threshold (90%) for $PWD/src/a.js\"\n\
               echo 'FAILED a.py::old'\necho '1 failed, 4 passed in 0.1s'\nexit 1\n";
    let b = bed(&[("run.sh", run), ("table", TABLE)]);
    put(&b, "table", "");
    let v = judge(&b, "sh run.sh");
    assert_eq!(v.call, Call::NoGood, "{v:?}");
    let path = b.project.canonicalize().unwrap().join("src/a.js");
    assert!(v.reason.contains(&format!("for {}", path.display())), "{v:?}");
    // Nor in the lines of the output.
    let build = "echo \"error: $PWD/b.c is broken\"\nexit 1\n";
    let b = bed(&[("run.sh", build), ("a", "")]);
    put(&b, "a", "1");
    let v = judge(&b, "sh run.sh");
    assert!(!v.output.is_empty() && !format!("{v:?}").contains("touchdown-ref-"), "{v:?}");
}

/// The run writes the report, and the next run has a test that reads it. In a copy the report is missing, or it
/// is the one that the change made worse. Either way the test fails there, although it passed at the commit.
#[test]
fn a_test_that_reads_the_last_report_is_never_called_an_old_failure() {
    // `reads` wants full coverage in the report of the run before. `old` fails all along.
    let pytest = r#"import os, sys
want = [a.split("::")[1] for a in sys.argv if "::" in a] or ["old", "reads", "fine"]
code = open("code").read()
last = open("coverage.xml").read() if os.path.exists("coverage.xml") else ""
bad = [t for t in want if t == "old" or t == "reads" and ("100" not in last or "lost" in code)]
open("coverage.xml", "w").write(code)
for b in bad:
    print(f"FAILED test_a.py::{b} - broken")
good = len(want) - len(bad)
print(f"{len(bad)} failed" + (f", {good} passed" if good else "") + " in 0.01s" if bad else f"{good} passed in 0.01s")
sys.exit(1 if bad else 0)
"#;
    for worse in ["100 lost\n", "99\n"] {
        let b = bed(&[("pytest.py", pytest), ("code", "100\n"), (".gitignore", "coverage.xml\n")]);
        put(&b, "coverage.xml", "100\n");
        // The change breaks the test, or takes away coverage, which the run after that shows.
        put(&b, "code", worse);
        judge(&b, PY);
        let v = judge(&b, PY);
        assert_ne!(v.call, Call::FailedBefore, "{worse}: {v:?}");
    }
}

/// A check whose test `luck` follows a plan and not chance: `x` fails and `.` passes, one letter for each run of
/// the code before the change and of the code with it. The last letter counts for all runs after it. `real`
/// fails when the code says `bad`.
fn planned(before: &str, after: &str, code: &str, names: bool) -> Bed {
    let b = bed(&[("run.sh", ""), ("code", "old\n"), ("ok.sh", "echo ok\n")]);
    let dir = b.dir.canonicalize().unwrap().join("plan");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("old"), before).unwrap();
    fs::write(dir.join("new"), after).unwrap();
    let say = |name: &str| if names { format!("echo 'FAILED a.py::{name}'") } else { ":".into() };
    let run = format!(
        "w=$(cut -d' ' -f1 code)\nd='{}'\necho >> \"$d/runs-$w\"\nn=$(wc -l < \"$d/runs-$w\")\n\
         l=$(wc -c < \"$d/$w\")\n[ $n -le $l ] || n=$l\nbad=0\n\
         if [ \"$(cut -c$((n)) \"$d/$w\")\" = x ]; then bad=$((bad+1)); {}; fi\n\
         if grep -q bad code; then bad=$((bad+1)); {}; fi\n\
         [ $bad = 0 ] && {{ echo '3 passed in 0.1s'; exit 0; }}\n\
         echo \"$bad failed, $((3-bad)) passed in 0.1s\"\nexit 1\n",
        dir.display(),
        say("luck"),
        say("real"),
    );
    put(&b, "run.sh", &run);
    let script = "{\"scripts\":{\"test\":\"sh ok.sh && sh run.sh\"}}";
    put(&b, "package.json", script);
    git(&b.project, &["add", "-A"]);
    commit_at(&b, "second", -5);
    put(&b, "code", code);
    b
}

fn runs(b: &Bed, which: &str) -> usize {
    fs::read_to_string(b.dir.join("plan").join(format!("runs-{which}"))).unwrap().len()
}

/// A test that wants a clean git tree fails after any edit, but it can also guard a folder. So it stays
/// `NO GOOD`, with a word about what it looks at.
#[test]
fn a_test_that_looks_at_open_files_stays_no_good_with_a_note() {
    let run = "if [ -z \"$(git status --porcelain)\" ]; then echo '3 passed in 0.1s'; exit 0; fi\n\
               echo 'FAILED test_a.py::clean'\necho '1 failed, 2 passed in 0.1s'\nexit 1\n";
    for (test, noted) in [("run(['git', 'status', '--porcelain'])\n", true), ("run('git log')\n", false)] {
        let b = bed(&[("run.sh", run), ("test_a.py", test), ("migrations/1.sql", "one\n")]);
        put(&b, "migrations/1.sql", "two\n");
        let v = judge(&b, "sh run.sh");
        assert_eq!((v.call, &v.failed[..]), (Call::NoGood, &["test_a.py::clean".to_string()][..]), "{v:?}");
        let note = "The tests in `test_a.py` ask git, so they may look at uncommitted changes.";
        assert_eq!(v.notes.iter().any(|n| n == note), noted, "{v:?}");
    }
}

/// Twice in the project, twice in a copy, and it passed at the commit: that can all be chance.
#[test]
fn a_test_that_passes_in_the_end_blames_nobody() {
    for names in [true, false] {
        // A failure without a name is not tried twice in the same place.
        let plan = if names { "xxxx." } else { "xx." };
        let b = planned(".", plan, "new\n", names);
        let v = judge(&b, "sh run.sh");
        assert_eq!((v.call, v.failed.len()), (Call::NoCall, usize::from(names)), "{v:?}");
        assert!(v.reason.contains("flaky, or the changes made them so"), "{v:?}");
    }
}

/// The change has no part in a failure that comes at the commit too.
#[test]
fn a_test_that_fails_at_the_commit_in_the_end_blames_nobody() {
    for names in [true, false] {
        for before in [".x", "..x", "...x"] {
            let b = planned(before, "x", "new\n", names);
            let v = judge(&b, "sh run.sh");
            assert_eq!(v.call, Call::NoCall, "{before}: {v:?}");
            assert!(v.reason.contains("fail there too, but only sometimes"), "{v:?}");
        }
    }
}

#[test]
fn a_steady_break_stays_no_good_and_costs_three_more_rounds() {
    for names in [true, false] {
        let b = planned(".", "x", "new\n", names);
        let v = judge(&b, "sh run.sh");
        assert_eq!((v.call, v.passed_before, v.notes.len()), (Call::NoGood, Some(true), 0), "{v:?}");
        assert_eq!((runs(&b, "new"), runs(&b, "old")), (if names { 10 } else { 5 }, 4));
    }
}

/// One test that comes and goes must not hide the one that the change really broke.
#[test]
fn a_flaky_test_does_not_hide_a_real_break() {
    for (before, after) in [(".", "xxxx."), (".x", "x")] {
        let b = planned(before, after, "new bad\n", true);
        let v = judge(&b, "sh run.sh");
        assert_eq!((v.call, &v.failed[..]), (Call::NoGood, &["a.py::real".to_string()][..]), "{v:?}");
        assert!(v.reason.starts_with("1 test fails that passed at"), "{v:?}");
        assert!(v.notes.iter().any(|n| n.contains("two answers: `a.py::luck`")), "{v:?}");
    }
}

#[test]
fn the_steps_of_npm_test_are_repeated_too() {
    if std::process::Command::new("npm").arg("--version").output().is_err() {
        return;
    }
    for (before, after, call) in
        [(".", "xxxx.", Call::NoCall), ("..x", "x", Call::NoCall), (".", "x", Call::NoGood)]
    {
        let b = planned(before, after, "new\n", true);
        let v = judge(&b, "npm test");
        assert_eq!(v.call, call, "{before} {after}: {v:?}");
    }
}

/// Cargo builds again what is newer than its last build. The copies take turns, so a changed file that kept its
/// time would be passed over, and the old code tested.
#[test]
fn cargo_never_tests_the_code_of_another_copy() {
    let code = |sum: &str| {
        format!(
            "pub fn add(a: u32, b: u32) -> u32 {{ {sum} }}\n#[test]\nfn adds() {{ assert_eq!(add(1, 2), 3); }}\n"
        )
    };
    let b = bed(&[
        ("Cargo.toml", &crate_of("app")),
        (".gitignore", "target\nCargo.lock\n"),
        ("src/lib.rs", &code("a + b")),
    ]);
    put(&b, "src/lib.rs", &code("a * b"));
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    let file = fs::File::options().write(true).open(b.project.join("src/lib.rs")).unwrap();
    file.set_modified(old).unwrap();
    let v = judge_with(&b, |_| {});
    assert_eq!((v.call, &v.failed[..]), (Call::NoGood, &["adds".to_string()][..]), "{v:?}");
}

/// The flaky test fails in the project and passes in the copy, or the other way round. In another run at the
/// same place it passes, so the copy is not to blame, and `real` failed everywhere.
#[test]
fn a_break_is_seen_beside_a_test_that_fails_in_one_place_by_chance() {
    for check in ["sh run.sh", "npm test"] {
        if check == "npm test" && std::process::Command::new("npm").arg("--version").output().is_err() {
            continue;
        }
        for after in ["xx.", "..xx."] {
            let b = planned(".", after, "new bad\n", true);
            let v = judge(&b, check);
            assert_eq!(
                (v.call, &v.failed[..]),
                (Call::NoGood, &["a.py::real".to_string()][..]),
                "{after}: {v:?}"
            );
            assert!(v.notes.iter().any(|n| n.contains("two answers: `a.py::luck`")), "{v:?}");
            // One flaky test is known by now, so the commit had to pass seven times and not four.
            assert_eq!(runs(&b, "old"), 7, "{after}");
        }
    }
}

/// `luck` did not pass again where it failed, so nobody knows whether the copy lacks something.
#[test]
fn a_test_that_keeps_failing_in_one_place_only_ends_the_comparison() {
    let b = planned(".", "..x", "new bad\n", true);
    let v = judge(&b, "sh run.sh");
    assert_eq!(v.call, Call::NoCall, "{v:?}");
    assert!(v.reason.contains("behave differently in a clean copy"), "{v:?}");
}

/// Something is missing in the copy, or only there in the project. Then the copy proves nothing, also not about
/// the test that fails in both, and a flaky test beside it is no excuse.
#[test]
fn a_copy_that_lacks_something_still_blames_nobody() {
    let missing = "[ -e data ] || add needs";
    let only_here = "[ ! -e data ] || add local";
    let away = "case $PWD in *touchdown-ref-*) add place;; esac";
    for (odd, luck) in [missing, only_here, away].into_iter().flat_map(|o| [(o, false), (o, true)]) {
        let b = planned(".", if luck { "..xx." } else { "." }, "old\n", true);
        let run = fs::read_to_string(b.project.join("run.sh")).unwrap();
        let add = format!("bad=0\nadd() {{ bad=$((bad+1)); echo \"FAILED a.py::$1\"; }}\n{odd}\n");
        put(
            &b,
            "run.sh",
            &run.replace("bad=0\n", &add).replace("3 passed", "4 passed").replace("$((3-bad))", "$((4-bad))"),
        );
        put(&b, ".gitignore", "data\n");
        git(&b.project, &["add", "-A"]);
        commit_at(&b, "third", -3);
        put(&b, "data", "x");
        put(&b, "code", "new bad\n");
        let v = judge(&b, "sh run.sh");
        assert_eq!(v.call, Call::NoCall, "{odd} {luck}: {v:?}");
        assert!(v.reason.contains("behave differently in a clean copy"), "{odd} {luck}: {v:?}");
    }
}

/// The flaky test may be new, so the old failure beside it does not acquit the change.
#[test]
fn an_old_failure_beside_a_flaky_test_is_no_call() {
    let b = planned(".", "xx.", "old bad\n", true);
    git(&b.project, &["add", "-A"]);
    commit_at(&b, "third", -3);
    put(&b, "code", "new bad\n");
    let v = judge(&b, "sh run.sh");
    assert_eq!(v.call, Call::NoCall, "{v:?}");
}

/// Leads Cargo to a list of packages at a name that nobody can have.
const FAR: &str = "[registries.far]\nindex = \"sparse+http://made-up.invalid/\"\n";

fn needs_far(package: &str) -> String {
    format!(
        "{}[dependencies]\n{package} = {{ version = \"1\", registry = \"far\" }}\n[workspace]\n",
        crate_of("app")
    )
}

fn rust_app() -> Bed {
    bed(&[
        ("Cargo.toml", &format!("{}[workspace]\n", crate_of("app"))),
        (".cargo/config.toml", FAR),
        (".gitignore", "target\n"),
        ("src/lib.rs", &rust_test("adds", true)),
    ])
}

fn checks(b: &Bed) -> usize {
    let events = b.ui.events.lock().unwrap();
    events.iter().filter(|e| matches!(e, Event::ToolStart { name, .. } if name == "check")).count()
}

#[test]
fn packages_that_nobody_can_download_here_are_no_break() {
    if !touchdown_core::sandbox::available() {
        return;
    }
    let b = rust_app();
    put(&b, "Cargo.toml", &needs_far("made-up"));
    let v = judge(&b, "cargo test -q");
    assert_eq!((v.call, v.passed_before), (Call::NoCall, None), "{v:?}");
    for part in
        ["No tests ran. Cargo could not get packages such as `made-up`", "no internet", "`cargo fetch`"]
    {
        assert!(v.reason.contains(part), "{v:?}");
    }
    // The name may be wrong, so the user hears of that.
    assert!(v.reason.contains("Cargo.toml changed since your last commit"), "{v:?}");
    assert!(v.reason.contains("a wrong name or version"), "{v:?}");
    assert_eq!(checks(&b), 1, "another run would say the same");
    // Nothing that names packages changed, so nothing is said about it.
    git(&b.project, &["add", "-A"]);
    commit_at(&b, "needs it", -5);
    put(&b, "src/lib.rs", &rust_test("adds", false));
    let v = judge(&b, "cargo test -q");
    assert!(v.call == Call::NoCall && !v.reason.contains("changed since"), "{v:?}");
}

#[test]
fn a_break_stays_one_whatever_it_prints_about_packages() {
    let words = "error: failed to get `x` as a dependency of package `y v1.0.0 (/y)`\n\nCaused by:\n  [6] Could not resolve hostname (Could not resolve host: index.crates.io)";
    let b = rust_app();
    let broken = [
        // A test says it, the compiler has something else to say, or a path is wrong.
        format!(
            "#[test]\nfn adds() {{\n    eprintln!(\"{{}}\", {words:?});\n    std::process::exit(101);\n}}\n"
        ),
        format!("#[test]\nfn adds() {{\n    panic!(\"{{}}\", {words:?});\n}}\n"),
        "#[test]\nfn adds() {\n    let one: u8 = \"one\";\n}\n".into(),
    ];
    for code in broken {
        put(&b, "src/lib.rs", &code);
        let v = judge(&b, "cargo test -q");
        assert_eq!((v.call, v.passed_before), (Call::NoGood, Some(true)), "{v:?}");
    }
    put(&b, "src/lib.rs", &rust_test("adds", true));
    let path = format!("{}[dependencies]\ngone = {{ path = \"gone\" }}\n[workspace]\n", crate_of("app"));
    put(&b, "Cargo.toml", &path);
    assert_eq!(judge(&b, "cargo test -q").call, Call::NoGood);
    // A script of the project that prints the words and fails.
    let b = bed(&[("run.sh", "echo fine\n")]);
    put(&b, "run.sh", &format!("cat <<'END'\n{words}\nEND\nexit 1\n"));
    assert_eq!(judge(&b, "sh run.sh").call, Call::NoGood);
}

#[test]
fn a_commit_whose_packages_are_missing_shows_nothing_about_a_failure() {
    if !touchdown_core::sandbox::available() {
        return;
    }
    let b = rust_app();
    put(&b, "Cargo.toml", &needs_far("made-up"));
    git(&b.project, &["add", "-A"]);
    commit_at(&b, "needs it", -5);
    put(&b, "Cargo.toml", &format!("{}[workspace]\n", crate_of("app")));
    put(&b, "src/lib.rs", &rust_test("adds", false));
    let v = judge(&b, "cargo test -q");
    assert_eq!((v.call, &*v.failed), (Call::NoCall, &["adds".to_string()][..]), "{v:?}");
    assert!(v.reason.contains("1 test fails") && !v.reason.contains("No tests ran"), "{v:?}");
}

/// What Yarn 1.22.22, Bun 1.4.2, pnpm 10 and Go say without internet. `unfetched.rs` says where it is from.
const FAR_TOOLS: [(&str, &str, &str, &str); 4] = [
    (
        "Yarn could not get packages,",
        "`yarn install`",
        "package.json",
        "[1/4] Resolving packages...\ninfo There appears to be trouble with your network connection. Retrying...\nerror Error: getaddrinfo ENOTFOUND registry.yarnpkg.com\n    at GetAddrInfoReqWrap.onlookupall [as oncomplete] (node:dns:122:26)\ninfo Visit https://yarnpkg.com/en/docs/cli/install for documentation about this command.\n",
    ),
    (
        "Bun could not get packages such as `left-pad`",
        "`bun install`",
        "package.json",
        "Resolving dependencies\nerror: DNSResolveFailed downloading package manifest left-pad\nerror: left-pad@1.3.0 failed to resolve\nerror: script \"test\" exited with code 1\n",
    ),
    (
        "pnpm could not get packages such as `left-pad`",
        "`pnpm install`",
        "package.json",
        " ERR_PNPM_META_FETCH_FAIL  GET https://registry.npmjs.org/left-pad: request to https://registry.npmjs.org/left-pad failed, reason: getaddrinfo ENOTFOUND registry.npmjs.org\n\nThis error happened while installing a direct dependency of /w\n",
    ),
    (
        "Go could not get packages such as `example.com/far`",
        "`go mod download`",
        "go.mod",
        "# example.com/app\napp.go:3:8: example.com/far@v1.0.0: Get \"https://proxy.golang.org/example.com/far/@v/v1.0.0.mod\": dial tcp: lookup proxy.golang.org: no such host\nFAIL\texample.com/app [setup failed]\nFAIL\n",
    ),
];

#[test]
fn yarn_bun_pnpm_and_go_without_packages_are_no_break_but_their_failures_are() {
    if !touchdown_core::sandbox::available() {
        return;
    }
    for (why, advice, list, words) in FAR_TOOLS {
        let b = bed(&[("run.sh", "echo '3 passed in 0.1s'\n"), (list, "{}\n")]);
        put(&b, "words", words);
        put(&b, list, "{ }\n");
        put(&b, "run.sh", "cat words\nexit 1\n");
        let v = judge(&b, "sh run.sh");
        assert_eq!((v.call, v.passed_before), (Call::NoCall, None), "{v:?}");
        for part in ["No tests ran.", why, "no internet", advice, &format!("{list} changed since")] {
            assert!(v.reason.contains(part), "{part}: {v:?}");
        }
        // A test that failed, before or after the same words.
        for run in ["echo '1 failed in 0.1s'\ncat words\nexit 1\n", "cat words\necho 'boom'\nexit 1\n"] {
            put(&b, "run.sh", run);
            let v = judge(&b, "sh run.sh");
            assert_eq!((v.call, v.passed_before), (Call::NoGood, Some(true)), "{v:?}");
        }
    }
}

#[test]
fn nobody_tries_again_where_there_is_no_internet() {
    if !touchdown_core::sandbox::available() {
        return;
    }
    let b = bed(&[("run.sh", "[ \"$CARGO_NET_RETRY$npm_config_fetch_retries$UV_HTTP_RETRIES\" = 000 ]\n")]);
    assert_eq!(judge(&b, "sh run.sh").call, Call::Touchdown);
}

const TWO_PARTS: &str = "sh first.sh && cargo test -q";

fn two_parts(first: &str) -> Bed {
    let b = rust_app();
    put(&b, "first.sh", "echo '3 passed in 0.1s'\n");
    git(&b.project, &["add", "-A"]);
    commit_at(&b, "two parts", -5);
    put(&b, "first.sh", first);
    put(&b, "Cargo.toml", &needs_far("made-up"));
    b
}

#[test]
fn a_later_part_whose_packages_are_missing_is_no_break() {
    if !touchdown_core::sandbox::available() {
        return;
    }
    let b = two_parts("echo '3 passed in 0.1s'\n");
    for check in [TWO_PARTS, "sh first.sh && cargo test -q && sh first.sh"] {
        let v = judge(&b, check);
        assert_eq!((v.call, v.passed_before), (Call::NoCall, None), "{v:?}");
        assert!(v.reason.contains("could not get packages such as `made-up`"), "{v:?}");
        assert!(!v.reason.contains("No tests ran") && v.reason.contains("rest of the check"), "{v:?}");
        assert!(v.reason.contains("Cargo.toml changed since"), "{v:?}");
    }
    // The steps of a script of npm are looked at one by one.
    let b = rust_app();
    let script = "{\"scripts\": {\"test\": \"sh first.sh && cargo test -q\"}}";
    put(&b, "package.json", script);
    put(&b, "first.sh", "echo '3 passed in 0.1s'\n");
    git(&b.project, &["add", "-A"]);
    commit_at(&b, "two parts", -5);
    put(&b, "Cargo.toml", &needs_far("made-up"));
    let v = judge(&b, "npm test");
    assert_eq!(v.call, Call::NoCall, "{v:?}");
}

#[test]
fn missing_packages_never_hide_a_break_in_the_part_before() {
    if !touchdown_core::sandbox::available() {
        return;
    }
    for (first, check) in [
        // It fails, also with words that look like those of the next part.
        ("echo '3 passed in 0.1s'; exit 1\n", TWO_PARTS),
        ("echo '1 failed, 2 passed in 0.1s'; exit 1\n", TWO_PARTS),
        // It breaks and says nothing, and then Cargo has the last word within the same part.
        ("echo '3 passed in 0.1s'\nfalse\ncargo test -q\n", TWO_PARTS),
        // It says that something failed, and ends well or is not asked how it ended.
        ("echo '1 failed, 2 passed in 0.1s'\n", TWO_PARTS),
        ("echo '1 failed, 2 passed in 0.1s'; exit 1\n", "sh first.sh; cargo test -q"),
        ("echo '3 passed in 0.1s'; exit 1\n", "sh first.sh; cargo test -q"),
    ] {
        let v = judge(&two_parts(first), check);
        assert_eq!((v.call, v.passed_before), (Call::NoGood, Some(true)), "{first} {check} {v:?}");
    }
}

const SHOP: &str = "const { describe, it } = require('node:test');
const assert = require('node:assert');
const bad = require('fs').readFileSync('bad', 'utf8').split('\\n');
const test = (group, title) =>
  describe(group, () => { it(title, () => assert.ok(!bad.includes(group + ' ' + title))); });
";

/// `node --test`, once for each format. `bad` names the tests that fail, first at the commit and then now.
fn node_says(tests: &str, before: &str, now: &str) -> Vec<Verdict> {
    let run = |check: &str| {
        let b = bed(&[("test/a.test.js", &format!("{SHOP}{tests}")), ("bad", before), ("readme", "")]);
        put(&b, "bad", now);
        put(&b, "readme", "more");
        judge(&b, check)
    };
    ["node --test --test-reporter=tap", "node --test --test-reporter=spec"].map(run).into()
}

#[test]
fn a_test_in_another_group_of_node_is_another_test() {
    needs!("node");
    let two = "test('cart', 'adds');\ntest('order', 'adds');\n";
    let (cart, order) =
        ("test/a.test.js › cart › adds".to_string(), "test/a.test.js › order › adds".to_string());
    for v in node_says(two, "cart adds\n", "order adds\n") {
        assert_eq!((v.call, &v.failed[..]), (Call::NoGood, &[order.clone()][..]), "{v:?}");
    }
    for v in node_says(two, "cart adds\n", "cart adds\norder adds\n") {
        assert_eq!(
            (v.call, v.failed, v.failed_before),
            (Call::NoGood, vec![order.clone()], vec![cart.clone()])
        );
    }
    for v in node_says(two, "cart adds\n", "cart adds\n") {
        assert_eq!((v.call, v.failed_before), (Call::FailedBefore, vec![cart.clone()]));
    }
}

#[test]
fn two_tests_of_node_with_one_name_and_one_group_are_never_mixed_up() {
    needs!("node");
    // Only their place tells them apart.
    let two = "test('fine', 'passes');\nfor (const w of ['one', 'two']) describe('cart', () => { it('adds', () => assert.ok(!bad.includes(w))); });\n";
    for v in node_says(two, "one\n", "two\n") {
        assert_eq!((v.call, v.failed_before.len()), (Call::NoCall, 0), "{v:?}");
        assert!(v.reason.contains("more than one test is called"), "{}", v.reason);
    }
    for same in ["two\n", "one\ntwo\n"] {
        for v in node_says(two, same, same) {
            assert_eq!(v.call, Call::FailedBefore, "{v:?}");
        }
    }
}

#[test]
fn an_old_failure_has_to_be_the_same_test() {
    // With each tool, two tests changed places: another package, another file, another one of that name.
    let go = |t: &str, u: &str| {
        format!(
            "--- FAIL: {t} (0.00s)\nFAIL\nFAIL\ta/one\t0.1s\n--- FAIL: {u} (0.00s)\nFAIL\nFAIL\ta/two\t0.1s\n"
        )
    };
    let mocha = |a: &str, b: &str| {
        format!(
            "  cart\n    {a} adds\n\n  cart\n    {b} adds\n\n\n  1 passing (2ms)\n  1 failing\n\n  1) cart\n       adds:\n     Error: no\n"
        )
    };
    let rspec = |a: &str, b: &str| {
        format!(
            "3 examples, 2 failures\n\nFailed examples:\n\nrspec ./spec/a_spec.rb:3 # Shop {a}\nrspec ./spec/b_spec.rb:3 # Shop {b}\n"
        )
    };
    for (old, now) in [
        (go("TestX", "TestY"), go("TestY", "TestX")),
        (mocha("1)", "✔"), mocha("✔", "1)")),
        (rspec("adds", "sends"), rspec("sends", "adds")),
    ] {
        let b = bed(&[("check.sh", "cat said; exit 1\n"), ("said", &old), ("readme", "")]);
        put(&b, "readme", "more");
        assert_eq!(judge(&b, "sh check.sh").call, Call::FailedBefore, "{old}");
        put(&b, "said", &now);
        let v = judge(&b, "sh check.sh");
        assert_eq!((v.call, v.failed_before.len()), (Call::NoCall, 0), "{now}{v:?}");
    }
}
