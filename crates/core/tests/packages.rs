//! Sign-ins for packages and code are closed, in the sandbox and for the tools that open files. One test and
//! one process, because it needs a home folder of its own.
#![cfg(unix)]

mod common;
use common::*;
use serde_json::json;
use std::fs;
use touchdown_core::Answer;
use touchdown_core::config::use_made_up_home;
use touchdown_core::sandbox::{Limits, available, wrap};
use touchdown_models::fake::Answer as Reply;

#[test]
fn sign_ins_are_closed_and_settings_stay_open() {
    let home = use_made_up_home();
    let _ = fs::remove_dir_all(home);
    // As if the user had moved Cargo's folder. The usual one may be left over.
    unsafe { std::env::set_var("CARGO_HOME", home.join("rust/cargo")) };
    let closed = [
        ".cargo/credentials",
        ".cargo/credentials.toml",
        "rust/cargo/credentials",
        "rust/cargo/credentials.toml",
        ".gem/credentials",
        ".local/share/gem/credentials",
        ".m2/settings-security.xml",
        ".terraform.d/credentials.tfrc.json",
        ".config/hub",
        ".config/glab-cli/config.yml",
        "Library/Application Support/glab-cli/config.yml",
    ];
    // Installs need these, also without a private registry.
    let open = [".cargo/config.toml", ".npmrc"];
    for f in closed.iter().chain(&open) {
        fs::create_dir_all(home.join(f).parent().unwrap()).unwrap();
        fs::write(home.join(f), "needle").unwrap();
    }
    // Some people keep the file elsewhere and link to it.
    fs::rename(home.join(".gem/credentials"), home.join("mine")).unwrap();
    std::os::unix::fs::symlink(home.join("mine"), home.join(".gem/credentials")).unwrap();

    for f in closed.iter().chain(&["mine"]) {
        let read = Reply::call("read_file", json!({"path": home.join(f)}));
        let b = Bed::script(&[], vec![read, Reply::text("ok")]);
        *b.ui.answers.lock().unwrap() = vec![Answer::Yes];
        b.agent().turn("go").unwrap();
        let said = b.tool_results().remove(0);
        assert!(said.contains("may hold secrets") && !said.contains("needle"), "{f}: {said}");
        assert!(b.ui.asked.lock().unwrap().is_empty(), "{f}");
    }
    if !available() {
        return eprintln!("not tested: no sandbox here");
    }
    let root = home.join("app");
    fs::create_dir_all(&root).unwrap();
    let read = |f: &str| {
        let argv = ["/bin/cat".to_string(), home.join(f).display().to_string()];
        let o = wrap(&argv, &Limits::project(&root, false, false)).unwrap().output().unwrap();
        String::from_utf8_lossy(&o.stdout).into_owned()
    };
    for f in closed.iter().chain(&["mine"]) {
        assert_eq!(read(f), "", "{f}");
    }
    for f in open {
        assert_eq!(read(f), "needle", "{f}");
    }
}
