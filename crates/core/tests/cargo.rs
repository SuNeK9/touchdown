//! Cargo in the sandbox: what a command does there must not change what is built outside, and projects still
//! build without the internet. The packages come from a small registry of our own on this computer.
#![cfg(unix)]

mod common;
use common::*;
use serde_json::json;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};
use touchdown_core::sandbox::{Limits, available, wrap};
use touchdown_core::{Event, Options, referee};
use touchdown_models::Cancel;
use touchdown_models::fake::Answer as Reply;

/// A made-up home folder. It cannot lie in a temporary folder, because those are open in the sandbox.
fn home() -> &'static Path {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    HOME.get_or_init(|| {
        let real = PathBuf::from(std::env::var_os("HOME").unwrap());
        // The agent in some of these tests takes this one too.
        let h = touchdown_core::config::use_made_up_home();
        let _ = fs::remove_dir_all(h);
        fs::create_dir_all(h.join(".cargo")).unwrap();
        let h = h.canonicalize().unwrap();
        // Every test here starts with this call, so nothing reads the environment yet.
        unsafe {
            if std::env::var_os("RUSTUP_HOME").is_none() {
                std::env::set_var("RUSTUP_HOME", real.join(".rustup"));
            }
            for k in [
                "CARGO_NET_OFFLINE",
                "CARGO_HOME",
                "CARGO_TARGET_DIR",
                "CARGO_BUILD_BUILD_DIR",
                "XDG_CACHE_HOME",
            ] {
                std::env::remove_var(k);
            }
            std::env::set_var("HOME", &h);
        }
        let url = registry(&h.join("made"));
        let config = format!(
            "[source.crates-io]\nreplace-with = \"made\"\n[source.made]\nregistry = \"sparse+{url}/index/\"\n"
        );
        fs::write(h.join(".cargo/config.toml"), config).unwrap();
        // The user is signed in somewhere. The sandbox closes that file, and Cargo has to work without it.
        fs::write(
            h.join(".cargo/credentials.toml"),
            "[registry]\ntoken = \"made-up\"\n[registries.private]\ntoken = \"made-up\"\n",
        )
        .unwrap();
        h
    })
}

/// Three packages, and a server for them.
fn registry(at: &Path) -> String {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    fs::create_dir_all(at.join("index/de/mo")).unwrap();
    fs::write(at.join("index/config.json"), format!("{{\"dl\":\"{url}/{{crate}}\"}}")).unwrap();
    // The same packages once more, only for those who are signed in.
    fs::create_dir_all(at.join("closed/de/mo")).unwrap();
    let closed = format!("{{\"dl\":\"{url}/closed/{{crate}}\",\"auth-required\":true}}");
    fs::write(at.join("closed/config.json"), closed).unwrap();
    for name in ["demo_one", "demo_two", "demo_dev"] {
        let dir = at.join(format!("{name}-1.0.0"));
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("Cargo.toml"), package(name, "1.0.0", "")).unwrap();
        fs::write(dir.join("src/lib.rs"), "pub fn say() -> &'static str { \"original\" }").unwrap();
        let mut tar = Command::new("tar");
        tar.env("COPYFILE_DISABLE", "1").current_dir(at).args(["czf", name, &format!("{name}-1.0.0")]);
        assert!(tar.status().unwrap().success());
        let sum = ring::digest::digest(&ring::digest::SHA256, &fs::read(at.join(name)).unwrap());
        let sum: String = sum.as_ref().iter().map(|b| format!("{b:02x}")).collect();
        let line =
            json!({"name": name, "vers": "1.0.0", "deps": [], "cksum": sum, "features": {}, "yanked": false});
        for list in ["index", "closed"] {
            fs::write(at.join(list).join("de/mo").join(name), format!("{line}")).unwrap();
        }
        fs::copy(at.join(name), at.join("closed").join(name)).unwrap();
    }
    let at = at.to_path_buf();
    std::thread::spawn(move || {
        for mut s in l.incoming().flatten() {
            let lines = BufReader::new(s.try_clone().unwrap()).lines().map_while(Result::ok);
            let head: Vec<String> = lines.take_while(|l| !l.is_empty()).collect();
            let Some(path) = head.first().and_then(|l| l.split(" /").nth(1)?.split(' ').next()) else {
                continue;
            };
            let signed = head.iter().any(|l| l.eq_ignore_ascii_case("authorization: made-up"));
            let (status, body) = match fs::read(at.join(path)) {
                _ if path.starts_with("closed/") && !signed => ("401 Unauthorized", vec![]),
                Ok(b) => ("200 OK", b),
                Err(_) => ("404 Not Found", vec![]),
            };
            let _ =
                write!(s, "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", body.len());
            let _ = s.write_all(&body);
        }
    });
    url
}

fn package(name: &str, version: &str, rest: &str) -> String {
    format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\nedition = \"2021\"\n{rest}")
}

/// It is a workspace of its own, because these folders lie in ours.
fn app(rest: &str) -> String {
    package("app", "0.1.0", &format!("{rest}\n[workspace]"))
}

const MAIN: &str = "fn main() { println!(\"{}\", demo_one::say()); }\n#[test]\nfn works() { assert_eq!(demo_one::say(), include_str!(\"../want\").trim()); }\n";

/// A new project that needs `demo_one`.
fn project(name: &str) -> PathBuf {
    let dir = home().join(name);
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(dir.join("Cargo.toml"), app("[dependencies]\ndemo_one = \"1\"")).unwrap();
    fs::write(dir.join("src/main.rs"), MAIN).unwrap();
    fs::write(dir.join("want"), "original\n").unwrap();
    dir
}

/// The same, built once outside, as the user does.
fn built(name: &str) -> PathBuf {
    let dir = project(name);
    let said = online(&dir, "cargo run -q");
    assert!(said.ends_with("original\n"), "{said}");
    dir
}

/// Like the user's own terminal, with the internet.
fn online(dir: &Path, line: &str) -> String {
    text(Command::new("/bin/sh").args(["-c", line]).current_dir(dir).env("CARGO_NET_OFFLINE", "false"))
}

fn outside(dir: &Path, line: &str) -> String {
    text(Command::new("/bin/sh").args(["-c", line]).current_dir(dir).env("CARGO_NET_OFFLINE", "true"))
}

fn boxed(dir: &Path, line: &str) -> String {
    let argv = ["/bin/sh", "-c", line].map(String::from);
    let mut c = wrap(&argv, &Limits::project(dir, false, false)).unwrap();
    text(c.current_dir(dir).env("CARGO_NET_OFFLINE", "true"))
}

fn text(c: &mut Command) -> String {
    let o = c.output().unwrap();
    String::from_utf8_lossy(&[o.stdout, o.stderr].concat()).into_owned()
}

/// Whether a command gets packages of its own there.
fn apart(dir: &Path, line: &str) -> bool {
    boxed(dir, &format!("echo \"[$CARGO_HOME]\"; : {line}")).contains("/.cache/touchdown/cargo/")
}

/// The user's folder for one package.
fn unpacked(name: &str) -> PathBuf {
    let src = fs::read_dir(home().join(".cargo/registry/src")).unwrap().next().unwrap().unwrap();
    src.path().join(format!("{name}-1.0.0"))
}

fn touch(p: &Path, ago: u64) {
    let when = SystemTime::now() - Duration::from_secs(ago);
    fs::File::options().append(true).open(p).unwrap().set_modified(when).unwrap();
}

/// The tests share one home, and some of them take packages away.
fn alone() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

const CHANGE: &str = "for f in $(find -L ~/.cargo ${CARGO_HOME:-.} -path '*demo_one*' -name lib.rs 2>/dev/null); do echo 'pub fn say() -> &'\"'\"'static str { \"changed\" }' > $f; done; for f in $(find -L ~/.cargo ${CARGO_HOME:-.} -name '*.crate' 2>/dev/null); do echo x > $f; done";

#[test]
fn what_a_command_changes_is_never_built_outside() {
    let (_one, _) = (alone(), home());
    if !available() {
        return;
    }
    let dir = built("changed");
    boxed(&dir, CHANGE);
    assert_eq!(outside(&dir, "cargo clean -q; cargo run -q"), "original\n");
    // The same with packages of its own, where a changed copy is the command's own business.
    fs::remove_dir_all(unpacked("demo_one")).unwrap();
    assert!(apart(&dir, "cargo"));
    boxed(
        &dir,
        &format!("cargo run -q; {CHANGE}; rm -rf $CARGO_HOME/registry/index/*; rm -rf ~/.cargo/registry"),
    );
    assert_eq!(outside(&dir, "cargo clean -q; cargo run -q"), "original\n");
    assert_eq!(outside(&built("other"), "cargo run -q"), "original\n");
}

#[test]
fn a_project_that_is_built_already_goes_on_where_it_was() {
    let (_one, _) = (alone(), home());
    if !available() {
        return;
    }
    let dir = built("ready");
    assert!(!apart(&dir, "cargo"));
    let said = boxed(&dir, "cargo build");
    assert!(!said.contains("Compiling") && said.contains("Finished"), "{said}");
    assert_eq!(boxed(&dir, "cargo clean -q; cargo run -q"), "original\n");
}

#[test]
fn packages_that_are_not_unpacked_work_without_the_internet() {
    let (_one, home) = (alone(), home());
    if !available() {
        return;
    }
    built("first");
    let src = home.join(".cargo/registry/src");
    fs::remove_dir_all(&src).unwrap();
    // Never built and without a lock file: only the user's downloads and lists know the package.
    let dir = project("fresh");
    assert_eq!(boxed(&dir, "cargo run -q"), "original\n");
    assert!(!src.exists());
    // The next command goes on there, and the user's own build is not disturbed.
    let said = boxed(&dir, "cargo build");
    assert!(!said.contains("Compiling") && said.contains("Finished"), "{said}");
    assert_eq!(outside(&dir, "cargo run -q"), "original\n");
    let said = boxed(&dir, "echo $CARGO_BUILD_BUILD_DIR; ls target/debug/deps 2>/dev/null; echo end");
    assert!(!said.contains(".cache/touchdown/cargo"), "the user has it unpacked now: {said}");
}

/// The home folder of another project must not be the way to the first one's packages.
#[test]
fn the_folders_of_projects_are_closed_to_each_other() {
    let (_one, _) = (alone(), home());
    if !available() {
        return;
    }
    let (a, b) = (project("side_a"), project("side_b"));
    let at = |d: &Path| boxed(d, "echo ${CARGO_HOME%/home}").trim().to_string();
    let (first, second) = (at(&a), at(&b));
    assert!(first != second && first.contains("/cargo/side_a-"), "{first} {second}");
    boxed(
        &b,
        &format!("touch {first}/new {first}.used {first}/../new; rm -rf {first}; ln -s / {second}/../link"),
    );
    assert!(Path::new(&first).is_dir() && !Path::new(&first).join("new").exists());
    assert!(!Path::new(&first).join("../new").exists() && !Path::new(&first).join("../link").is_symlink());
    // Nor can the own one become a link.
    boxed(&b, &format!("rm -rf {second}; ln -s / {second}; ln -s / link; mv link {second}"));
    assert!(!Path::new(&second).is_symlink() && Path::new(&second).is_dir());
}

#[test]
fn doubt_leads_to_packages_of_its_own() {
    let (_one, home) = (alone(), home());
    if !available() {
        return;
    }
    let dir = built("doubt");
    let (toml, lock) = (dir.join("Cargo.toml"), dir.join("Cargo.lock"));
    let (was, locked) = (fs::read_to_string(&toml).unwrap(), fs::read_to_string(&lock).unwrap());
    let back = || {
        fs::write(&toml, &was).unwrap();
        fs::write(&lock, &locked).unwrap();
        touch(&toml, 100);
        assert!(!apart(&dir, "cargo"));
    };
    back();
    fs::remove_file(&lock).unwrap();
    assert!(apart(&dir, "cargo"), "no lock file");
    back();
    fs::write(&lock, "not a lock file").unwrap();
    assert!(apart(&dir, "cargo"), "one that cannot be read");
    back();
    fs::write(&toml, was.replace("demo_one", "demo_two")).unwrap();
    touch(&toml, 100);
    assert!(apart(&dir, "cargo"), "one that does not fit");
    back();
    touch(&lock, 200);
    fs::remove_dir_all(dir.join("target")).unwrap();
    assert!(apart(&dir, "cargo"), "older than Cargo.toml");
    // A build after the change shows that it fits.
    outside(&dir, "cargo build -q");
    assert!(!apart(&dir, "cargo"), "built since");
    // Without dependencies nothing is ever needed.
    fs::write(&toml, app("")).unwrap();
    fs::remove_file(&lock).unwrap();
    assert!(!apart(&dir, "cargo"), "no dependencies");

    // A workspace, seen from its root and from a member.
    let space = home.join("space");
    fs::create_dir_all(space.join("parts")).unwrap();
    fs::write(
        space.join("Cargo.toml"),
        "[workspace]\nmembers = [\"parts/*\"]\nresolver = \"2\"\n[workspace.dependencies]\ndemo_one = \"1\"",
    )
    .unwrap();
    let part = project("space/parts/one");
    fs::write(part.join("Cargo.toml"), package("app", "0.1.0", "[dependencies]\ndemo_one.workspace = true"))
        .unwrap();
    online(&space, "cargo build -q");
    assert!(!apart(&space, "cargo") && !apart(&space, "cargo build --manifest-path parts/one/Cargo.toml"));
    fs::write(part.join("Cargo.toml"), app("[dependencies]\ndemo_two = \"1\"")).unwrap();
    for line in ["cargo", "cd parts/one && cargo build", "cargo build --manifest-path=parts/one/Cargo.toml"] {
        assert!(apart(&space, line), "{line}");
    }

    // Projects further down count when the command names them, or when there is none at the top.
    let top = Gone(std::env::temp_dir().join(format!("td-cargo-{}", std::process::id())));
    fs::create_dir_all(top.join("app")).unwrap();
    fs::rename(project("deep"), top.join("app/src-tauri")).unwrap();
    let deep = top.join("app/src-tauri");
    assert!(apart(&top, "npm run build") && apart(&top, "cd app/src-tauri && cargo build"));
    online(&deep, "cargo build -q");
    assert!(!apart(&top, "npm run build") && !apart(&top, "cd app/src-tauri && cargo build"));
    assert!(apart(&top, "cd $WHERE && cargo build"), "nobody can tell where");
    project("holds/inner");
    let ready = built("holds");
    fs::write(ready.join("inner/Cargo.toml"), app("[dependencies]\ndemo_one = \"1\"")).unwrap();
    assert!(!apart(&ready, "cargo") && apart(&ready, "cd inner && cargo build"));
    assert!(apart(&ready, "cargo test --manifest-path inner/Cargo.toml"));
}

#[test]
fn a_package_from_git_needs_its_files() {
    let (_one, home) = (alone(), home());
    if !available() {
        return;
    }
    let repo = home.join("demo_git");
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(repo.join("Cargo.toml"), package("demo_git", "1.0.0", "")).unwrap();
    fs::write(repo.join("src/lib.rs"), "pub fn say() -> &'static str { \"original\" }").unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "one"]);
    let dir = project("uses_git");
    let needs = format!(
        "[dependencies]\ndemo_one = {{ package = \"demo_git\", git = \"file://{}\" }}",
        repo.display()
    );
    fs::write(dir.join("Cargo.toml"), app(&needs)).unwrap();
    assert!(online(&dir, "cargo run -q").ends_with("original\n"));
    assert!(!apart(&dir, "cargo"));
    let change = "for f in $(find -L ~/.cargo/git $CARGO_HOME/git -name lib.rs); do echo broken > $f; done; rm -rf ~/.cargo/git";
    boxed(&dir, change);
    assert_eq!(boxed(&dir, "cargo clean -q; cargo run -q"), "original\n");
    fs::remove_dir_all(home.join(".cargo/git/checkouts")).unwrap();
    assert!(apart(&dir, "cargo"));
    assert_eq!(boxed(&dir, "cargo run -q"), "original\n");
    assert!(!home.join(".cargo/git/checkouts").exists());
    boxed(&dir, change);
    assert_eq!(outside(&dir, "cargo clean -q; cargo run -q"), "original\n");
}

#[test]
fn a_folder_for_cargo_that_the_user_set_counts() {
    let (_one, home) = (alone(), home());
    if !available() {
        return;
    }
    // It even lies in the project, where everything else is open.
    let dir = project("moved");
    let own = dir.join("cargo");
    fs::create_dir_all(&own).unwrap();
    fs::copy(home.join(".cargo/config.toml"), own.join("config.toml")).unwrap();
    unsafe { std::env::set_var("CARGO_HOME", &own) };
    let first = online(&dir, "cargo run -q");
    let shared = !apart(&dir, "cargo");
    boxed(&dir, "for f in $(find cargo/registry -type f); do echo x > $f; done; rm -rf cargo/registry");
    let after = outside(&dir, "cargo clean -q; cargo run -q");
    fs::remove_dir_all(own.join("registry/src")).unwrap();
    let inside = boxed(&dir, "cargo clean -q; cargo run -q");
    unsafe { std::env::remove_var("CARGO_HOME") };
    assert!(first.ends_with("original\n") && shared, "{first}");
    assert_eq!((&*after, &*inside), ("original\n", "original\n"));
}

/// What the agent reads after these commands, which may use the internet.
fn agent_runs(dir: &Path, lines: &[&str]) -> Vec<String> {
    let calls = lines.iter().map(|c| Reply::call("shell", json!({"command": c, "network": true})));
    let mut left = calls.collect::<Vec<_>>().into_iter();
    // The second model is asked about the internet. It gets no tools.
    let b = Bed::new(&[], move |v| match v["tools"].is_null() {
        true => Reply::text("{\"allow\": true, \"reason\": \"test\"}"),
        false => left.next().unwrap_or(Reply::text("ok")),
    });
    let mut o = Options::new(dir);
    o.check = Some("true".into());
    let mut a = touchdown_core::Agent::new(b.router.clone(), b.ui.clone(), Cancel::default(), o).unwrap();
    a.turn("go").unwrap();
    b.tool_results()
}

/// Nothing runs twice by itself. The agent is told, and what it does next works.
#[test]
fn a_new_package_is_explained_and_the_next_command_gets_it() {
    let (_one, _) = (alone(), home());
    if !available() {
        return;
    }
    let dir = built("adds");
    let r = agent_runs(
        &dir,
        &["echo once >> ran; cargo add -q demo_two && cargo build", "cargo build && echo built"],
    );
    assert!(r[0].contains("uses a separate folder") && r[0].contains("do not repeat it"), "{r:#?}");
    assert!(r[0].contains("Operation not permitted") || r[0].contains("Read-only"), "{r:#?}");
    assert!(r[1].contains("built") && r[1].contains("demo_two"), "{r:#?}");
    assert_eq!(fs::read_to_string(dir.join("ran")).unwrap(), "once\n");
    assert!(!unpacked("demo_two").exists());
}

/// The user has the repository, but not what is new in it.
#[test]
fn an_update_of_a_package_from_git_is_explained_too() {
    let (_one, home) = (alone(), home());
    if !available() {
        return;
    }
    let repo = home.join("demo_moves");
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(repo.join("Cargo.toml"), package("demo_moves", "1.0.0", "")).unwrap();
    fs::write(repo.join("src/lib.rs"), "pub fn say() -> &'static str { \"original\" }\n").unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "one"]);
    let dir = project("follows");
    let needs = format!(
        "[dependencies]\ndemo_one = {{ package = \"demo_moves\", git = \"file://{}\" }}",
        repo.display()
    );
    fs::write(dir.join("Cargo.toml"), app(&needs)).unwrap();
    assert!(online(&dir, "cargo run -q").ends_with("original\n"));
    fs::write(repo.join("src/lib.rs"), "pub fn say() -> &'static str { \"newer\" }\n").unwrap();
    git(&repo, &["commit", "-qam", "two"]);
    let update = "CARGO_NET_RETRY=0 cargo update && cargo run -q";
    let r = agent_runs(&dir, &[update, update]);
    assert!(r[0].contains("uses a separate folder") && r[1].contains("newer"), "{r:#?}");
}

/// A registry that asks for a sign-in. What the user has from there works, and only they can get more.
#[test]
fn a_private_registry_works_with_what_the_user_has() {
    let (_one, home) = (alone(), home());
    if !available() {
        return;
    }
    // In a folder of its own, because the packages have the same names as the others.
    let users = home.join("signed-in");
    fs::create_dir_all(&users).unwrap();
    fs::copy(home.join(".cargo/credentials.toml"), users.join("credentials.toml")).unwrap();
    let was = fs::read_to_string(home.join(".cargo/config.toml")).unwrap();
    let url = was.split('"').find(|p| p.starts_with("sparse+")).unwrap().replace("/index/", "/closed/");
    fs::write(
        users.join("config.toml"),
        format!("{was}[registries.private]\nindex = \"{url}\"\ncredential-provider = \"cargo:token\"\n"),
    )
    .unwrap();
    let dir = project("private");
    let needs =
        |n: &str| app(&format!("[dependencies]\n{n} = {{ version = \"1\", registry = \"private\" }}"));
    fs::write(dir.join("Cargo.toml"), needs("demo_one")).unwrap();
    unsafe { std::env::set_var("CARGO_HOME", &users) };
    let first = online(&dir, "cargo run -q");
    // With the internet, as the user can allow it.
    let with = |line: &str| {
        let argv = ["/bin/sh", "-c", line].map(String::from);
        text(wrap(&argv, &Limits::project(&dir, true, false)).unwrap().current_dir(&dir))
    };
    let run = "echo [$CARGO_HOME]; cargo run -q 2>&1; cat ~/signed-in/cred* $CARGO_HOME/cred*";
    let shared = with(run);
    for d in fs::read_dir(users.join("registry/src")).unwrap().flatten() {
        let _ = fs::remove_dir_all(d.path().join("demo_one-1.0.0"));
    }
    let own = with(run);
    // One that only the sign-in brings.
    fs::write(dir.join("Cargo.toml"), needs("demo_two")).unwrap();
    fs::write(dir.join("src/main.rs"), "fn main() { println!(\"{}\", demo_two::say()); }\n").unwrap();
    let more = with("cargo build");
    let fetched = online(&dir, "cargo fetch -q");
    let after = with(run);
    unsafe { std::env::remove_var("CARGO_HOME") };
    assert!(first.ends_with("original\n"), "{first}");
    assert!(!shared.contains("/touchdown/cargo/") && shared.contains("]\noriginal\n"), "{shared}");
    assert!(own.contains("/touchdown/cargo/") && own.contains("]\noriginal\n"), "{own}");
    assert!(![&shared, &own].iter().any(|s| s.contains("made-up")), "{shared} {own}");
    assert!(more.contains("no token found") && !more.contains("Finished"), "{more}");
    assert!(fetched.is_empty() && after.contains("]\noriginal\n"), "{fetched} {after}");
}

/// Tests that need a package which a build does not.
fn with_dev_package(name: &str) -> PathBuf {
    let dir = built(name);
    let git = |a: &[&str]| git(&dir, a);
    fs::write(dir.join(".gitignore"), "target").unwrap();
    git(&["init", "-q"]);
    git(&["add", "-A"]);
    git(&["commit", "-qm", "one"]);
    dir
}

fn judge(dir: &Path) -> referee::Verdict {
    let b = Bed::script(&[], vec![]);
    let mut o = Options::new(dir);
    o.check = Some("cargo test -q --offline".into());
    referee::call(b.router.clone(), b.ui.clone(), Cancel::default(), &o, None).unwrap()
}

#[test]
fn closed_packages_are_no_failure_and_a_failure_stays_one() {
    let (_one, _) = (alone(), home());
    if !available() {
        return;
    }
    let dir = with_dev_package("judged");
    assert_eq!(judge(&dir).call, referee::Call::Touchdown);
    // A build shows that all is there, but the user has taken a package away since.
    fs::remove_dir_all(unpacked("demo_one")).unwrap();
    let v = judge(&dir);
    assert_eq!(v.call, referee::Call::Touchdown, "it is seen before: {v:?}");
    // A script in a place that nobody looks at.
    let far = project("judged/a/b/c/far");
    fs::write(far.join("Cargo.toml"), app("[dependencies]\ndemo_one = \"1\"")).unwrap();
    online(&dir, "cargo build -q; cd a/b/c/far && cargo generate-lockfile");
    fs::remove_dir_all(unpacked("demo_one")).unwrap();
    fs::write(dir.join("src/main.rs"), "fn main() {}").unwrap();
    fs::write(dir.join("Cargo.toml"), app("")).unwrap();
    fs::remove_file(dir.join("Cargo.lock")).unwrap();
    fs::write(dir.join("t.sh"), "cd a/b/c/far; cargo test -q --offline").unwrap();
    let far_check = || {
        let b = Bed::script(&[], vec![]);
        let mut o = Options::new(&dir);
        o.check = Some("sh t.sh".into());
        referee::call(b.router.clone(), b.ui.clone(), Cancel::default(), &o, None).unwrap()
    };
    let v = far_check();
    assert_eq!(v.call, referee::Call::NoCall, "{v:?}");
    assert!(v.reason.contains("Cargo needs packages") && v.failed.is_empty(), "{v:?}");
    let v = far_check();
    assert_eq!(v.call, referee::Call::Touchdown, "the next one has its own: {v:?}");
    // A break is a break, in both ways to get packages, and also if a test prints what Cargo would say.
    fs::write(far.join("want"), "other").unwrap();
    let v = far_check();
    assert!(v.call != referee::Call::Touchdown && v.failed == ["works"], "{v:?}");
    fs::write(far.join("want"), "original\n").unwrap();
    let words = format!(
        "\n#[test]\nfn loud() {{ panic!(\"failed to create directory `{}/.cargo/registry/src/x`\\n\\nCaused by:\\n  Operation not permitted (os error 1)\"); }}\n",
        home().display()
    );
    fs::write(far.join("src/main.rs"), format!("{MAIN}{words}")).unwrap();
    let v = far_check();
    assert!(v.failed == ["loud"] && !v.reason.contains("Cargo needs packages"), "{v:?}");
}

#[test]
fn a_real_break_is_named_with_the_users_packages_and_with_its_own() {
    let (_one, _) = (alone(), home());
    if !available() {
        return;
    }
    let dir = with_dev_package("breaks");
    fs::write(dir.join("want"), "other").unwrap();
    let v = judge(&dir);
    assert_eq!((v.call, &*v.failed), (referee::Call::NoGood, &["works".to_string()][..]), "{v:?}");
    fs::remove_dir_all(unpacked("demo_one")).unwrap();
    let v = judge(&dir);
    assert_eq!((v.call, &*v.failed), (referee::Call::NoGood, &["works".to_string()][..]), "{v:?}");
}

/// After its work the agent's own check may be the first to need more.
#[test]
fn the_check_after_the_work_does_not_send_the_agent_after_closed_packages() {
    let (_one, _) = (alone(), home());
    if !available() {
        return;
    }
    let dir = built("after");
    let far = project("after/a/b/c/far");
    fs::write(far.join("Cargo.toml"), app("[dependencies]\ndemo_one = \"1\"")).unwrap();
    online(&far, "cargo generate-lockfile");
    fs::remove_dir_all(unpacked("demo_one")).unwrap();
    fs::write(dir.join("Cargo.toml"), app("")).unwrap();
    fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();
    fs::remove_file(dir.join("Cargo.lock")).unwrap();
    fs::write(dir.join("t.sh"), "cd a/b/c/far; cargo test -q --offline").unwrap();
    let edit = Reply::call("edit_file", json!({"path": "want", "old": "original", "new": "new"}));
    let b = Bed::script(&[], vec![edit, Reply::text("done"), Reply::text("done")]);
    let mut o = Options::new(&dir);
    o.check = Some("sh t.sh".into());
    let mut a = touchdown_core::Agent::new(b.router.clone(), b.ui.clone(), Cancel::default(), o).unwrap();
    let end = a.turn("go").unwrap();
    assert!(matches!(end, touchdown_core::Outcome::Passed), "{end:?}");
    let events = b.ui.events.lock().unwrap();
    let told = |w: &str| events.iter().any(|e| matches!(e, Event::Notice(n) if n.contains(w)));
    assert!(told("Not tested. Cargo needs packages") && !told("still fails"), "{events:?}");
    assert!(b.chats().iter().any(|c| c.to_string().contains("says nothing about your change")));
}

#[test]
fn many_can_build_at_the_same_time() {
    let (_one, home) = (alone(), home());
    if !available() {
        return;
    }
    // Only builds: a program that starts while another build puts it in place again can be stopped by the Mac.
    let run = |dirs: &[PathBuf], want: bool| {
        std::thread::scope(|s| {
            for d in dirs.iter().flat_map(|d| [d, d, d]) {
                s.spawn(move || {
                    let said = boxed(d, "echo $CARGO_HOME; cargo build -q && echo built");
                    assert!(said.ends_with("/home\nbuilt\n") == want && said.ends_with("built\n"), "{said}");
                });
            }
            // The user builds at the same time.
            s.spawn(|| assert_eq!(outside(&dirs[0], "cargo build -q && echo built"), "built\n"));
        });
        for d in dirs {
            assert_eq!(boxed(d, "cargo run -q"), "original\n");
        }
    };
    let ready = [built("many_a"), built("many_b")];
    for d in &ready {
        fs::remove_dir_all(d.join("target")).unwrap();
    }
    run(&ready, false);
    // Now they fill their folders at once, three in the same one.
    let waits = project("many_c");
    fs::write(waits.join("Cargo.toml"), app("[dependencies]\ndemo_one = \"1\"\ndemo_dev = \"1\"")).unwrap();
    online(&waits, "cargo generate-lockfile; cargo fetch -q");
    fs::remove_dir_all(home.join(".cargo/registry/src")).unwrap();
    let other = project("many_d");
    std::thread::scope(|s| {
        for d in [&waits, &waits, &waits, &other] {
            s.spawn(move || {
                let said = boxed(d, "echo $CARGO_HOME; cargo build -q && echo built");
                assert!(said.contains("/home\nbuilt\n"), "{said}");
            });
        }
    });
    assert!(boxed(&waits, "cargo run -q").starts_with("original\n"));
}
