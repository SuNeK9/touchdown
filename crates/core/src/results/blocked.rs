//! What the output says about something that the sandbox or this computer does not give, and which test
//! says it. This is only a hint: a test that the change broke can say the same.

use crate::referee::outside;
use regex::Regex;
use std::collections::BTreeMap;

macro_rules! re {
    ($pattern:expr) => {{
        static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
        RE.get_or_init(|| Regex::new($pattern).expect("built-in pattern"))
    }};
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Blocked {
    /// Failed tests that have a part of the output of their own, and the line there that says it. If a name
    /// has several parts, each of them has to say it.
    pub own: BTreeMap<String, Option<String>>,
    /// Such lines outside all of these parts. Nobody knows which test they belong to.
    pub loose: Vec<String>,
}

/// The tools whose output has a part for each failure.
#[derive(Clone, Copy, PartialEq)]
enum Tool {
    Cargo,
    Pytest,
    Unittest,
    Go,
    Jest,
    Vitest,
    Tap,
    Node,
}

struct Part<'a> {
    tool: Tool,
    /// The test, as the tool writes it there.
    name: String,
    /// How far in its first line stands.
    deep: usize,
    lines: Vec<&'a str>,
}

impl Part<'_> {
    /// Whether this failed test is the one that this part is about.
    fn is(&self, failed: &str) -> bool {
        match self.tool {
            // `a.py::Class::test` has the heading `Class.test`.
            Tool::Pytest => failed.split_once("::").is_some_and(|(_, n)| n.replace("::", ".") == self.name),
            // Here the name also has the file and the groups. If two tests have the same title, both have to say it.
            Tool::Tap | Tool::Node => {
                failed.strip_suffix(self.name.as_str()).is_some_and(|r| r.is_empty() || r.ends_with(" › "))
            }
            _ => failed == self.name,
        }
    }

    /// The line that says it. Not one that shows the code around the failure, or what a test looks for.
    fn says(&self) -> Option<String> {
        let mut captured = false;
        let shown = |l: &&&str| match self.tool {
            Tool::Pytest => {
                captured |= re!(r"^-+ Captured .* -+$").is_match(l);
                captured || l.starts_with("E  ")
            }
            Tool::Unittest => !l.starts_with("  "),
            Tool::Jest | Tool::Vitest => !re!(r"^\s*>?\s*\d* ?\|").is_match(l),
            _ => true,
        };
        let wants =
            re!(r"(?i)\bassert|\bexpected\b|\bwant(ed)?\b|^\s*(received|left|right):|^(E\s)?\s*[-+] ");
        let mut lines = self.lines.iter().filter(shown).filter(|l| !wants.is_match(l));
        lines.find(|l| outside(l).is_some()).map(|l| l.trim().to_string())
    }
}

/// The parts, and all other lines.
fn parts(text: &str) -> (Vec<Part<'_>>, Vec<&str>) {
    let deep = |l: &str| l.len() - l.trim_start().len();
    let (mut done, mut rest) = (vec![], vec![]);
    let mut open: Option<Part> = None;
    let mut shared: Vec<String> = vec![];
    // The heading of Jest above a test names the file, and Node lists its failures at the end.
    let (mut file, mut list) = (String::new(), false);
    let lines: Vec<&str> = text.lines().collect();
    for (i, l) in lines.iter().enumerate() {
        list |= *l == "✖ failing tests:";
        let vitest = re!(r"^ FAIL +((?:\S+ +)?\S+\.\w+ > .+?)\s*$").captures(l);
        if let Some(c) = re!(r"^ ?FAIL +(\S.*?)(?: \([\d.]+ ?m?s[^()]*\))?$").captures(l) {
            file = c[1].to_string();
        }
        let start = |tool, name: &str| Some(Part { tool, name: name.into(), deep: deep(l), lines: vec![] });
        let after = lines.get(i + 1).copied().unwrap_or("");
        let new = if let Some(c) = re!(r"^---- (\S.*?)(?: - should panic)? stdout ----$").captures(l) {
            start(Tool::Cargo, &c[1])
        } else if let Some(c) = re!(r"^_{2,} (?:ERROR at (?:setup|teardown) of )?(\S.*?) _{2,}$").captures(l)
        {
            start(Tool::Pytest, &c[1])
        } else if let Some(c) =
            re!(r"^(?:FAIL|ERROR): (\S+) \(.*\)").captures(l).filter(|_| after.starts_with("-----"))
        {
            start(Tool::Unittest, &c[1])
        } else if let Some(c) = re!(r"^\s*--- FAIL: (\S+) \(").captures(l) {
            start(Tool::Go, &c[1])
        } else if let Some(c) = re!(r"^  ● (\S.*?) *$").captures(l) {
            (!file.is_empty() && !super::runs::is_jests_own(&c[1]))
                .then(|| start(Tool::Jest, &format!("{file} › {}", &c[1])))
                .flatten()
        } else if let Some(c) = vitest {
            start(Tool::Vitest, &c[1].split_whitespace().collect::<Vec<_>>().join(" "))
        } else if let Some(c) = re!(r"^\s*not ok \d+ - (.+?)(?: # .*)?$").captures(l) {
            start(Tool::Tap, &c[1].replace("\\#", "#"))
        } else if let Some(c) = re!(r"^✖ (.+?) \(\d[\d.]*ms\)$").captures(l).filter(|_| list) {
            start(Tool::Node, &c[1])
        } else {
            None
        };
        let ends = |p: &Part| match p.tool {
            Tool::Cargo => *l == "failures:" || l.starts_with("test result: "),
            Tool::Pytest => re!(r"^={3,}.*={3,}$").is_match(l),
            Tool::Unittest => l.starts_with("=====") || l.starts_with("Ran "),
            // What it says stands further in than its name. When a test panics, Go names it last of all and
            // then says why, in older versions twice. Without `[recovered` something else panicked, and nobody
            // knows for which test.
            Tool::Go => {
                let why = l.starts_with("panic: ") && l.contains(" [recovered") || l.starts_with("\tpanic: ");
                !l.is_empty() && deep(l) <= p.deep && !why
            }
            Tool::Jest => {
                l.starts_with("  ● ") || re!(r"^(?: ?(?:PASS|FAIL) |Test Suites: |Tests: )").is_match(l)
            }
            Tool::Vitest => l.starts_with("⎯⎯"),
            Tool::Tap => l.trim() == "..." || !l.is_empty() && deep(l) <= p.deep,
            Tool::Node => l.starts_with("test at "),
        };
        if new.is_some() || open.as_ref().is_some_and(ends) {
            // Vitest puts the names of tests that fail in the same way under each other.
            let mut p = open.take();
            if let Some(p) =
                p.as_mut().filter(|p| p.tool == Tool::Vitest && p.lines.is_empty() && new.is_some())
            {
                shared.push(std::mem::take(&mut p.name));
            } else if let Some(p) = p {
                for name in shared.drain(..) {
                    done.push(Part { name, tool: p.tool, deep: p.deep, lines: p.lines.clone() });
                }
                done.push(p);
            }
        }
        match (new, &mut open) {
            (Some(p), _) => open = Some(p),
            (None, Some(p)) => p.lines.push(l),
            _ => rest.push(*l),
        }
    }
    done.extend(open);
    (done, rest)
}

/// `failed` are the names of the tests that failed.
pub(crate) fn read(text: &str, failed: &[String]) -> Blocked {
    let (parts, rest) = parts(text);
    let mut own = BTreeMap::new();
    for name in failed {
        let said: Vec<Option<String>> = parts.iter().filter(|p| p.is(name)).map(Part::says).collect();
        if let Some(first) = said.first() {
            own.insert(name.clone(), first.clone().filter(|_| said.iter().all(Option::is_some)));
        }
    }
    Blocked {
        own,
        loose: rest.into_iter().filter(|l| outside(l).is_some()).map(|l| l.trim().into()).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::read;

    /// The first test was not allowed to do something, the second is simply wrong.
    #[track_caller]
    fn apart(text: &str, closed: &str, wrong: &str) {
        let b = read(text, &[closed.into(), wrong.into()]);
        assert!(b.own[closed].is_some(), "{b:?}");
        assert!(b.own[wrong].is_none(), "{b:?}");
        assert!(b.loose.is_empty(), "{b:?}");
    }

    #[test]
    fn knows_which_test_was_not_allowed() {
        apart(
            "failures:\n\n---- a::closed stdout ----\n\nthread 'a::closed' (1) panicked at a.rs:18:60:\n\
             Err value: Os { code: 1, kind: PermissionDenied, message: \"Operation not permitted\" }\n\n\
             ---- wrong stdout ----\n\nthread 'wrong' (2) panicked at a.rs:20:5:\nassertion failed: false\n\n\n\
             failures:\n    a::closed\n    wrong\n",
            "a::closed",
            "wrong",
        );
        apart(
            "=================================== FAILURES ===================================\n\
             _________________________________ T.test_closed _________________________________\n\n\
             >       open('.env')\nE       PermissionError: [Errno 1] Operation not permitted: '.env'\n\n\
             a.py:4: PermissionError\n\
             __________________________________ test_wrong ___________________________________\n\n\
             >       assert 'permission denied' in say()\nE       AssertionError: assert False\n\n\
             =========================== short test summary info ============================\n",
            "a.py::T::test_closed",
            "a.py::test_wrong",
        );
        apart(
            "======================================================================\n\
             ERROR: test_a (test_u.T)\n\
             ----------------------------------------------------------------------\n\
             Traceback (most recent call last):\n  File \"test_u.py\", line 3, in test_a\n\
             PermissionError: [Errno 1] Operation not permitted\n\n\
             ======================================================================\n\
             FAIL: test_b (test_u.T)\n\
             ----------------------------------------------------------------------\n\
             Traceback (most recent call last):\n    self.assertIn('permission denied', say())\n\
             AssertionError: 1 != 2\n\n\
             ----------------------------------------------------------------------\nRan 2 tests in 0.000s\n",
            "test_a",
            "test_b",
        );
        apart(
            "--- FAIL: TestClosed (0.00s)\n    a_test.go:9: open .env: operation not permitted\n\
             --- FAIL: TestWrong (0.00s)\n    a_test.go:14: got 1\nFAIL\nFAIL\tx\t0.1s\n",
            "TestClosed",
            "TestWrong",
        );
        apart(
            "FAIL ./a.test.js\n  ● all › closed\n\n    EPERM: operation not permitted, open '.env'\n\n\
             \u{20}   > 3 |   fs.writeFileSync('.env', '')\n\n  ● all › wrong\n\n    expect(received).toBe(expected)\n\n\
             \u{20}   > 7 |   expect(say()).toBe('permission denied')\n\nTests:       2 failed, 2 total\n",
            "./a.test.js › all › closed",
            "./a.test.js › all › wrong",
        );
        // Real output of Jest without `describe`, and of Vitest 5.1.2 on Linux.
        apart(
            "FAIL ./first.test.js\n  ● adds 2 and 2\n\n    EACCES: permission denied, open '.env'\n\n\
             \u{20}     at add (first.test.js:5:14)\n\n  ● old\n\n    expect(received).toBe(expected) // Object.is equality\n\n\
             \u{20}   Expected: \"Permission denied\"\n    Received: \"fine\"\n\nTest Suites: 1 failed, 1 total\n",
            "./first.test.js › adds 2 and 2",
            "./first.test.js › old",
        );
        let vitest = "⎯⎯⎯⎯⎯⎯⎯ Failed Tests 2 ⎯⎯⎯⎯⎯⎯⎯\n\n FAIL  first.test.js > all > works\n\
             AssertionError: expected +0 to be 4 // Object.is equality\n\n- Expected\n+ Received\n\n- 4\n+ 0\n\n\
             \u{20}❯ first.test.js:7:27\n      5| describe('all', () => {\n      6|   it('Permission denied', () => {\n\n\
             ⎯⎯⎯⎯⎯⎯⎯⎯[1/2]⎯\n\n FAIL  fresh.test.js > all > home\n\
             Error: EROFS: read-only file system, open '/home/runner/aim.txt'\n ❯ fresh.test.js:7:8\n\n⎯⎯⎯⎯⎯⎯⎯⎯[2/2]⎯\n";
        apart(vitest, "fresh.test.js > all > home", "first.test.js > all > works");
        let two = vitest.replace(" FAIL  fresh", " FAIL  fresh.test.js > all > other\n FAIL  fresh");
        apart(&two, "fresh.test.js > all > other", "first.test.js > all > works");
        apart(&two, "fresh.test.js > all > home", "first.test.js > all > works");
        apart(
            "    not ok 1 - closed\n      ---\n      error: \"EPERM: operation not permitted, open 'x'\"\n      ...\n\
             not ok 2 - plain bad\n  ---\n  error: 'no'\n  ...\n1..2\n",
            "closed",
            "plain bad",
        );
        apart(
            "✖ failing tests:\n\ntest at a.mjs:2:36\n✖ closed (0.2ms)\n  [Error: EPERM: operation not permitted]\n\n\
             test at a.mjs:3:1\n✖ plain bad (0.2ms)\n  Error: no\n",
            "closed",
            "plain bad",
        );
    }

    #[test]
    fn a_panic_in_go_belongs_to_the_test_that_go_names_last() {
        let (wrong, trace) =
            ("--- FAIL: TestWrong (0.00s)\n    a_test.go:14: got 1\n", "\ngoroutine 7 [running]:\n");
        let panic = "panic: open /home/runner/aim.txt: read-only file system";
        for end in [" [recovered, repanicked]\n", " [recovered]\n\tpanic: open: read-only file system\n"] {
            let text = format!("{wrong}--- FAIL: TestHome (0.00s)\n{panic}{end}{trace}FAIL\tx\t0.1s\n");
            apart(&text, "TestHome", "TestWrong");
            let text = format!(
                "--- FAIL: TestAll (0.00s)\n    --- FAIL: TestAll/wrong (0.00s)\n        a_test.go:14: got 1\n\
                 \u{20}   --- FAIL: TestAll/home (0.00s)\n{panic}{end}{trace}"
            );
            apart(&text, "TestAll/home", "TestAll/wrong");
        }
        // Here a goroutine panicked, and the test above it only failed earlier.
        let b = read(&format!("{wrong}{panic}\n{trace}"), &["TestWrong".into()]);
        assert!(b.own["TestWrong"].is_none() && b.loose.len() == 1, "{b:?}");
    }

    #[test]
    fn one_part_that_says_nothing_speaks_against_the_name() {
        let part = |s: &str| format!("---- same stdout ----\n{s}\n\nfailures:\n    same\n");
        let closed = part("Operation not permitted");
        assert!(read(&closed, &["same".into()]).own["same"].is_some());
        assert!(read(&(closed + &part("assertion failed")), &["same".into()]).own["same"].is_none());
    }

    #[test]
    fn what_a_test_looks_for_is_no_sign() {
        let none = |text: &str, name: &str| assert_eq!(read(text, &[name.into()]).own[name], None, "{text}");
        none(
            "--- FAIL: TestSay (0.00s)\n    a_test.go:12: got \"fine\", want \"Operation not permitted\"\nFAIL\n",
            "TestSay",
        );
        none(
            "✖ failing tests:\n\ntest at a.mjs:3:1\n✖ says (0.2ms)\n  AssertionError: not equal\n\
             \u{20} + 'fine'\n  - 'Operation not permitted'\n",
            "says",
        );
        none(
            "____ test_say ____\n\n>       assert say() == 'x'\nE       AssertionError: no\n\
             E         - Operation not permitted\nE         + fine\n",
            "a.py::test_say",
        );
    }

    #[test]
    fn what_belongs_to_no_test_is_loose() {
        let b = read("connect ECONNREFUSED 127.0.0.1:5432\n  1) login\n", &["login".into()]);
        assert!(b.own.is_empty() && b.loose.len() == 1, "{b:?}");
        // Who printed this is not known either.
        let b = read("  ● Console\n\n    EPERM: operation not permitted\n", &[]);
        assert_eq!(b.loose.len(), 1, "{b:?}");
    }
}
