//! What the tests ask the computer they run on. It can be a small container, without `ps`, python3 or a first
//! process that collects what ended.
#![allow(dead_code, unused_imports, unused_macros)]

use std::process::Command;

/// Whether this program runs. One that ended but was not waited for yet does not. In a container without
/// `--init` it may stay on the list for good.
pub fn there(pid: &str) -> bool {
    let pid = pid.trim();
    let state = if cfg!(target_os = "linux") {
        // `number (name) state ...`, and the name can hold anything.
        let all = std::fs::read(format!("/proc/{pid}/stat")).unwrap_or_default();
        String::from_utf8_lossy(&all).rsplit(") ").next().unwrap_or("").to_string()
    } else {
        let o = Command::new("ps").args(["-o", "stat=", "-p", pid]).output().unwrap();
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    };
    !matches!(state.chars().next(), None | Some('Z'))
}

/// Whether a test has to be left out because this program is missing. It says so past the capture of the
/// test runner. On our own checks it fails instead, so that no test is left out there without a word.
pub fn lacks(program: &str) -> bool {
    use std::io::Write;
    if Command::new(program).arg("--version").output().is_ok_and(|o| o.status.success()) {
        return false;
    }
    let me = std::thread::current();
    let text = format!("skipped {}: {program} is not installed", me.name().unwrap_or("a test"));
    assert!(std::env::var_os("CI").is_none(), "{text}");
    let _ = writeln!(std::io::stderr(), "{text}");
    true
}

/// Ends the test here if this program is missing. It needs `lacks` as well.
macro_rules! needs {
    ($program:literal) => {
        if lacks($program) {
            return;
        }
    };
}
pub(crate) use needs;
