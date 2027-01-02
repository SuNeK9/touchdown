//! What has to be installed before the tests can say something: the one next step for the user.

use crate::text::one_line;
use regex::Regex;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Programs that install packages. Where one of them is missing, it cannot install anything itself.
const TOOLS: &[&str] = &["npm", "pnpm", "yarn", "bun", "node", "npx", "corepack"];

/// The folder that the check goes to first, as in `cd web && npm test`, and how to say that.
fn place(root: &Path, line: &str) -> (PathBuf, String) {
    match crate::text::after_cd(line).filter(|(d, _)| root.join(d).is_dir()) {
        Some((d, _)) => (root.join(&d), format!(" in `{}`", one_line(&d, 80))),
        None => (root.into(), String::new()),
    }
}

fn read(dir: &Path, file: &str) -> String {
    fs::read_to_string(dir.join(file)).unwrap_or_default()
}

/// The project has no check that we can find. `dir` is where the user is, and `args` starts the ref again.
pub(super) fn no_tests(root: &Path, dir: &Path, args: &str) -> String {
    let own = crate::shell::own_command();
    let found = folders_with_tests(root, dir);
    if let Some((folder, check)) = found.first() {
        let names: Vec<String> = found.iter().take(4).map(|f| format!("`{}`", one_line(&f.0, 80))).collect();
        let line = format!("cd {} && {check}", crate::text::folder_word(folder));
        let line =
            if line.contains(['"', '$', '`']) { crate::text::quote(&line) } else { format!("\"{line}\"") };
        return format!(
            "There are no tests in the top folder of the project that Touchdown knows how to run, but there are some in {}. To run those in {}: {own} {args} --check {line}",
            names.join(", "),
            names[0]
        );
    }
    let (what, example) = match root.join("package.json").is_file() {
        true => ("package.json has no script called `test`, and there", "node --test"),
        false => ("There", "npm test"),
    };
    format!(
        "{what} are no tests here that Touchdown knows how to run. If there are, say how: {own} check \"{example}\""
    )
}

/// Whether the top folder only holds projects, so that the check found for it would run the tests of one of them
/// and say nothing about the others, or run them without the packages that are installed there.
pub(super) fn only_holds_projects(root: &Path, dir: &Path) -> bool {
    // What the same Python runs, pytest finds from the top too.
    touchdown_brain::is_loose(root)
        && folders_with_tests(root, dir).iter().any(|f| !f.1.starts_with("python3 "))
}

/// The folders, at most two deep, that have a check of their own. The one where the user is comes first.
fn folders_with_tests(root: &Path, dir: &Path) -> Vec<(String, String)> {
    let inner = ignore::WalkBuilder::new(root)
        .require_git(false)
        .max_depth(Some(2))
        .sort_by_file_name(Ord::cmp)
        .build();
    let inner = inner.flatten().filter(|e| e.file_type().is_some_and(|t| t.is_dir())).map(|e| e.into_path());
    let dir = dir.canonicalize().unwrap_or_else(|_| dir.into());
    let all: Vec<PathBuf> = dir.ancestors().map(PathBuf::from).chain(inner.take(300)).collect();
    let mut found: Vec<PathBuf> = vec![];
    // Projects first, and then folders of tests that belong to none of them.
    for project in [true, false] {
        for d in &all {
            // A folder inside of one that is listed belongs to it.
            let taken = || found.iter().any(|f| d.starts_with(f));
            let fits = || match project {
                true => touchdown_brain::is_project(d),
                false => {
                    !found.iter().any(|f| f.starts_with(d)) && touchdown_brain::check_command(d).is_some()
                }
            };
            if d != root && d.starts_with(root) && !taken() && fits() {
                found.push(d.clone());
            }
        }
    }
    found.sort_by_key(|d| all.iter().position(|a| a == d));
    let name = |d: &Path| d.strip_prefix(root).unwrap_or(d).to_string_lossy().into_owned();
    found.iter().filter_map(|d| Some((name(d), touchdown_brain::check_command(d)?))).collect()
}

/// The check did not start, because the shell did not find a program.
pub(super) fn program(root: &Path, line: &str, text: &str) -> String {
    static NAME: OnceLock<Regex> = OnceLock::new();
    let name = NAME.get_or_init(|| {
        Regex::new(r"(?m)([^\s:]+): (?:command )?not found\s*$|command not found: (\S+)\s*$")
            .expect("built-in pattern")
    });
    let name = name.captures(text).and_then(|c| c.iter().skip(1).flatten().next()).map(|m| m.as_str());
    let Some(name) = name else { return "A program that the tests need is not installed.".into() };
    let (dir, at) = place(root, line);
    let said = format!("The program `{}`, which the tests need, is not installed.", one_line(name, 60));
    match dir.join("package.json").is_file() && !dir.join("node_modules").exists() && !TOOLS.contains(&name) {
        true => format!(
            "{said} The packages of this project are not installed. Run `{} install`{at} once yourself, then try again.",
            touchdown_brain::package_tool(&dir)
        ),
        false => said,
    }
}

/// How to get a package that was not found, after a sentence that names it.
pub(super) fn package(root: &Path, line: &str, text: &str, name: &str) -> String {
    let (dir, at) = place(root, line);
    let is = |says: &[&str]| says.iter().any(|s| text.contains(&format!("{s}{name}")));
    if is(&["No module named '", "No module named ", "No package metadata was found for "]) {
        let python = python_of(line);
        return match python.and_then(|p| environment(&dir, p, false)) {
            Some(how) => format!(" To install what the project lists{at}: {how}"),
            None => String::new(),
        };
    }
    let script = ["module", "package"].iter().any(|w| is(&[&format!("Cannot find {w} '")]));
    if !(script || is(&["Failed to resolve import \""])) || !dir.join("package.json").is_file() {
        return String::new();
    }
    let name = script_package(name);
    match dir.join("node_modules").exists() && !listed(&dir, name) {
        true => format!(" package.json{at} does not list `{}`.", one_line(name, 60)),
        false => format!(
            " Run `{} install`{at} once yourself, then try again.",
            touchdown_brain::package_tool(&dir)
        ),
    }
}

/// Why a clean copy cannot be compared: the project itself is installed in the active environment (`env`), as
/// Poetry does it, and from there the copy would get the user's files, which are closed to it.
pub(super) fn far_environment(root: &Path, env: Option<PathBuf>) -> Option<String> {
    let env = env.filter(|e| e.is_dir() && !e.starts_with(root))?;
    super::leads_back(&env, root).then(|| {
        "the project is installed in a Python environment outside of its folder, and a clean copy cannot use that. With the environment in `.venv` in the project, the ref can compare".into()
    })
}

/// The package that the project asks for, that is not installed, and that is the only thing the output
/// complains about. Every failure has to be a file that could not be loaded for this reason. With any other
/// error next to it, or a test that ran and failed, there is no name, because that can be a real break.
/// Only for tools whose output says enough: Vitest, Jest and pytest.
pub(super) fn only_absent<'a>(root: &Path, line: &str, text: &'a str, failed: &[String]) -> Option<&'a str> {
    static ERROR: OnceLock<Regex> = OnceLock::new();
    static FAILED: OnceLock<Regex> = OnceLock::new();
    let (dir, _) = place(root, line);
    let first = super::absent(text)?;
    let bad = FAILED.get_or_init(|| {
        Regex::new(r"(?m)^\s*Tests:?\s.*\b[1-9]\d* failed|\b[1-9]\d* failed\b.* in [\d.]+s|^FAILED ")
            .expect("built-in pattern")
    });
    if bad.is_match(text) {
        return None;
    }
    let begins = |s: &str| text.lines().any(|l| l.starts_with(s));
    // A step before or after pytest can be broken too.
    let alone = steps(line).is_some_and(|s| s.len() == 1);
    if python_of(line).is_some() && (begins("ERROR ") || begins("ImportError while loading conftest")) {
        // `a.b` is what Python says when `a` is there and has no `b`.
        let gone = |l: &str| super::absent(l).is_some_and(|m| !m.contains('.') && asked(&dir, m));
        let why: Vec<&str> = text.lines().filter(|l| l.starts_with("E ")).collect();
        let files = text.lines().filter(|l| l.starts_with("ERROR ")).count();
        // Then other tests did not run, and one of them could be broken.
        if !alone || text.contains(" Interrupted: ") || text.contains(" stopping after ") {
            return None;
        }
        // One for each file that could not be loaded.
        let all = why.len() >= files && !why.is_empty() && why.into_iter().all(gone);
        return (all && failed.iter().all(|f| !f.contains("::"))).then_some(first);
    }
    // Vitest says one error once for several files, and Jest for each.
    let vitest = text.lines().any(|l| l.trim_start().starts_with("Test Files "));
    if !(vitest || begins("Test Suites: ")) || !failed.is_empty() || !only_script_tests(&dir, line) {
        return None;
    }
    let gone = |l: &str| {
        super::absent(l).map(script_package).is_some_and(|p| {
            listed(&dir, p) && fs::symlink_metadata(dir.join("node_modules").join(p)).is_err()
        })
    };
    let error = r"(?i)error\b|cannot find (module|package) |failed to resolve import ";
    let error = ERROR.get_or_init(|| Regex::new(error).expect("built-in pattern"));
    let why: Vec<&str> =
        text.lines().filter(|l| error.is_match(l) && !l.starts_with("Serialized Error: {")).collect();
    let suites = text.lines().filter(|l| l.trim().ends_with("Test suite failed to run")).count();
    (!why.is_empty() && why.len() >= suites && why.into_iter().all(gone)).then_some(first)
}

/// The steps of a plain chain like `a && b`, without a `cd` at its start. `None` for anything else, because
/// there a step can fail without a trace, or not run at all.
fn steps(line: &str) -> Option<Vec<String>> {
    let line = line.trim();
    let rest = crate::text::after_cd(line);
    let steps = super::plain_steps(&format!("true && {}", rest.map_or(line, |r| r.1)))?;
    Some(steps[1..].to_vec())
}

/// Whether the check is Vitest or Jest alone, or after steps that only read the code, and goes on to its end.
/// Otherwise something that did not run, or that nobody can see here, could be broken.
fn only_script_tests(dir: &Path, line: &str) -> bool {
    /// Before a program: what starts it.
    const START: &[&str] = &["npx", "bunx", "pnpm", "yarn", "exec", "cross-env", "node"];
    const READ: &[&str] = &["tsc", "vue-tsc", "eslint", "prettier", "biome", "oxlint"];
    let v: serde_json::Value = serde_json::from_str(&read(dir, "package.json")).unwrap_or_default();
    let Some(mut all) = steps(line) else { return false };
    if let [one] = &all[..]
        && let Some(name) = super::script_of(one)
    {
        if ["pre", "post"].iter().any(|w| v["scripts"].get(format!("{w}{name}")).is_some()) {
            return false;
        }
        let Some(script) = v["scripts"][name].as_str().and_then(steps) else { return false };
        all = script;
    }
    let program = |step: &str| {
        let mut words = step.split_whitespace();
        let word = words.find(|w| !w.contains('=') && !w.starts_with('-') && !START.contains(w));
        let file = word.unwrap_or_default().rsplit('/').next().unwrap_or_default();
        file.split('.').next().unwrap_or_default().to_string()
    };
    let Some((last, before)) = all.split_last() else { return false };
    let mut settings = fs::read_dir(dir).into_iter().flatten().flatten().filter(|e| {
        let name = e.file_name().to_string_lossy().into_owned();
        name == "package.json"
            || ["jest.config.", "vite.config.", "vitest."].iter().any(|s| name.starts_with(s))
    });
    ["vitest", "jest"].contains(&&*program(last))
        && before.iter().all(|s| READ.contains(&&*program(s)))
        && !line.contains("bail")
        && !settings.any(|e| fs::read_to_string(e.path()).is_ok_and(|t| t.contains("bail")))
}

/// Whether a list of Python packages names this module. Many packages have another name than their module, and
/// then the answer is no.
fn asked(dir: &Path, module: &str) -> bool {
    let same = |s: &str| s.to_lowercase().replace(['-', '.'], "_");
    let module = same(module);
    let entry = |l: &str| {
        let l = l.trim_start_matches([' ', '\t', '"', '\'', '[']);
        let end = l.find(|c: char| !c.is_ascii_alphanumeric() && !"-_.".contains(c)).unwrap_or(l.len());
        same(&l[..end]) == module
    };
    let lists = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned());
    let lists = lists.filter(|n| n.contains("requirements") && n.ends_with(".txt"));
    lists.map(|n| read(dir, &n)).any(|t| t.lines().any(entry)) || in_project(dir, &entry)
}

/// The same for pyproject.toml, which holds them in a few places.
fn in_project(dir: &Path, entry: &dyn Fn(&str) -> bool) -> bool {
    let v: toml::Table = read(dir, "pyproject.toml").parse().unwrap_or_default();
    let at = |keys: &[&str]| {
        let mut v = v.get(keys[0]);
        for k in &keys[1..] {
            v = v.and_then(|x| x.get(k));
        }
        v.cloned()
    };
    let list = |v: &toml::Value| v.as_array().is_some_and(|a| a.iter().filter_map(|x| x.as_str()).any(entry));
    let groups = |v: Option<toml::Value>| v.and_then(|v| v.as_table().cloned()).unwrap_or_default();
    at(&["project", "dependencies"]).is_some_and(|v| list(&v))
        || groups(at(&["project", "optional-dependencies"])).values().any(list)
        || groups(at(&["dependency-groups"])).values().any(list)
        || groups(at(&["tool", "poetry", "dependencies"])).keys().any(|k| entry(k))
        || groups(at(&["tool", "poetry", "group"])).values().any(|g| {
            g.get("dependencies").and_then(|d| d.as_table()).is_some_and(|d| d.keys().any(|k| entry(k)))
        })
}

/// `zod/v4` belongs to the package `zod`, and `@a/b/c` to `@a/b`.
fn script_package(name: &str) -> &str {
    let parts = if name.starts_with('@') { 2 } else { 1 };
    name.match_indices('/').nth(parts - 1).map_or(name, |(at, _)| &name[..at])
}

/// Whether package.json asks for this package.
fn listed(dir: &Path, name: &str) -> bool {
    let v: serde_json::Value = serde_json::from_str(&read(dir, "package.json")).unwrap_or_default();
    ["dependencies", "devDependencies", "optionalDependencies", "peerDependencies"]
        .iter()
        .any(|k| v[k].get(name).is_some())
}

fn python_of(line: &str) -> Option<&str> {
    static LINE: OnceLock<Regex> = OnceLock::new();
    let line_ =
        LINE.get_or_init(|| Regex::new(r"^(?:cd \S+ && )?(\S*python[\d.]*) ").expect("built-in pattern"));
    Some(line_.captures(line.trim())?.get(1)?.as_str())
}

/// What to say when `python` does not have pytest.
pub(super) fn pytest(root: &Path, line: &str, python: &str) -> String {
    let (dir, at) = place(root, line);
    let how = environment(&dir, python, true).unwrap_or_default();
    format!(
        "No tests ran. This project uses pytest, and `{python}` does not have it. Install it{at}, with all that your tests need: {how}"
    )
}

/// The command that installs what the tests need, for the tool that this project uses. Without `anyway` only
/// if the project says somewhere what it needs.
fn environment(dir: &Path, python: &str, anyway: bool) -> Option<String> {
    let has = |f: &str| dir.join(f).is_file();
    let project = read(dir, "pyproject.toml");
    if has("uv.lock") {
        return Some("uv sync".into());
    }
    if has("pdm.lock") {
        return Some("pdm install".into());
    }
    // These two keep the packages far from the project, where the check finds them only when they start it.
    let far = |install: &str, tool: &str| match python.contains('/') {
        true => install.into(),
        false => format!("{install}, and then start it with: {tool} run {} ref", crate::shell::own_command()),
    };
    if has("poetry.lock") || project.contains("[tool.poetry]") {
        return Some(far("poetry install", "poetry"));
    }
    if has("Pipfile") {
        return Some(far("pipenv install --dev", "pipenv"));
    }
    let list = touchdown_brain::pytest_list(dir);
    let what = match list {
        Some(f) => format!("-r {}", crate::text::join_words(&[f])),
        None if has("requirements.txt") => "-r requirements.txt pytest".into(),
        None if project.contains("[build-system]") || has("setup.py") => "-e . pytest".into(),
        None if anyway => "pytest".into(),
        None => return None,
    };
    // An environment that uv made has no pip.
    if python.starts_with(".venv/") && read(dir, ".venv/pyvenv.cfg").lines().any(|l| l.starts_with("uv = ")) {
        return Some(format!("uv pip install {what}"));
    }
    let active = ["VIRTUAL_ENV", "CONDA_PREFIX"].iter().any(|v| std::env::var_os(v).is_some());
    Some(match python.contains('/') || active {
        true => format!("{python} -m pip install {what}"),
        // Many systems let pip install nothing outside such a folder, and the check looks there first.
        false => format!("{python} -m venv .venv && .venv/bin/python -m pip install {what}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str, files: &[(&str, &str)]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("td-install-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for (f, text) in files {
            fs::create_dir_all(dir.join(f).parent().unwrap()).unwrap();
            fs::write(dir.join(f), text).unwrap();
        }
        dir
    }

    #[test]
    fn each_python_tool_gets_its_own_command() {
        let project = "[project]\nname = \"a\"\n";
        for (i, (files, python, want)) in [
            (vec![("uv.lock", ""), ("pyproject.toml", project)], "python3", "uv sync"),
            (vec![("pdm.lock", "")], "python3", "pdm install"),
            (vec![("poetry.lock", "")], ".venv/bin/python", "poetry install"),
            (
                vec![("requirements.txt", "pytest\n")],
                "venv/bin/python",
                "venv/bin/python -m pip install -r requirements.txt",
            ),
            (
                vec![("requirements.txt", "flask\n")],
                ".venv/bin/python",
                ".venv/bin/python -m pip install -r requirements.txt pytest",
            ),
            (vec![("setup.py", "")], ".venv/bin/python", ".venv/bin/python -m pip install -e . pytest"),
            (
                vec![("requirements.txt", "pytest\n"), (".venv/pyvenv.cfg", "home = /x\nuv = 0.9.1\n")],
                ".venv/bin/python",
                "uv pip install -r requirements.txt",
            ),
            (vec![("pyproject.toml", project)], ".venv/bin/python", ".venv/bin/python -m pip install pytest"),
        ]
        .into_iter()
        .enumerate()
        {
            let dir = folder(&format!("py{i}"), &files);
            assert_eq!(environment(&dir, python, true).as_deref(), Some(want), "{files:?}");
            fs::remove_dir_all(dir).unwrap();
        }
        // The packages of these two are far away, so the ref has to be started by them.
        for (tool, file, text) in
            [("poetry", "pyproject.toml", "[tool.poetry]\nname = \"a\"\n"), ("pipenv", "Pipfile", "")]
        {
            let dir = folder(tool, &[(file, text)]);
            let how = environment(&dir, "python3", true).unwrap();
            assert!(
                how.starts_with(&format!("{tool} install")) && how.contains(&format!("{tool} run ")),
                "{how}"
            );
            assert!(how.ends_with(" ref"), "{how}");
            fs::remove_dir_all(dir).unwrap();
        }
        // Where the project does not say what it needs, there is no command to give.
        let dir = folder("none", &[("a.py", "")]);
        assert_eq!(environment(&dir, ".venv/bin/python", false), None);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn says_when_the_project_is_installed_far_away() {
        let note = "lib/python3.12/site-packages/_shop.pth";
        let (root, env) =
            (folder("far-project", &[("src/a.py", "")]), folder("far-env", &[(note, "/elsewhere\n")]));
        assert_eq!(far_environment(&root, None), None);
        assert_eq!(far_environment(&root, Some(env.clone())), None);
        fs::write(env.join(note), format!("{}\n", root.join("src").display())).unwrap();
        assert!(far_environment(&root, Some(env.clone())).unwrap().contains("in `.venv` in the project"));
        // This one comes along into the copy.
        fs::create_dir_all(root.join("venv/lib/python3.12/site-packages")).unwrap();
        fs::copy(env.join(note), root.join("venv").join(note)).unwrap();
        assert_eq!(far_environment(&root, Some(root.join("venv"))), None);
        fs::remove_dir_all(root).unwrap();
        fs::remove_dir_all(env).unwrap();
    }

    #[test]
    fn finds_the_package_of_a_module() {
        for (module, package) in [("zod", "zod"), ("zod/v4", "zod"), ("@a/b", "@a/b"), ("@a/b/c/d", "@a/b")] {
            assert_eq!(script_package(module), package);
        }
    }

    #[test]
    fn names_the_program_that_is_missing() {
        let dir = folder("sh", &[("package.json", "{}"), ("web/package.json", "{}"), ("web/yarn.lock", "")]);
        for text in [
            "sh: vitest: command not found\n",
            "sh: 1: vitest: not found\n",
            "zsh:1: command not found: vitest",
        ] {
            let said = program(&dir, "npm test", text);
            assert!(said.contains("`vitest`") && said.contains("Run `npm install` once"), "{said}");
        }
        let said = program(&dir, "cd web && yarn test", "/bin/sh: jest: command not found\n");
        assert!(said.contains("Run `yarn install` in `web` once"), "{said}");
        // It cannot install itself, and what is there already does not help.
        let said = program(&dir, "npm test", "sh: npm: command not found\n");
        assert_eq!(said, "The program `npm`, which the tests need, is not installed.");
        fs::create_dir(dir.join("node_modules")).unwrap();
        let said = program(&dir, "npm test", "sh: docker: command not found\n");
        assert_eq!(said, "The program `docker`, which the tests need, is not installed.");
        fs::remove_dir_all(dir).unwrap();
    }
}
