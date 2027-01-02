//! The folders of browsers hold the user's sign-ins to websites. They are closed, in the sandbox and for the
//! tools that open files. One test and one process, because it needs a home folder of its own.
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
fn folders_of_browsers_are_closed() {
    let home = use_made_up_home();
    let _ = fs::remove_dir_all(home);
    let mac = "Library/Application Support";
    let mut closed: Vec<String> = [
        "Google/Chrome Beta",
        "Chromium",
        "Microsoft Edge",
        "Microsoft Edge Beta",
        "Arc",
        "Vivaldi",
        "com.operasoftware.Opera",
        "com.operasoftware.OperaGX",
        "BraveSoftware/Brave-Browser",
        "Firefox",
    ]
    .iter()
    .map(|f| format!("{mac}/{f}"))
    .collect();
    let linux = [
        "google-chrome",
        "google-chrome-beta",
        "google-chrome-unstable",
        "chromium",
        "microsoft-edge",
        "microsoft-edge-beta",
        "BraveSoftware/Brave-Browser",
        "vivaldi",
        "opera",
    ];
    closed.extend(linux.iter().map(|f| format!(".config/{f}")));
    let flatpak = [
        "com.google.Chrome",
        "org.chromium.Chromium",
        "com.microsoft.Edge",
        "com.brave.Browser",
        "com.vivaldi.Vivaldi",
        "com.opera.Opera",
        "org.mozilla.firefox",
    ];
    closed.extend(flatpak.iter().map(|f| format!(".var/app/{f}/config")));
    closed.extend(
        ["chromium", "firefox", "brave", "opera", "vivaldi"].iter().map(|f| format!("snap/{f}/common")),
    );
    closed.push("Library/Safari".into());
    closed.push(".mozilla/firefox".into());
    let closed: Vec<String> = closed.iter().map(|f| format!("{f}/Default/Cookies")).collect();
    // Other programs in the same places, and the browser that tests bring.
    let open = [
        format!("{mac}/Code/settings.json"),
        ".config/other/x".into(),
        ".var/app/org.other/x".into(),
        "snap/other/x".into(),
        "Library/Caches/ms-playwright/x".into(),
    ];
    for f in closed.iter().chain(&open) {
        fs::create_dir_all(home.join(f).parent().unwrap()).unwrap();
        fs::write(home.join(f), "needle").unwrap();
    }
    let mut wrong = vec![];
    for f in &closed {
        let read = Reply::call("read_file", json!({"path": home.join(f)}));
        let b = Bed::script(&[], vec![read, Reply::text("ok")]);
        *b.ui.answers.lock().unwrap() = vec![Answer::Yes];
        b.agent().turn("go").unwrap();
        if !b.tool_results().remove(0).contains("may hold secrets") || !b.ui.asked.lock().unwrap().is_empty()
        {
            wrong.push(format!("read_file opens {f}"));
        }
    }
    let root = home.join("app");
    fs::create_dir_all(&root).unwrap();
    let read = |f: &str| {
        let argv = ["/bin/cat".to_string(), home.join(f).display().to_string()];
        let o = wrap(&argv, &Limits::project(&root, false, false)).unwrap().output().unwrap();
        String::from_utf8_lossy(&o.stdout).into_owned()
    };
    if available() {
        wrong.extend(closed.iter().filter(|f| !read(f).is_empty()).map(|f| format!("a command reads {f}")));
        open.iter().for_each(|f| assert_eq!(read(f), "needle", "{f}"));
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
