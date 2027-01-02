//! What comes after the check of the whole repository where that only holds projects.
#![cfg(unix)]

mod common;
use common::*;
use serde_json::json;
use std::fs;
use touchdown_core::{Answer, Event, Outcome};
use touchdown_models::fake::Answer as Reply;

/// Stands in for pytest, which may not be installed here. Runs the functions in the files that pytest would find.
const PYTEST: &str = r#"
import os, sys, runpy

def main():
    sys.path.insert(0, os.getcwd())
    bad, broken, good, names = [], [], 0, {}
    found = []
    for top in [a for a in sys.argv[1:] if a[0] != '-'] or ['.']:
        for d, dirs, files in os.walk(top):
            dirs.sort()  # as pytest does
            for f in sorted(files):
                if f.startswith('test_') and f.endswith('.py') and '.venv' not in d:
                    p = os.path.normpath(os.path.join(d, f))
                    sys.path.insert(0, os.path.abspath(d))
                    try:
                        if names.setdefault(f, d) != d: raise ImportError('import file mismatch')
                        found.append((p, runpy.run_path(p)))
                    except ImportError as e: broken.append((p, e))
    if broken:
        for p, e in broken: print(f'ERROR collecting {p}\nE   {type(e).__name__}: {e}')
        print('=== short test summary info ===')
        for p, e in broken: print('ERROR ' + p)
        print(f'!!!! Interrupted: {len(broken)} error during collection !!!!\n{len(broken)} error in 0.01s')
        sys.exit(2)
    for p, all in found:
        for n, t in all.items():
            if n.startswith('test_'):
                try: t(); good += 1
                except (AssertionError, ImportError) as e: bad.append(f'{p}::{n} - {type(e).__name__}: {e}')
    for b in bad: print('E       ' + b.split(' - ', 1)[1])
    for b in bad: print('FAILED ' + b)
    print((f'{len(bad)} failed, ' if bad else '') + f'{good} passed in 0.01s')
    sys.exit(1 if bad else 0)

if __name__ == '__main__': main()
"#;
const MAKE: &str = "test:\n\t@! grep -q bad a.js && echo '# tests 1' && echo '# pass 1' && echo '# fail 0'\n";
const TOP: &str = "python3 -m pytest -q";
const BACK: &str = "cd backend && python3 -m pytest -q";
const WORK: &str = "cd worker && python3 -m pytest -q";
const FRONT: &str = "cd frontend && make test";
const API: &str = "cd api && make test";

/// Two projects in Python that both have an `app.py`, so from the top both tests get the one of `backend`.
const FILES: &[(&str, &str)] = &[
    ("pytest.py", PYTEST),
    ("backend/requirements.txt", "pytest\n"),
    ("backend/pytest.py", PYTEST),
    ("backend/app.py", "x = 1\n"),
    ("backend/test_b.py", "import pytest\nfrom app import x\ndef test_b():\n    assert x == 1\n"),
    ("worker/requirements.txt", "pytest\n"),
    ("worker/pytest.py", PYTEST),
    ("worker/app.py", "x = 1\n"),
    ("worker/test_w.py", "import pytest\nfrom app import x\ndef test_w():\n    assert x == 1\n"),
    ("frontend/Makefile", MAKE),
    ("frontend/a.js", "a\n"),
    ("mobile/package.json", "{}"),
    ("mobile/a.js", "a\n"),
];

/// No check at the top.
const MADE: &[(&str, &str)] =
    &[("api/Makefile", MAKE), ("api/a.js", "a\n"), ("frontend/Makefile", MAKE), ("frontend/a.js", "a\n")];

type Call = (String, serde_json::Value);
/// A name, the files, and a change that breaks something.
type Case = (&'static str, Vec<(&'static str, &'static str)>, Vec<Call>);

fn edit(path: &str, old: &str, new: &str) -> Call {
    ("edit_file".into(), json!({"path": path, "old": old, "new": new}))
}

fn sh(line: &str) -> Call {
    ("shell".into(), json!({"command": line}))
}

fn calls(all: &[Call]) -> Reply {
    Reply::Calls(String::new(), all.to_vec())
}

fn bed(files: &[(&str, &str)], answers: Vec<Reply>) -> Bed {
    let b = Bed::script(files, answers);
    fs::write(b.project.join(".gitignore"), "__pycache__\nsettings.py\n").unwrap();
    git(&b.project, &["add", "-A"]);
    git(&b.project, &["commit", "-qm", "start"]);
    b
}

/// The checks that ran, in order, and whether they passed.
fn ran(b: &Bed) -> Vec<(String, bool)> {
    let events = b.ui.events.lock().unwrap();
    let one = |e: &Event| match e {
        Event::ToolEnd { title, ok, .. } => Some((title.strip_prefix("Check ")?.to_string(), *ok)),
        _ => None,
    };
    events.iter().filter_map(one).collect()
}

fn notices(b: &Bed, start: &str) -> Vec<String> {
    let events = b.ui.events.lock().unwrap();
    let all = events.iter().filter_map(|e| if let Event::Notice(n) = e { Some(n) } else { None });
    all.filter(|n| n.starts_with(start)).cloned().collect()
}

/// What the user reads about the projects.
fn said(b: &Bed) -> Vec<String> {
    let events = b.ui.events.lock().unwrap();
    let ours =
        |n: &&String| ["Not sure: ", "Check passed: ", "Not tested: "].iter().any(|s| n.starts_with(s));
    let notices = events.iter().filter_map(|e| if let Event::Notice(n) = e { Some(n) } else { None });
    notices.filter(ours).cloned().collect()
}

fn want(all: &[(&str, bool)]) -> Vec<(String, bool)> {
    all.iter().map(|(l, ok)| (l.to_string(), *ok)).collect()
}

/// Point 1: what fails from the top fails, also when each project passes in its own folder.
#[test]
fn a_failure_of_the_whole_repository_counts_as_ever() {
    needs!("python3");
    // Two files of the same name, which pytest refuses.
    let mut files = FILES.to_vec();
    files.extend([
        ("backend/test_a.py", "import pytest\ndef test_a():\n    pass\n"),
        ("worker/test_a.py", "import pytest\ndef test_a():\n    pass\n"),
    ]);
    let b = bed(&files, vec![calls(&[edit("backend/app.py", "x = 1", "x = 1 ")])]);
    assert_eq!(b.agent().turn("go").unwrap(), Outcome::Failing);
    assert!(ran(&b).iter().all(|r| r == &(TOP.to_string(), false)), "{:?}", ran(&b));
    assert!(b.fake.chats()[2].to_string().contains("`python3 -m pytest -q` failed"));
    assert!(said(&b).is_empty(), "{:?}", said(&b));
}

/// Point 2, and what the user reads (point 5).
#[test]
fn a_changed_project_runs_its_own_check_after_that() {
    needs!("python3");
    needs!("make");
    let b = bed(
        FILES,
        vec![
            calls(&[edit("frontend/a.js", "a", "bad")]),
            Reply::text("done"),
            calls(&[edit("frontend/a.js", "bad", "good")]),
        ],
    );
    assert_eq!(b.agent().turn("go").unwrap(), Outcome::Passed);
    assert_eq!(ran(&b), want(&[(TOP, true), (FRONT, false), (TOP, true), (FRONT, true)]));
    assert!(b.fake.chats()[2].to_string().contains("`cd frontend && make test` failed"));
    assert_eq!(said(&b), ["Check passed: pytest from the top, frontend. Not tested: mobile"]);

    // Never repaired, and changed by a script that says nothing about writing.
    let files = [FILES, &[("change.sh", "echo bad > frontend/a.js\n")]].concat();
    let b = bed(&files, vec![calls(&[sh("sh change.sh")])]);
    assert_eq!(b.agent().turn("go").unwrap(), Outcome::Failing);
    // The model changed nothing after it heard of the failure, so it is not asked again and again.
    assert_eq!((ran(&b), b.fake.chats().len()), (want(&[(FRONT, false)]), 3));

    // Nothing at the top can be checked, so today nothing runs.
    let b = bed(MADE, vec![calls(&[edit("api/a.js", "a", "b"), edit("frontend/a.js", "a", "b")])]);
    assert_eq!(b.agent().turn("go").unwrap(), Outcome::Passed);
    assert_eq!(
        (ran(&b), said(&b)),
        (want(&[(API, true), (FRONT, true)]), vec!["Check passed: api, frontend".into()])
    );
    // Nothing looked at the other project.
    let b = bed(MADE, vec![calls(&[edit("api/a.js", "a", "b")])]);
    assert_eq!((b.agent().turn("go").unwrap(), ran(&b)), (Outcome::Finished, want(&[(API, true)])));
    assert_eq!(said(&b), ["Check passed: api. Not tested: frontend"]);
}

#[test]
fn a_changed_file_of_no_project_is_named() {
    needs!("make");
    let files = [MADE, &[("shared/a.js", "a\n")]].concat();
    let all = ["api/a.js", "frontend/a.js", "shared/a.js"].map(|f| edit(f, "a", "b"));
    let b = bed(&files, vec![calls(&all)]);
    assert_eq!(b.agent().turn("go").unwrap(), Outcome::Finished);
    assert_eq!(ran(&b), want(&[(API, true), (FRONT, true)]));
    assert_eq!(notices(&b, "Changed outside"), ["Changed outside of these projects: shared/a.js"]);
}

/// What the start screen offers, and how long the whole check took, is about that check only.
#[test]
fn an_own_check_leaves_nothing_behind_for_the_other_one() {
    needs!("python3");
    needs!("make");
    let b = bed(FILES, vec![calls(&[edit("frontend/a.js", "a", "bad")])]);
    let mut a = b.agent();
    let brain = a.tools.brain.lock().unwrap().dir().to_path_buf();
    assert_eq!(a.turn("go").unwrap(), Outcome::Failing);
    let events = b.ui.events.lock().unwrap();
    let told: Vec<_> =
        events.iter().filter_map(|e| if let Event::Checked(c) = e { Some(c) } else { None }).collect();
    assert_eq!(told.len(), 1, "only the check of the whole repository");
    let kept: serde_json::Value =
        serde_json::from_slice(&fs::read(brain.join("last_check.json")).unwrap()).unwrap();
    assert_eq!((kept["ok"].as_bool(), kept["seconds"].as_f64()), (Some(true), Some(told[0].seconds)));
    drop(events);
    // Where only own checks ran, there is nothing to offer.
    let b = bed(MADE, vec![calls(&[edit("api/a.js", "a", "bad")])]);
    let mut a = b.agent();
    let brain = a.tools.brain.lock().unwrap().dir().to_path_buf();
    assert_eq!(a.turn("go").unwrap(), Outcome::Failing);
    assert!(!brain.join("last_check.json").exists());
}

/// How often the model heard of a failure, and how often it was asked.
fn asked(b: &Bed) -> (usize, usize) {
    let chats = b.fake.chats();
    let last = chats.last().unwrap()["messages"].to_string();
    (last.matches("(Automatic check, not written by the user.)").count(), chats.len())
}

#[test]
fn all_checks_share_the_attempts_and_the_steps_of_a_turn() {
    needs!("python3");
    needs!("make");
    // The first failure is one of the whole repository, and all others are of the frontend.
    let mut n = 0;
    let script = move |_: &serde_json::Value| {
        n += 1;
        match n {
            1 => calls(&[edit("backend/app.py", "x = 1", "x = 2"), edit("frontend/a.js", "a", "bad 3")]),
            3 => calls(&[edit("backend/app.py", "x = 2", "x = 1")]),
            n if n % 2 == 1 => {
                calls(&[edit("frontend/a.js", &format!("bad {}", n - 2), &format!("bad {n}"))])
            }
            _ => Reply::text("done"),
        }
    };
    let start = |steps: Option<usize>| {
        let b = Bed::new(FILES, script);
        git(&b.project, &["add", "-A"]);
        git(&b.project, &["commit", "-qm", "start"]);
        let end = b.agent_with(|o| o.steps = steps.unwrap_or(o.steps)).turn("go").unwrap();
        (b, end)
    };
    let most = touchdown_core::Config::default().max_fix_rounds as usize;
    let (b, end) = start(None);
    assert_eq!((end, asked(&b)), (Outcome::Failing, (most, 2 * most + 2)), "{:?}", ran(&b));
    let (b, end) = start(Some(5));
    assert_eq!((end, asked(&b).1), (Outcome::Stopped, 5), "{:?}", ran(&b));
}

#[test]
fn a_log_that_the_check_writes_is_no_edit_of_the_agent() {
    needs!("make");
    let logs = "test:\n\t@echo run >> run.log\n\t@! grep -q bad a.js\n";
    let files = [&MADE[..2], &[("frontend/Makefile", logs), ("frontend/a.js", "a\n")]].concat();
    let b = bed(&files, vec![calls(&[edit("frontend/a.js", "a", "bad")])]);
    assert_eq!(b.agent().turn("go").unwrap(), Outcome::Failing);
    assert_eq!((ran(&b), asked(&b)), (want(&[(FRONT, false)]), (1, 3)));
}

#[test]
fn too_many_folders_are_named() {
    needs!("make");
    let b = bed(MADE, vec![calls(&[edit("api/a.js", "a", "b"), edit("frontend/a.js", "a", "b")])]);
    let other = b.project.join("data");
    (0..20_000).for_each(|i| fs::create_dir_all(other.join(i.to_string())).unwrap());
    assert_eq!(b.agent().turn("go").unwrap(), Outcome::Finished);
    assert_eq!(ran(&b), want(&[(API, true), (FRONT, true)]));
    assert_eq!(notices(&b, "This repository has more than 20,000 folders").len(), 1);
}

/// Point 3.
#[test]
fn what_only_fails_in_its_own_folder_is_not_sure() {
    needs!("python3");
    let b = bed(FILES, vec![calls(&[edit("worker/app.py", "x = 1", "x = 2")])]);
    assert_eq!(b.agent().turn("go").unwrap(), Outcome::Finished);
    assert_eq!(ran(&b), want(&[(TOP, true), (WORK, false)]));
    assert_eq!(b.fake.chats().len(), 2, "the model hears nothing of it");
    let all = "Check passed: pytest from the top. Not tested: frontend, mobile";
    assert_eq!(said(&b), ["Not sure: the tests of worker fail in their own folder", all]);

    let b = bed(FILES, vec![calls(&[edit("backend/app.py", "x = 1", "x = 1 ")])]);
    assert_eq!(b.agent().turn("go").unwrap(), Outcome::Passed);
    assert_eq!(ran(&b), want(&[(TOP, true), (BACK, true)]));
}

/// Point 4.
#[test]
fn a_changed_project_without_a_result_never_passes() {
    needs!("python3");
    needs!("make");
    let more = [("web/Makefile", "test:\n\tno_such_program_here\n"), ("web/a.js", "a\n")];
    let files = [FILES, &more].concat();
    let change = [edit("mobile/a.js", "a", "b"), edit("web/a.js", "a", "b"), edit("frontend/a.js", "a", "b")];
    let b = bed(&files, vec![calls(&change)]);
    let end = b.agent().turn("go").unwrap();
    assert_eq!((end, b.fake.chats().len()), (Outcome::Finished, 2), "{:?}", ran(&b));
    let not = "Not tested: mobile (changed, no check found), web (changed, its tests cannot run here)";
    assert_eq!(said(&b), [format!("Check passed: pytest from the top, frontend. {not}")]);
}

/// Point 6.
#[test]
fn a_change_that_nobody_can_name_does_what_it_did_before() {
    needs!("python3");
    needs!("make");
    // Git ignores this file.
    let b = bed(FILES, vec![calls(&[sh("echo a > frontend/settings.py")])]);
    assert_eq!((b.agent().turn("go").unwrap(), ran(&b)), (Outcome::Passed, want(&[(TOP, true)])));
    assert_eq!(said(&b), ["Check passed: pytest from the top. Not tested: frontend, mobile"]);
    let b = bed(MADE, vec![calls(&[sh("echo a > api/settings.py")])]);
    assert_eq!((b.agent().turn("go").unwrap(), ran(&b)), (Outcome::Finished, vec![]));
    assert_eq!(said(&b), ["Not tested: api, frontend"]);
    // The edit tools know what they wrote.
    let write = ("write_file".to_string(), json!({"path": "api/settings.py", "content": "a\n"}));
    let b = bed(MADE, vec![calls(&[write])]);
    assert_eq!((b.agent().turn("go").unwrap(), ran(&b)), (Outcome::Finished, want(&[(API, true)])));
    // A question changes nothing.
    let b = bed(MADE, vec![calls(&[sh("ls")])]);
    assert_eq!((b.agent().turn("go").unwrap(), ran(&b), said(&b)), (Outcome::Finished, vec![], vec![]));
}

/// Point 7. The first turn is stopped, and the round in the second one ends with a failure.
#[test]
fn a_new_request_does_not_forget_what_was_not_checked() {
    needs!("make");
    let stop: std::sync::Arc<std::sync::OnceLock<touchdown_models::Cancel>> = Default::default();
    let (cancel, mut n) = (stop.clone(), 0);
    let mut answers = vec![
        calls(&[edit("frontend/a.js", "a", "bad")]),
        Reply::text("cut off"),
        Reply::text("only an answer"),
        calls(&[edit("api/a.js", "a", "b")]),
        Reply::text("done"),
        calls(&[edit("frontend/a.js", "bad", "good")]),
        Reply::text("done"),
        calls(&[edit("api/a.js", "b", "c")]),
    ]
    .into_iter();
    let b = bed(MADE, vec![]);
    let fake = touchdown_models::fake::Fake::with(move |_| {
        n += 1;
        if n == 2 {
            cancel.get().unwrap().stop();
        }
        answers.next().unwrap_or(Reply::text("done"))
    });
    let router = touchdown_core::Router::for_test(b.home.clone(), Default::default(), fake.provider());
    let cancel = touchdown_models::Cancel::default();
    assert!(stop.set(cancel.clone()).is_ok());
    let options = touchdown_core::Options::new(&b.project);
    let mut a = touchdown_core::Agent::new(router.into(), b.ui.clone(), cancel.clone(), options).unwrap();
    assert_eq!(a.turn("go").unwrap(), Outcome::Stopped);
    cancel.reset();
    // A question changes nothing, so nothing runs.
    assert_eq!((a.turn("why?").unwrap(), ran(&b)), (Outcome::Finished, vec![]));
    assert_eq!(a.turn("now the api").unwrap(), Outcome::Passed);
    assert_eq!(ran(&b), want(&[(API, true), (FRONT, false), (API, true), (FRONT, true)]));
    // Both passed, so only what is new is checked.
    assert_eq!(a.turn("again the api").unwrap(), Outcome::Finished);
    assert_eq!(ran(&b)[4..], want(&[(API, true)])[..]);
}

/// A script changed the file, so only a look at the files themselves shows it.
#[test]
fn changes_of_a_script_wait_after_a_stop_and_after_a_failure() {
    needs!("make");
    let files = [MADE, &[("change.sh", "echo bad > frontend/a.js\n")]].concat();
    for stopped in [true, false] {
        let cancel = touchdown_models::Cancel::default();
        let (stop, mut n) = (cancel.clone(), 0);
        let b = bed(&files, vec![]);
        let fake = touchdown_models::fake::Fake::with(move |_| {
            n += 1;
            if n == 2 && stopped {
                stop.stop();
            }
            match n {
                1 => calls(&[sh("sh change.sh")]),
                4 => calls(&[edit("api/a.js", "a", "b")]),
                _ => Reply::text("done"),
            }
        });
        let router = touchdown_core::Router::for_test(b.home.clone(), Default::default(), fake.provider());
        let options = touchdown_core::Options::new(&b.project);
        let mut a = touchdown_core::Agent::new(router.into(), b.ui.clone(), cancel.clone(), options).unwrap();
        let end = if stopped { Outcome::Stopped } else { Outcome::Failing };
        assert_eq!(a.turn("go").unwrap(), end);
        cancel.reset();
        if stopped {
            assert_eq!(a.turn("why?").unwrap(), Outcome::Finished);
        }
        let before = ran(&b).len();
        assert_eq!(a.turn("now the api").unwrap(), Outcome::Failing, "{:?}", ran(&b));
        assert_eq!(ran(&b)[before..], want(&[(API, true), (FRONT, false)])[..]);
    }
}

/// Point 8.
#[test]
fn the_question_is_the_line_and_a_set_check_wins() {
    needs!("make");
    let b = bed(MADE, vec![calls(&[edit("api/a.js", "a", "b"), edit("frontend/a.js", "a", "b")])]);
    let mut a = b.agent_with(|o| o.sandbox = false);
    b.ui.boxed_only.store(true, std::sync::atomic::Ordering::SeqCst);
    b.ui.answers.lock().unwrap().extend([Answer::No(None), Answer::Yes]);
    assert_eq!(a.turn("go").unwrap(), Outcome::Finished);
    let lines: Vec<String> = b.ui.asked.lock().unwrap().iter().map(|q| q.detail.clone()).collect();
    assert_eq!((lines, ran(&b)), (vec![API.to_string(), FRONT.to_string()], want(&[(API, true)])));
    assert_eq!(said(&b), ["Check passed: api. Not tested: frontend (changed, not allowed to run)"]);

    // A yes counts from now on, for exactly this line. A no counts until Touchdown closes.
    let next = |text: &str, files: &[(&str, &str)]| {
        let write = |p: &str| ("write_file".to_string(), json!({"path": p, "content": text}));
        let read = |p: &str| ("read_file".to_string(), json!({"path": p}));
        let mut answers = vec![
            Reply::text("done"),
            calls(&[write("api/a.js"), write("frontend/a.js")]),
            calls(&[read("api/a.js"), read("frontend/a.js")]),
        ];
        let fake = touchdown_models::fake::Fake::with(move |_| answers.pop().unwrap_or(Reply::text("done")));
        for (p, text) in files {
            fs::write(b.project.join(p), text).unwrap();
        }
        b.ui.asked.lock().unwrap().clear();
        b.ui.events.lock().unwrap().clear();
        let router = touchdown_core::Router::for_test(b.home.clone(), Default::default(), fake.provider());
        let mut options = touchdown_core::Options::new(&b.project);
        options.sandbox = false;
        let mut a =
            touchdown_core::Agent::new(router.into(), b.ui.clone(), Default::default(), options).unwrap();
        let end = a.turn("go").unwrap();
        let lines: Vec<String> = b.ui.asked.lock().unwrap().iter().map(|q| q.detail.clone()).collect();
        (end, lines, ran(&b))
    };
    // Nobody answers, as in a script.
    assert_eq!(next("c\n", &[]), (Outcome::Finished, vec![FRONT.into()], want(&[(API, true)])));
    assert_eq!(said(&b), ["Check passed: api. Not tested: frontend (changed, not allowed to run)"]);
    // The same folder with another command is a new question.
    let npm = [("api/package.json", r#"{"scripts":{"test":"true"}}"#)];
    let (_, lines, _) = next("d\n", &npm);
    assert_eq!(lines, ["cd api && npm test", FRONT]);
    // What `touchdown trust` does, and `touchdown untrust`.
    let brain = touchdown_brain::Brain::open(&b.project, &b.home.0).unwrap();
    let trust = touchdown_core::trust::Trust(&b.home);
    for line in touchdown_core::agent::own_checks(&brain, &b.project) {
        let print = touchdown_core::trust::fingerprint_text(&line);
        trust.set(&touchdown_core::trust::open_own_check(&b.project, &line), Some(&print)).unwrap();
    }
    drop(brain);
    assert_eq!(next("e\n", &[]).1, Vec::<String>::new());
    trust.forget_checks(&b.project).unwrap();
    assert_eq!(next("f\n", &[]).1, ["cd api && npm test", FRONT]);

    let change = || vec![calls(&[edit("api/a.js", "a", "bad")])];
    let b = bed(MADE, change());
    assert_eq!(b.agent_with(|o| o.check = Some("true".into())).turn("go").unwrap(), Outcome::Passed);
    assert_eq!((ran(&b), said(&b)), (want(&[("true", true)]), vec![]));
    let b = bed(MADE, change());
    let brain = b.agent().tools.brain.lock().unwrap().dir().to_path_buf();
    fs::write(brain.join("check"), "echo mine").unwrap();
    assert_eq!(b.agent().turn("go").unwrap(), Outcome::Passed);
    assert_eq!((ran(&b), said(&b)), (want(&[("echo mine", true)]), vec![]));
}

/// The shell reads such names as options, or as two words.
#[test]
fn folders_with_unusual_names() {
    needs!("make");
    for n in ["-P", "-L", "--", "-", "my back", "it's"] {
        let (make, file) = (format!("{n}/Makefile"), format!("{n}/a.js"));
        let files = [MADE, &[(&*make, MAKE), (&*file, "a\n")]].concat();
        // The others were not tested.
        for (new, end) in [("bad", Outcome::Failing), ("b", Outcome::Finished)] {
            let b = bed(&files, vec![calls(&[edit(&file, "a", new)])]);
            assert_eq!(b.agent().turn("go").unwrap(), end, "{n}: {:?}", ran(&b));
        }
    }
}

/// How it ends, the checks that ran, how often the model was asked, and all that the user read. Without the own
/// checks it is what Touchdown did before there were any: a set check turns them off, and it is the same one.
fn try_it(
    files: &[(&str, &str)],
    change: &[Call],
    own: bool,
) -> (Outcome, Vec<(String, bool)>, usize, Vec<String>) {
    let b = bed(files, vec![calls(change)]);
    if files.iter().any(|f| f.0 == "keep") {
        fs::write(b.project.join("backend/settings.py"), "y = 1\n").unwrap();
    }
    let today = b.agent().tools.check.clone().unwrap_or_default();
    let end = b.agent_with(|o| o.check = (!own).then_some(today)).turn("go").unwrap();
    let ran = ran(&b);
    let events = b.ui.events.lock().unwrap();
    let notices = events.iter().filter_map(|e| if let Event::Notice(n) = e { Some(n.clone()) } else { None });
    (end, ran, b.fake.chats().len(), notices.collect())
}

/// Repositories that the review of an earlier version found, each with a change that breaks it.
#[test]
fn whatever_failed_before_still_fails() {
    needs!("python3");
    needs!("make");
    let more = |all: &[(&'static str, &'static str)]| [FILES, all].concat();
    let from_backend = "import pytest\nfrom backend.app import x\ndef test_x():\n    assert x == 1\n";
    let reads = "import pytest\ndef test_file():\n    assert 'x = 1' in open('backend/app.py').read()\n";
    let settings = "import pytest\ndef test_s():\n    import settings\n    assert settings.y == 1\n";
    let broken = [edit("backend/app.py", "x = 1", "x = 2")];
    let cases: Vec<Case> = vec![
        (
            "a project in Python inside of another one",
            more(&[
                ("web/Makefile", MAKE),
                ("web/a.js", "a\n"),
                ("web/api/requirements.txt", "pytest\n"),
                ("web/api/core.py", "z = 1\n"),
                (
                    "web/api/test_api.py",
                    "import pytest\nfrom core import z\ndef test_z():\n    assert z == 1\n",
                ),
            ]),
            vec![edit("web/api/core.py", "z = 1", "z = 2")],
        ),
        (
            "a module that another project uses gets a new name",
            more(&[("worker/test_x.py", from_backend)]),
            vec![sh("mv backend/app.py backend/main.py"), edit("backend/test_b.py", "from app", "from main")],
        ),
        (
            "an installed copy",
            more(&[("worker/backend/app.py", "x = 1\n"), ("worker/test_x.py", from_backend)]),
            broken.to_vec(),
        ),
        (
            "an ignored file is removed",
            more(&[("keep", ""), ("backend/test_s.py", settings)]),
            vec![sh("rm backend/settings.py")],
        ),
        (
            "conftest.py at the top",
            more(&[
                ("conftest.py", "import sys\nsys.path.append('worker')\n"),
                ("worker/test_x.py", from_backend),
            ]),
            broken.to_vec(),
        ),
        ("a test that only runs from the top", more(&[("worker/test_file.py", reads)]), broken.to_vec()),
        ("the frontend too", FILES.to_vec(), [&broken[..], &[edit("frontend/a.js", "a", "bad")]].concat()),
    ];
    for (name, files, change) in &cases {
        let (before, now) = (try_it(files, change, false), try_it(files, change, true));
        assert_eq!(before.0, Outcome::Failing, "{name}: {before:?}");
        assert_eq!(now, before, "{name}");
        // Without a break the same check runs first, and the model hears no more than before.
        let quiet = [edit("backend/app.py", "x = 1", "x = 1 ")];
        let (before, now) = (try_it(files, &quiet, false), try_it(files, &quiet, true));
        assert_eq!((before.0, before.2), (Outcome::Passed, 2), "{name}: {before:?}");
        assert!(now.0.is_good() && now.1.starts_with(&before.1) && now.2 == before.2, "{name}: {now:?}");
    }

    // One project: the same commands and the same words.
    let one = |all: &[&'static str]| -> Vec<(&str, &str)> {
        FILES.iter().filter(|f| all.iter().any(|a| f.0.starts_with(a))).copied().collect()
    };
    let top = vec![("Makefile", "test:\n\t@echo ok\n"), ("web/Makefile", MAKE), ("web/a.js", "a\n")];
    let tests = [one(&["pytest.py", "backend/"]), vec![("qa/requirements.txt", "pytest\n")]].concat();
    for (files, change) in [
        (one(&["pytest.py", "backend/"]), edit("backend/app.py", "x = 1", "x = 1 ")),
        (one(&["pytest.py", "backend/"]), edit("backend/app.py", "x = 1", "x = 2")),
        (tests, edit("backend/app.py", "x = 1", "x = 1 ")),
        (one(&["frontend/"]), edit("frontend/a.js", "a", "bad")),
        (top, edit("web/a.js", "a", "bad")),
    ] {
        assert_eq!(try_it(&files, std::slice::from_ref(&change), true), try_it(&files, &[change], false));
    }
}

/// Two agents each change a project. What they made together is checked where the user works.
#[test]
fn the_work_of_helpers_is_checked_too() {
    needs!("make");
    let mut started = false;
    let b = Bed::new(MADE, move |req| {
        let m = req["messages"].as_array().unwrap();
        let text = req["messages"].to_string();
        if m.last().unwrap()["role"] == "tool" {
            return Reply::text("finished");
        }
        for (job, file, new) in [("left", "api/a.js", "b"), ("right", "frontend/a.js", "bad")] {
            if text.contains(&format!("{job} job\\n\\n(You are one of 2")) {
                return calls(&[edit(file, "a", new)]);
            }
        }
        if std::mem::replace(&mut started, true) {
            return Reply::text("ok");
        }
        let task = |n: &str| json!({"name": n, "task": format!("{n} job")});
        Reply::call("start_agents", json!({"agents": [task("left"), task("right")]}))
    });
    git(&b.project, &["add", "-A"]);
    git(&b.project, &["commit", "-qm", "start"]);
    assert_eq!(b.agent().turn("do both").unwrap(), Outcome::Failing);
    assert_eq!(ran(&b)[..2], want(&[(API, true), (FRONT, false)])[..]);
}
