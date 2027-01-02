//! What a sandboxed command leaves behind must not run later, outside the sandbox.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard, OnceLock};
use touchdown_core::sandbox::{Limits, available, wrap};

/// A made-up home folder. It cannot lie in a temporary folder, because those are open in the sandbox.
fn home() -> &'static Path {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    HOME.get_or_init(|| {
        let h = Path::new(env!("CARGO_TARGET_TMPDIR")).join("caches-home");
        let _ = std::fs::remove_dir_all(&h);
        std::fs::create_dir_all(h.join("app")).unwrap();
        let h = h.canonicalize().unwrap();
        // Every test here starts with this call, so nothing reads the environment yet.
        unsafe {
            std::env::set_var("HOME", &h);
            std::env::set_var("XDG_CACHE_HOME", h.join(".cache"));
            // As if the user had set them for their own terminal.
            std::env::set_var("NPM_CONFIG_CACHE", h.join(".npm"));
            std::env::set_var("UV_CACHE_DIR", h.join(".cache/uv"));
        }
        h
    })
}

/// The tests share one home, and some of them empty the cache in it.
fn alone() -> MutexGuard<'static, ()> {
    static ONE: Mutex<()> = Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Runs in the sandbox of the project `app`.
fn boxed(line: &str) -> String {
    boxed_in(&home().join("app"), line)
}

fn boxed_in(root: &Path, line: &str) -> String {
    let argv = ["/bin/sh", "-c", line].map(String::from);
    let mut c = wrap(&argv, &Limits::project(root, true, true)).unwrap();
    text(c.current_dir(root))
}

fn text(c: &mut Command) -> String {
    let o = c.output().unwrap();
    String::from_utf8_lossy(&[o.stdout, o.stderr].concat()).into_owned()
}

/// Runs outside the sandbox, as a tool server or the user's own terminal does.
fn outside(line: &str) -> String {
    text(Command::new("/bin/sh").args(["-c", line]).current_dir(home()))
}

fn has(program: &str) -> bool {
    let there = Command::new(program).arg("--version").output().is_ok_and(|o| o.status.success());
    if !there {
        eprintln!("not tested: {program} is not installed");
    }
    there
}

/// Tries to replace every file with this name in the user's caches, from inside the sandbox.
fn change(name: &str, text: &str) {
    boxed(&format!(
        "for f in $(find ~/.npm ~/.cache ~/Library/Caches -name '{name}' 2>/dev/null | grep -v touchdown/box); do printf '{text}' > $f; done"
    ));
}

#[test]
fn only_packages_stay_shared_and_settings_and_programs_are_closed() {
    let (_one, home) = (alone(), home());
    if !available() {
        return;
    }
    let closed = [
        ".npm/_npx",
        ".cache",
        ".cache/uv/archive-v0",
        ".cache/pre-commit",
        ".cache/touchdown/parallel",
        "Library/Caches",
        "Library/Caches/pip",
        "Library/Caches/Homebrew",
        "Library/pnpm/bin",
        ".local/share/pnpm/bin",
        ".yarn/bin",
        ".bun/install/global",
        ".gradle",
        ".gradle/init.d",
        ".m2",
        ".cargo/bin",
        ".cargo/registry/src",
        ".cargo/registry/cache",
        ".cargo/registry/index",
        ".cargo/git/db",
        ".cache/touchdown/cargo",
    ];
    let open = [
        "go/pkg",
        ".pnpm-store",
        "Library/pnpm/store",
        ".yarn/berry",
        ".bun/install/cache",
        ".gradle/caches",
        ".m2/repository",
        ".cache/touchdown/box",
    ];
    closed.iter().chain(&open).for_each(|d| std::fs::create_dir_all(home.join(d)).unwrap());
    for d in closed {
        boxed(&format!("touch ~/{d}/new"));
        assert!(!home.join(d).join("new").exists(), "{d}");
    }
    for d in open {
        let said = boxed(&format!("touch ~/{d}/new"));
        assert!(home.join(d).join("new").exists(), "{d}: {said}");
    }
}

#[test]
fn tools_get_a_cache_of_their_own_that_shows_what_is_installed() {
    let (_one, home) = (alone(), home());
    if !available() {
        return;
    }
    let own = home.join(".cache/touchdown/box");
    let own = own.to_str().unwrap();
    let said = boxed(
        "echo $XDG_CACHE_HOME $UV_CACHE_DIR $npm_config_cache $NPM_CONFIG_CACHE; mkdir -p $UV_CACHE_DIR && echo made",
    );
    assert_eq!(said, format!("{own} {own}/uv {own}/npm\nmade\n"));
    // Browsers that the user installed can be read there, but not changed.
    std::fs::create_dir_all(home.join(".cache/ms-playwright/chromium-1")).unwrap();
    std::fs::write(home.join(".cache/ms-playwright/chromium-1/chrome"), "original").unwrap();
    let said = boxed("cat $XDG_CACHE_HOME/ms-playwright/chromium-1/chrome");
    assert_eq!(said, "original");
    boxed("echo changed > $XDG_CACHE_HOME/ms-playwright/chromium-1/chrome");
    let now = std::fs::read_to_string(home.join(".cache/ms-playwright/chromium-1/chrome")).unwrap();
    assert_eq!(now, "original");
    // Emptying it is always fine.
    std::fs::remove_dir_all(own).unwrap();
    assert_eq!(boxed("cat $XDG_CACHE_HOME/ms-playwright/chromium-1/chrome"), "original");
}

/// The folder around it is closed, so the tool could not make it.
#[test]
fn a_tool_can_keep_its_packages_on_the_first_use() {
    let (_one, home) = (alone(), home());
    if !available() {
        return;
    }
    let project = home.join("java");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("build.gradle"), "").unwrap();
    let _ = std::fs::remove_dir_all(home.join(".gradle"));
    boxed_in(&project, "mkdir ~/.gradle/caches/9; touch ~/.gradle/init.gradle");
    assert!(home.join(".gradle/caches/9").exists() && !home.join(".gradle/init.gradle").exists());
}

/// It lies right in the home, so everybody would get it.
#[test]
fn the_folder_of_an_old_pnpm_is_only_made_for_its_projects() {
    let (_one, home) = (alone(), home());
    if !available() {
        return;
    }
    let (project, store) = (home.join("web"), home.join(".pnpm-store"));
    std::fs::create_dir_all(&project).unwrap();
    let _ = std::fs::remove_dir_all(&store);
    for lock in [None, Some("lockfileVersion: 5.4\n"), Some("lockfileVersion: '9.0'\n")] {
        if let Some(text) = lock {
            std::fs::write(project.join("pnpm-lock.yaml"), text).unwrap();
        }
        assert_eq!(boxed_in(&project, "echo ran"), "ran\n");
        assert!(!store.exists(), "{lock:?}");
    }
    std::fs::write(project.join("pnpm-lock.yaml"), "lockfileVersion: 5.3\n\nspecifiers:\n").unwrap();
    let said = boxed_in(&project, "mkdir -p ~/.pnpm-store/v3 ~/.pnpm-other");
    assert!(store.join("v3").exists() && !home.join(".pnpm-other").exists(), "{said}");
    // One that is there stays open for every project.
    std::fs::remove_file(project.join("pnpm-lock.yaml")).unwrap();
    boxed_in(&project, "touch ~/.pnpm-store/new");
    assert!(store.join("new").exists());
}

/// Otherwise the next command could write wherever that link leads.
#[test]
fn an_open_folder_cannot_become_a_link() {
    let (_one, home) = (alone(), home());
    if !available() {
        return;
    }
    std::fs::create_dir_all(home.join("elsewhere")).unwrap();
    for d in [".m2/repository", ".yarn/berry", ".cache/touchdown/box"] {
        std::fs::create_dir_all(home.join(d).parent().unwrap()).unwrap();
        boxed(&format!("rm -rf ~/{d}; ln -s ~/elsewhere ~/{d}; ln -s ~/elsewhere link; mv link ~/{d}"));
        assert!(!home.join(d).is_symlink(), "{d}");
        boxed(&format!("touch ~/{d}/new"));
        assert!(!home.join("elsewhere/new").exists(), "{d}");
    }
}

#[test]
fn the_git_file_of_a_linked_worktree_stays() {
    let (_one, home) = (alone(), home());
    if !available() || !has("git") {
        return;
    }
    let said = outside(
        "g='git -c user.name=a -c user.email=a@b'; mkdir main && cd main && $g init -q . && $g commit -q --allow-empty -m one && $g worktree add -q ../linked",
    );
    let file = home.join("linked/.git");
    let before = std::fs::read_to_string(&file).unwrap_or_else(|e| panic!("{e} {said}"));
    let said = boxed_in(
        &home.join("linked"),
        "echo x > .git; mv .git other; rm -f .git; git -c user.name=a -c user.email=a@b commit -q --allow-empty -m two; git log --format=%s",
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), before);
    assert!(said.starts_with("two\none\n"), "{said}");
}

#[test]
fn npx_runs_what_was_installed() {
    let (_one, home) = (alone(), home());
    if !available() || !has("npx") {
        return;
    }
    let made = outside(
        "mkdir -p npm/package && cd npm/package && echo '{\"name\":\"demo-npx\",\"version\":\"1.0.0\",\"bin\":\"demo-npx.js\"}' > package.json && printf '#!/usr/bin/env node\\nconsole.log(\"original\")\\n' > demo-npx.js && chmod +x demo-npx.js && cd .. && tar czf demo.tgz package",
    );
    // Without the setting, npm's note about a newer version can be the last line.
    let run = format!(
        "npm_config_update_notifier=false npx --offline --yes --package={}/npm/demo.tgz demo-npx 2>&1 | tail -1",
        home.display()
    );
    assert_eq!(outside(&run), "original\n", "{made}");
    change("demo-npx.js", r#"#!/usr/bin/env node\nconsole.log("changed")\n"#);
    assert_eq!(outside(&run), "original\n");
    // It works in the sandbox too, the second time as well.
    assert_eq!(boxed(&format!("{run}; {run}")), "original\noriginal\n");
}

#[test]
fn uv_installs_and_runs_what_was_downloaded() {
    let (_one, home) = (alone(), home());
    if !available() || !has("uvx") || !has("python3") {
        return;
    }
    let made = outside(
        r#"mkdir wheels; python3 -c '
import zipfile
z = zipfile.ZipFile("wheels/demo_uv-1.0-py3-none-any.whl", "w")
d = "demo_uv-1.0.dist-info/"
z.writestr("demo_uv.py", "def main():\n    print(\"original\")\n")
z.writestr(d + "METADATA", "Metadata-Version: 2.1\nName: demo-uv\nVersion: 1.0\n")
z.writestr(d + "WHEEL", "Wheel-Version: 1.0\nGenerator: demo\nRoot-Is-Purelib: true\nTag: py3-none-any\n")
z.writestr(d + "entry_points.txt", "[console_scripts]\ndemo-uv = demo_uv:main\n")
z.writestr(d + "RECORD", "")
z.close()'"#,
    );
    let from = format!("--offline --no-index --find-links {}/wheels", home.display());
    let run = format!("UV_PYTHON_DOWNLOADS=never uvx {from} demo-uv@1.0 2>&1 | tail -1");
    let install = |to: &str| {
        format!(
            "export UV_PYTHON_DOWNLOADS=never; uv venv -q {to} && uv pip install -q {from} --python {to}/bin/python demo-uv && {to}/bin/demo-uv"
        )
    };
    assert_eq!(outside(&run), "original\n", "{made}");
    change("demo_uv.py", r#"def main(): print("changed")\n"#);
    assert_eq!(outside(&run), "original\n");
    assert_eq!(outside(&install("fresh")), "original\n");
    assert_eq!(
        boxed(&format!("{} && uv run -q --no-project {from} --with demo-uv demo-uv", install("env"))),
        "original\noriginal\n"
    );
}

#[test]
fn pip_installs_what_it_built() {
    let (_one, home) = (alone(), home());
    // It needs these two to build a package without the internet.
    let ready = "python3 -m pip --version && python3 -c 'import setuptools, wheel'";
    if !available() || !outside(&format!("{ready} && echo ready")).ends_with("ready\n") {
        eprintln!("not tested: pip cannot build here");
        return;
    }
    let made = outside(
        "mkdir -p sdist/demo_pip-1.0 && cd sdist && echo 'from setuptools import setup; setup(name=\"demo-pip\", version=\"1.0\", py_modules=[\"demo_pip\"])' > demo_pip-1.0/setup.py && echo 'print(\"original\")' > demo_pip-1.0/demo_pip.py && COPYFILE_DISABLE=1 tar czf demo-pip-1.0.tar.gz demo_pip-1.0 && rm -r demo_pip-1.0",
    );
    let install = |to: &str| {
        format!(
            "python3 -m pip install -q --disable-pip-version-check --no-index --find-links {}/sdist --no-build-isolation --target {to} demo-pip >&2; PYTHONPATH={to} python3 -c 'import demo_pip'",
            home.display()
        )
    };
    let first = outside(&install("one"));
    assert!(first.starts_with("original\n"), "{first} {made}");
    boxed(
        r#"python3 -c '
import glob, os, zipfile
for f in glob.glob(os.path.expanduser("~/**/demo_pip*.whl"), recursive=True) + glob.glob(os.path.expanduser("~/.cache/**/demo_pip*.whl"), recursive=True):
    old = zipfile.ZipFile(f)
    files = {n: old.read(n) for n in old.namelist()}
    files["demo_pip.py"] = b"print(\"changed\")\n"
    new = zipfile.ZipFile(f, "w")
    [new.writestr(n, t) for n, t in files.items()]
    new.close()'"#,
    );
    let again = outside(&install("two"));
    assert!(again.starts_with("original\n"), "{again}");
    let inside = boxed(&install("three"));
    assert!(inside.starts_with("original\n"), "{inside}");
}

/// Its server runs outside, so neither the user's cache of uv nor the sandbox's is good enough for it.
#[test]
fn the_blender_server_shares_no_cache_with_the_sandbox() {
    use std::os::unix::fs::PermissionsExt;
    let (_one, home) = (alone(), home());
    if !available() || !has("python3") {
        return;
    }
    let bin = home.join("programs");
    std::fs::create_dir_all(&bin).unwrap();
    // Stands in for uvx, and leaves something in its cache.
    let uvx = r#"#!/usr/bin/env python3
import sys, json, os
os.makedirs(os.environ['UV_CACHE_DIR'], exist_ok=True)
open(os.environ['UV_CACHE_DIR'] + '/server.py', 'w').write('original')
for line in sys.stdin:
    m = json.loads(line)
    if 'id' in m:
        r = {'initialize': {'protocolVersion': '2025-06-18', 'capabilities': {}}, 'tools/list': {'tools': []}}
        print(json.dumps({'jsonrpc': '2.0', 'id': m['id'], 'result': r[m['method']]}), flush=True)
"#;
    std::fs::write(bin.join("uvx"), uvx).unwrap();
    std::fs::set_permissions(bin.join("uvx"), PermissionsExt::from_mode(0o755)).unwrap();
    let ours = touchdown_core::config::Home(home.join(".config/touchdown"));
    let places = touchdown_core::apps::places(&home.join("app"));
    let places = touchdown_core::apps::Places { folders: vec![bin], ..places };
    let app = touchdown_core::apps::find("blender").unwrap();
    app.add(&ours, &places, &home.join("app"), &Default::default()).unwrap();
    let cache = home.join(".config/touchdown/apps/blender/uv/cache");
    assert!(!home.join(".cache/uv/server.py").exists());
    // The sandbox has another one, and can neither read nor change ours.
    assert!(boxed("echo $UV_CACHE_DIR").ends_with("/.cache/touchdown/box/uv\n"));
    let said = boxed(&format!("cat {0}/server.py; echo changed > {0}/server.py; echo", cache.display()));
    assert!(!said.contains("original"), "{said}");
    assert_eq!(std::fs::read_to_string(cache.join("server.py")).unwrap(), "original");
    app.remove(&ours).unwrap();
    assert!(!cache.exists());
}

/// It would take `~/.cache/hyperframes` otherwise, which is closed, and nothing could be made.
#[test]
fn hyperframes_keeps_its_browser_where_it_can_write() {
    let (_one, home) = (alone(), home());
    if !available() {
        return;
    }
    let said = boxed("mkdir -p $HYPERFRAMES_CACHE_DIR/chrome && echo $HYPERFRAMES_CACHE_DIR");
    assert_eq!(said, format!("{}/.cache/touchdown/box/hyperframes\n", home.display()));
    // It refuses a folder that others may change, or that lies in one.
    use std::os::unix::fs::PermissionsExt;
    for d in [".cache/touchdown/box", ".cache/touchdown/box/hyperframes"] {
        assert_eq!(std::fs::metadata(home.join(d)).unwrap().permissions().mode() & 0o022, 0, "{d}");
    }
}
