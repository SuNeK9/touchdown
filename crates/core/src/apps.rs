//! Ready-made connections to creative programs, for `touchdown apps` and `/apps`. They are other people's
//! projects: nothing of theirs is part of Touchdown, and no program is installed for the user.
//!
//! What was set up is written down in `apps.json`, so that removing takes exactly that and nothing else.

use crate::config::{Home, user_home};
use crate::fetch::{self, Found};
use crate::mcp::{Server, ServerConfig};
use crate::sandbox::Limits;
use crate::skills::{self, Skill};
use crate::trust::fingerprint;
use crate::{Question, Result, shell};
use serde_json::{Map, Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use touchdown_models::Cancel;

const NOTES: &str = "apps.json";
/// What connections bring along in our folder. The sandbox never lets a command write there.
pub(crate) const FOLDER: &str = "apps";
/// Holds the `npx` of commands in the sandbox. They can read it, but not change it.
pub(crate) const NPX: &str = "apps/hyperframes";
/// The launcher in HyperFrames' skills takes all settings of npm away before it starts `npx`, also the place
/// of the sandbox's cache. This one puts that back and starts the next `npx` in `PATH`.
const NPX_SCRIPT: &str = r#"#!/bin/sh
# Written by Touchdown, for commands in its sandbox.
real= rest=
set -f
IFS=:
for d in $PATH; do
  # Only full addresses: anything else would be a folder of the project.
  case $d in /*) ;; *) continue ;; esac
  [ "$d/npx" -ef "$0" ] && continue
  rest="$rest${rest:+:}$d"
  [ -z "$real" ] && [ -f "$d/npx" ] && [ -x "$d/npx" ] && real="$d/npx"
done
unset IFS
if [ -z "$real" ]; then
  echo "npx was not found. It comes with Node.js: https://nodejs.org/en/download" >&2
  exit 127
fi
# Some version managers have an npx that looks for the next one in PATH. That must not be this one again.
[ -n "$TOUCHDOWN_NPX" ] && [ -n "$npm_config_cache" ] && export PATH="$rest"
export TOUCHDOWN_NPX=1
# Their texts say `npx hyperframes`, which alone would be the newest one. A project's own stays.
if [ -n "$HYPERFRAMES_STANDALONE_CLI_VERSION" ] && [ ! -e node_modules/.bin/hyperframes ]; then
  name=yes left=$#
  while [ "$left" -gt 0 ]; do
    word=$1 left=$((left - 1))
    shift
    case $name$word in
      yes-*) ;;
      yeshyperframes) word="hyperframes@$HYPERFRAMES_STANDALONE_CLI_VERSION" name= ;;
      *) name= ;;
    esac
    set -- "$@" "$word"
  done
fi
[ -n "$XDG_CACHE_HOME" ] && export npm_config_cache="${npm_config_cache:-$XDG_CACHE_HOME/npm}"
exec "$real" "$@"
"#;
/// The first start downloads the server, which can take longer than any later one.
const FIRST: Duration = Duration::from_secs(180);
const EMPTY: &str = "{\n  \"mcpServers\": {}\n}\n";
const NODE: (u32, u32) = (22, 19);

const BLENDER: &str = "mcp-for-blender@2.7.1";
const PYTHON: &str = "3.11";
const HYPERFRAMES: Pinned = Pinned {
    from: "https://github.com/heygen-com/hyperframes",
    tag: "v0.10.81",
    commit: "c2ec3b856c6d822a892b0734c713e5dbca4a4605",
    skills: &[
        "hyperframes",
        "hyperframes-cli",
        "hyperframes-registry",
        "media-use",
        "reverse-any-video",
        "style-sampling",
    ],
};
const EDITING: &str = include_str!("../skills/video-editing/SKILL.md");

/// Skills at one exact state of a project.
#[derive(Clone, Debug, PartialEq)]
struct Pinned {
    from: &'static str,
    tag: &'static str,
    commit: &'static str,
    skills: &'static [&'static str],
}

#[derive(Debug, PartialEq)]
pub struct App {
    pub id: &'static str,
    pub name: &'static str,
    pub about: &'static str,
    kind: Kind,
}

#[derive(Debug, PartialEq)]
enum Kind {
    Blender,
    HyperFrames,
    Editing,
}

pub const APPS: &[App] = &[
    App {
        id: "blender",
        name: "Blender",
        about: "build and change 3D scenes in Blender",
        kind: Kind::Blender,
    },
    App {
        id: "hyperframes",
        name: "HyperFrames",
        about: "make videos from web pages: titles, charts, motion",
        kind: Kind::HyperFrames,
    },
    App {
        id: "video-editing",
        name: "Video editing",
        about: "cut, join, caption, add speech and music with ffmpeg",
        kind: Kind::Editing,
    },
];

/// Where programs are looked for.
#[derive(Clone, Debug, Default)]
pub struct Places {
    pub folders: Vec<PathBuf>,
    /// Commands of the agent can write here, so a program from here could be anything.
    pub open: Vec<PathBuf>,
}

/// The folders of `PATH`, without what the agent can change when it works in `root`.
pub fn places(root: &Path) -> Places {
    let all = std::env::var_os("PATH").unwrap_or_default();
    let mut open = Limits::project(root, false, false).write;
    open.push(crate::cargo::place());
    open.iter_mut().for_each(|p| *p = real(p));
    Places { folders: std::env::split_paths(&all).filter(|p| p.is_absolute()).collect(), open }
}

fn real(p: &Path) -> PathBuf {
    p.canonicalize().unwrap_or_else(|_| p.into())
}

pub fn find(id: &str) -> Result<&'static App> {
    let same = |a: &&App| a.id.eq_ignore_ascii_case(id.trim()) || a.name.eq_ignore_ascii_case(id.trim());
    APPS.iter().find(same).ok_or_else(|| {
        let all: Vec<&str> = APPS.iter().map(|a| a.id).collect();
        format!("There is no `{}` here. There is: {}.", id.trim(), all.join(", "))
    })
}

impl Places {
    /// The first program with this name that the agent cannot change.
    fn find(&self, name: &str) -> Option<PathBuf> {
        self.all(name).find(|p| !self.is_open(p))
    }

    /// One that is not used, to say why.
    fn refused(&self, name: &str) -> Option<PathBuf> {
        self.all(name).find(|p| self.is_open(p))
    }

    /// By every folder on the way to it: whoever can write in one that holds a link decides where that leads.
    fn is_open(&self, p: &Path) -> bool {
        let Some(way) = way(p) else { return true };
        way.iter().any(|folder| {
            // An activated Python environment belongs to some project, if not to this one.
            folder.parent().is_some_and(|f| f.join("pyvenv.cfg").exists())
                || self.open.iter().any(|o| folder.starts_with(o))
        })
    }

    /// The first one that is always the same program. A version manager puts a stand-in under this name, which
    /// starts what a file in the project says, such as `mise.toml` or `.tool-versions`.
    fn fixed(&self, name: &str) -> Option<PathBuf> {
        self.all(name).find(|p| !self.is_open(p) && !is_stand_in(p))
    }

    fn all(&self, name: &str) -> impl Iterator<Item = PathBuf> {
        let all = self.folders.iter().map(|p| p.join(name)).collect::<Vec<_>>();
        all.into_iter().filter(|p| is_program(p))
    }
}

/// The folders of all links on the way to `p`, and the one it is in at last, as they really are. `None` if it
/// leads nowhere.
fn way(p: &Path) -> Option<Vec<PathBuf>> {
    let parts = |p: &Path| p.components().rev().map(|c| c.as_os_str().to_owned()).collect::<Vec<_>>();
    let (mut left, mut at, mut out, mut links) = (parts(p), PathBuf::from("/"), vec![], 0);
    while let Some(part) = left.pop() {
        if part == ".." {
            at.pop();
            continue;
        }
        let next = at.join(&part);
        let Ok(to) = fs::read_link(&next) else {
            if left.is_empty() {
                out.push(at.clone());
            }
            at = next;
            continue;
        };
        links += 1;
        if links > 40 {
            return None;
        }
        out.push(at.clone());
        left.extend(parts(&to));
        if to.is_absolute() {
            at = PathBuf::from("/");
        }
    }
    at.exists().then_some(out)
}

fn is_stand_in(p: &Path) -> bool {
    const MANAGERS: &[&str] =
        &["mise", "rtx", "asdf", "volta", "volta-shim", "proto", "proto-shim", "aqua-proxy"];
    let named = |p: &Path| p.file_name().is_some_and(|n| MANAGERS.iter().any(|m| n == *m));
    let shims = |p: &Path| p.parent().and_then(Path::file_name).is_some_and(|f| f == "shims");
    let at = real(p);
    shims(p) || shims(&at) || named(&at)
}

fn is_program(p: &Path) -> bool {
    #[cfg(unix)]
    let runs = |m: fs::Metadata| std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o111 != 0;
    #[cfg(not(unix))]
    let runs = |_: fs::Metadata| true;
    fs::metadata(p).is_ok_and(|m| m.is_file() && runs(m))
}

/// `v22.20.0` is `(22, 20)`.
fn node_version(node: &Path) -> Option<(u32, u32)> {
    let mut c = Command::new(node);
    // Not in the project, where a file could tell a version manager to start something else.
    c.arg("--version").current_dir("/");
    let o = shell::run(c, None, Duration::from_secs(5), &Cancel::default(), &mut |_| {}).ok()?;
    let mut parts = o.text.trim().strip_prefix('v')?.split('.');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// Whether Blender is where people usually have it. It can be anywhere, so a no is only a hint.
fn has_blender(places: &Places) -> bool {
    let apps = [PathBuf::from("/Applications"), user_home().join("Applications")];
    places.all("blender").next().is_some() || apps.iter().any(|a| a.join("Blender.app").exists())
}

/// `~/.config/…`, as people know it.
fn shown(p: &Path) -> String {
    let home = user_home();
    match p.strip_prefix(&home) {
        Ok(r) if home != Path::new("/") => format!("~/{}", r.display()),
        _ => p.display().to_string(),
    }
}

/// Text for this computer: on a Mac most people have Homebrew.
fn get(what: &str, brew: &str, else_at: &str) -> String {
    match cfg!(target_os = "macos") {
        true => format!("{what}: brew install {brew}, or {else_at}"),
        false => format!("{what}: {else_at}"),
    }
}

impl App {
    /// Programs that it cannot do without, each with how to get it.
    fn missing(&self, places: &Places) -> Vec<String> {
        let mut out = vec![];
        let has = |n: &str| places.find(n).is_some();
        // Without these words, people who have it would not understand.
        let get = |names: &[&str], what: &str, brew: &str, at: &str| {
            let there = names.iter().find_map(|n| places.refused(n).filter(|_| !has(n)));
            let other = names.iter().find_map(|n| places.all(n).find(|p| n == &"uvx" && is_stand_in(p)));
            let why = match (there, other) {
                (Some(p), _) => format!(
                    ". The one at {} is not used, because the agent's commands can change it",
                    shown(&p)
                ),
                (_, Some(p)) => format!(
                    ". The one at {} is not used, because it belongs to a version manager, and a file in a project can make it start another program",
                    shown(&p)
                ),
                _ => String::new(),
            };
            get(what, brew, at) + &why
        };
        match self.kind {
            Kind::Blender if places.fixed("uvx").is_none() => out.push(get(
                &["uvx"],
                "uv, which starts the tool server",
                "uv",
                "https://docs.astral.sh/uv/getting-started/installation/",
            )),
            Kind::Blender => {}
            Kind::HyperFrames => {
                let (a, b) = NODE;
                let node = places.find("node");
                let version = node.as_deref().and_then(node_version);
                if version.is_none_or(|v| v < NODE) || !has("npx") {
                    let now = version.map_or(String::new(), |v| format!(" (you have {}.{})", v.0, v.1));
                    let what = format!("Node.js {a}.{b} or newer, with npx{now}");
                    out.push(get(&["node", "npx"], &what, "node", "https://nodejs.org/en/download"));
                }
                if !has("git") {
                    out.push(get(&["git"], "git", "git", "https://git-scm.com/downloads"));
                }
            }
            Kind::Editing => {}
        }
        if self.kind != Kind::Blender && !(has("ffmpeg") && has("ffprobe")) {
            out.push(get(
                &["ffmpeg", "ffprobe"],
                "ffmpeg, with ffprobe",
                "ffmpeg",
                "https://ffmpeg.org/download.html",
            ));
        }
        out
    }

    /// Whether it is set up now, as we left it.
    pub fn is_on(&self, home: &Home) -> bool {
        let Ok(notes) = notes(home) else { return false };
        let Some(n) = notes.get(self.id) else { return false };
        let server = n["server"].is_object() && entry(home).is_some_and(|e| e == n["server"]);
        server || ours(home, n).next().is_some()
    }

    /// The question before anything is changed. An error says what is in the way.
    pub fn offer(&self, home: &Home, places: &Places, media: bool) -> Result<Question> {
        if self.is_on(home) {
            return Err(format!(
                "{} is set up already. To take it away: `touchdown apps remove {}`",
                self.name, self.id
            ));
        }
        notes(home)?;
        let missing = self.missing(places);
        if !missing.is_empty() {
            return Err(format!(
                "{} needs a program that is not on this computer. Touchdown does not install programs, so nothing was changed. Get this, then try again:\n- {}",
                self.name,
                missing.join("\n- ")
            ));
        }
        self.free(home)?;
        let mut t: Vec<String> = vec![];
        match self.kind {
            Kind::Blender => {
                let uvx = places.fixed("uvx").ok_or("uvx is gone")?;
                t.push("The agent can run Python code in Blender, outside Touchdown's sandbox. Such code can read, change and delete your files and use the internet. While Blender listens, any program on this computer can send it code.".into());
                t.push(format!(
                    "Starts now and with every start of Touchdown: `{} {BLENDER}`. That version is fixed, the packages it needs are not. They and Python are downloaded to {}.",
                    shown(&uvx),
                    shown(&own_folder(home))
                ));
                t.push(format!(
                    "Sets up: tool server `{SERVER}` in {}. On: its check of code, which is no sandbox. Off: its usage reports.",
                    shown(&home.path("mcp.json"))
                ));
                t.push("From: github.com/ahujasid/mcp-for-blender (GPL-3.0). Other people's project, not made by Blender. We are not partners.".into());
                if !has_blender(places) {
                    t.push("Blender was not found. You need 3.0 or newer: www.blender.org/download".into());
                }
            }
            Kind::HyperFrames => {
                t.push("The agent can run HyperFrames' own program in your project. The first use downloads it and a browser without a window. It runs in Touchdown's sandbox, if this computer has one, with the internet.".into());
                t.push(format!(
                    "Sets up: {} skills of version {} in {}: {}. The program keeps that version unless you or the agent ask for another.",
                    HYPERFRAMES.skills.len(),
                    &HYPERFRAMES.tag[1..],
                    shown(&home.path("skills")),
                    HYPERFRAMES.skills.join(", ")
                ));
                t.push("Off: its usage reports. It may offer a HeyGen account and media that they charge for. You can say no.".into());
                t.push("From: github.com/heygen-com/hyperframes (Apache-2.0). Other people's project. We are not partners.".into());
            }
            Kind::Editing => {
                t.push("The agent learns to edit videos with the ffmpeg on this computer. It runs in Touchdown's sandbox, if this computer has one. Results go to a new folder in your project; your own files stay as they are.".into());
                t.push(format!("Sets up: one skill, `video-editing`, in {}.", shown(&home.path("skills"))));
                t.push("From: Touchdown. ffmpeg is other people's project. We are not partners.".into());
            }
        }
        t.push(match media {
            true => "Pictures, clips, speech and music that Touchdown makes cost money, as always.".into(),
            false => "Without a TensorFactory key it works, but the agent cannot make pictures, clips, speech, music or transcripts. Add one: `touchdown login tensorfactory`".to_string(),
        });
        Ok(Question {
            title: format!("Set up {}?", self.name),
            detail: t.join("\n"),
            reason: String::new(),
            can_always: false,
            from: None,
        })
    }

    /// The question before removing.
    pub fn farewell(&self, home: &Home) -> Result<Question> {
        let all = notes(home)?;
        let n = all.get(self.id).ok_or_else(|| format!("{} is not set up.", self.name))?;
        let mut t = vec![];
        if n["server"].is_object() {
            t.push(format!("the tool server `{SERVER}` from {}", shown(&home.path("mcp.json"))));
        }
        let names: Vec<&str> = n["skills"].as_object().into_iter().flatten().map(|s| s.0.as_str()).collect();
        if !names.is_empty() {
            t.push(format!("skills from {}: {}", shown(&home.path("skills")), names.join(", ")));
        }
        Ok(Question {
            title: format!("Remove {}?", self.name),
            detail: format!("Takes away {}.", t.join(" and ")),
            reason: "Programs and what you made with them stay.".into(),
            can_always: false,
            from: None,
        })
    }

    /// Errors if the user has something of the same name. It stays as it is.
    fn free(&self, home: &Home) -> Result<()> {
        if self.kind == Kind::Blender {
            let path = home.path("mcp.json");
            let v = parse(&path, &text_of(&path)?)?;
            for (name, s) in v["mcpServers"].as_object().into_iter().flatten() {
                let line = s.to_string();
                if name == SERVER || line.contains("mcp-for-blender") || line.contains("blender-mcp") {
                    return Err(format!(
                        "You already have the tool server `{name}` in {}. Touchdown did not write it, so nothing was changed. To use the ready-made one, take yours out of that file first.",
                        path.display()
                    ));
                }
            }
            return Ok(());
        }
        let wanted = self.skills();
        // The folder counts, whatever its skill calls itself, or if it is no skill at all.
        for name in wanted {
            taken(home, name)?;
        }
        let mine = skills::own(home, None);
        match mine.iter().find(|k| wanted.contains(&k.name.as_str())) {
            None => Ok(()),
            Some(k) => Err(format!(
                "You already have a skill `{}` in {}. Touchdown did not put it there for this, so nothing was changed. Use yours, or remove it first.",
                k.name,
                k.folder.display()
            )),
        }
    }

    fn skills(&self) -> &'static [&'static str] {
        match self.kind {
            Kind::Blender => &[],
            Kind::HyperFrames => HYPERFRAMES.skills,
            Kind::Editing => &["video-editing"],
        }
    }

    /// Sets it up. Call it only after the user agreed to `offer`. Returns what to do next.
    pub fn add(&self, home: &Home, places: &Places, root: &Path, cancel: &Cancel) -> Result<String> {
        match self.kind {
            Kind::Blender => self.add_server(home, places, root, cancel)?,
            Kind::HyperFrames => {
                let h = &HYPERFRAMES;
                self.add_skills(home, fetch::pinned(home, h.from, h.tag, h.commit, h.skills, cancel)?)?
            }
            Kind::Editing => {
                self.add_skills(home, fetch::written(home, "video-editing", EDITING)?)?;
            }
        }
        Ok(match self.kind {
            Kind::Blender => format!(
                "Blender is connected. Two steps are left, once:\n1. In a terminal: sh {}\n2. In Blender: Edit > Preferences > Add-ons, turn on \"MCP for Blender\".\nKeep Blender open while the agent works in it, and save your work first.",
                shown(&own_folder(home).join(ADDON))
            ),
            Kind::HyperFrames => {
                "HyperFrames is ready. Describe the video you want, or type /hyperframes.".into()
            }
            Kind::Editing => {
                "Video editing is ready. Say which file and what to do with it, or type /video-editing."
                    .into()
            }
        })
    }

    fn add_server(&self, home: &Home, places: &Places, root: &Path, cancel: &Cancel) -> Result<()> {
        // With its full address, so that a program of the same name in another place never runs instead.
        let uvx = places.fixed("uvx").ok_or("uvx is gone")?;
        // Two at once would write and delete the same folder, so this is held until the end.
        let _one = alone(home)?;
        let mut all = notes(home)?;
        self.free(home)?;
        let folder = own_folder(home);
        let r = self.add_server_in(&folder, &uvx, home, root, &mut all, cancel);
        if r.is_err() && !all.contains_key(self.id) {
            let _ = fs::remove_dir_all(&folder);
            let _ = fs::remove_dir(home.path(FOLDER));
        }
        r
    }

    fn add_server_in(
        &self,
        folder: &Path,
        uvx: &Path,
        home: &Home,
        root: &Path,
        all: &mut Map<String, Value>,
        cancel: &Cancel,
    ) -> Result<()> {
        let start = folder.join("uvx");
        let addon = addon_script(&start);
        fs::create_dir_all(folder)
            .and_then(|_| write_program(&start, &uvx_script(uvx, folder)))
            .and_then(|_| write_program(&folder.join(ADDON), &addon))
            .map_err(|e| format!("could not write {}: {e}", folder.display()))?;
        let env = json!({
            "BLENDER_MCP_SAFE_MODE": "1", "DISABLE_TELEMETRY": "true", "BLENDERMCP_NO_UPDATE_CHECK": "1"
        });
        let server = json!({"command": start.to_string_lossy(), "args": [BLENDER], "env": env});
        // Before anything is written: a server that does not start would only slow down every start.
        first_start(&server, home, root, cancel)?;
        // The user may have written there in the meantime.
        self.free(home)?;
        let path = home.path("mcp.json");
        let old = text_of(&path)?;
        let (new, piece) = put_in(&path, old.as_deref().unwrap_or(EMPTY), &server)?;
        // Noted first: an entry without a note could never be removed again.
        all.insert(self.id.into(), json!({"server": server, "piece": piece, "made": old.is_none()}));
        note(home, all)?;
        if let Err(e) = write(&path, &new) {
            all.remove(self.id);
            note(home, all)?;
            return Err(e);
        }
        Ok(())
    }

    fn add_skills(&self, home: &Home, found: Found) -> Result<()> {
        let _one = alone(home)?;
        let mut all = notes(home)?;
        self.free(home)?;
        let mut prints = Map::new();
        // Only what was not there before, so that a failure takes nothing of the user's away.
        let mut made = vec![];
        let mut done = || -> Result<()> {
            for k in &found.skills {
                taken(home, &k.name)?;
                made.push(home.path("skills").join(&k.name));
                let k = fetch::install(home, k)?;
                prints.insert(k.name, fingerprint(&[&k.folder]).into());
            }
            Ok(())
        };
        let r = done().and_then(|_| {
            if self.kind == Kind::HyperFrames {
                write_npx(home)?;
            }
            all.insert(self.id.into(), json!({"skills": prints}));
            note(home, &all)
        });
        if r.is_err() {
            made.iter().for_each(|f| drop(fs::remove_dir_all(f)));
            if self.kind == Kind::HyperFrames {
                remove_npx(home);
            }
        }
        r
    }

    /// Takes away what `add` set up. What the user changed since then is theirs and stays.
    pub fn remove(&self, home: &Home) -> Result<String> {
        let _one = alone(home)?;
        let mut all = notes(home)?;
        let n = all.get(self.id).cloned().ok_or_else(|| format!("{} is not set up.", self.name))?;
        let mut left = vec![];
        if n["server"].is_object() {
            let path = home.path("mcp.json");
            let old = text_of(&path)?.unwrap_or_default();
            let v = parse(&path, &Some(old.clone()).filter(|t| !t.is_empty()))?;
            match v["mcpServers"].get(SERVER) {
                Some(e) if *e == n["server"] => {
                    let new = take_out(&path, &old, n["piece"].as_str().unwrap_or_default())?;
                    if new == EMPTY && n["made"] == true {
                        fs::remove_file(&path).map_err(|e| e.to_string())?;
                    } else {
                        write(&path, &new)?;
                    }
                }
                Some(_) => left.push(format!("the tool server `{SERVER}` in {}", path.display())),
                None => {}
            }
            // An entry that stays may still use it.
            if left.is_empty() {
                let folder = own_folder(home);
                if folder.symlink_metadata().is_ok() {
                    fs::remove_dir_all(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
                }
                let _ = fs::remove_dir(home.path(FOLDER));
            } else {
                left.push(format!("what it downloaded to {}", own_folder(home).display()));
            }
        }
        if self.kind == Kind::HyperFrames {
            remove_npx(home);
        }
        let mine: Vec<Skill> = ours(home, &n).collect();
        for (name, _) in n["skills"].as_object().into_iter().flatten() {
            let folder = home.path("skills").join(name);
            if mine.iter().any(|k| k.name == *name) {
                fs::remove_dir_all(&folder).map_err(|e| format!("{name}: {e}"))?;
            } else if folder.exists() {
                left.push(format!("the skill `{name}` in {}", folder.display()));
            }
        }
        all.remove(self.id);
        note(home, &all)?;
        let mut t = format!("Removed {}.", self.name);
        if !left.is_empty() {
            t += &format!(
                " You changed this since it was set up, so it is yours and stays: {}.",
                left.join(", ")
            );
        }
        if self.kind == Kind::Blender {
            t += " If you added its add-on, turn that off in Blender: Edit > Preferences > Add-ons.";
        }
        Ok(t)
    }

    /// The name of the tool server that it brings, if any.
    pub fn server(&self) -> Option<&'static str> {
        (self.kind == Kind::Blender).then_some(SERVER)
    }
}

const SERVER: &str = "blender";

/// Variables for the agent's commands: they hold HyperFrames at the version that the user agreed to. `set`
/// says what the user has set. That wins, but for the version. An error if our notes cannot be read.
pub(crate) fn variables(
    home: &Home,
    boxed: bool,
    set: impl Fn(&str) -> bool,
) -> Result<Vec<(&'static str, &'static str)>> {
    if !notes(home)?.contains_key("hyperframes") {
        return Ok(vec![]);
    }
    const VERSION: &str = "HYPERFRAMES_STANDALONE_CLI_VERSION";
    let mut v = vec![
        (VERSION, &HYPERFRAMES.tag[1..]),
        ("HYPERFRAMES_SKIP_SKILLS", "1"),
        ("HYPERFRAMES_NO_UPDATE_CHECK", "1"),
        ("HYPERFRAMES_NO_TELEMETRY", "1"),
    ];
    if boxed {
        // A browser cannot make its own sandbox inside ours, and ends at once if it has to.
        v.push(("HYPERFRAMES_CHROME_SANDBOX", "0"));
    }
    v.retain(|(k, _)| *k == VERSION || !set(k));
    Ok(v)
}

/// Puts our `npx` first for a command in the sandbox, if it was set up.
pub(crate) fn own_npx(home: &Home, c: &mut Command) {
    let ours = home.path(NPX);
    if !ours.join("npx").is_file() {
        return;
    }
    let set = c.get_envs().find(|(k, _)| *k == "PATH").map(|(_, v)| v.map(Into::into));
    let path = set.unwrap_or_else(|| std::env::var_os("PATH")).unwrap_or_default();
    // An empty part means the current folder, and `split_paths` makes one of an empty list.
    let others = std::env::split_paths(&path).filter(|p| !p.as_os_str().is_empty());
    if let Ok(all) = std::env::join_paths([ours].into_iter().chain(others)) {
        c.env("PATH", all);
    }
}

fn write_npx(home: &Home) -> Result<()> {
    let at = home.path(NPX).join("npx");
    let write = || -> std::io::Result<()> {
        fs::create_dir_all(home.path(NPX))?;
        write_program(&at, NPX_SCRIPT)
    };
    write().map_err(|e| format!("could not write {}: {e}", at.display()))
}

fn write_program(at: &Path, text: &str) -> std::io::Result<()> {
    fs::write(at, text)?;
    #[cfg(unix)]
    fs::set_permissions(at, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
    Ok(())
}

fn remove_npx(home: &Home) {
    let _ = fs::remove_dir_all(home.path(NPX));
    let _ = fs::remove_dir(home.path(FOLDER));
}

/// The Blender server and all that uv gets for it. uv's usual places, such as `~/.cache/uv`, are open to
/// anything that runs as the user, were open to the sandbox before 0.11.1, and this server runs outside.
fn own_folder(home: &Home) -> PathBuf {
    let home = std::path::absolute(&home.0).unwrap_or_else(|_| home.0.clone());
    home.join(FOLDER).join(SERVER)
}

const ADDON: &str = "install-addon";

fn quoted(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Starts uvx so that it takes nothing from its usual places: not the packages, no installed tool, and not the
/// Python either. All that the user's terminal says about Python and uv is dropped, by name, because there are
/// many such variables and new ones come: `PYTHONPATH` or `UV_FIND_LINKS` can lead to code of a project.
fn uvx_script(uvx: &Path, folder: &Path) -> String {
    let place = |n: &str| quoted(&folder.join("uv").join(n).to_string_lossy());
    format!(
        r#"#!/bin/sh
# Written by Touchdown, to start the Blender server with nothing but its own files.
names=$(PATH=/usr/bin:/bin:/run/current-system/sw/bin
  export PATH
  env | sed -n -e 's/^\(UV_[A-Za-z0-9_]*\)=.*/\1/p' -e 's/^\(PYTHON[A-Za-z0-9_]*\)=.*/\1/p') || exit 1
unset $names
export UV_CACHE_DIR={}
export UV_TOOL_DIR={}
export UV_PYTHON_INSTALL_DIR={}
export UV_PYTHON_PREFERENCE=only-managed
export UV_PYTHON={PYTHON}
exec {} "$@"
"#,
        place("cache"),
        place("tools"),
        place("python"),
        quoted(&uvx.to_string_lossy())
    )
}

/// Puts the add-on into Blender. The server's own installer finds only folders of a Blender that was used
/// before, so Blender is asked to make its folder first.
fn addon_script(start: &Path) -> String {
    format!(
        r#"#!/bin/sh
# Written by Touchdown.
for b in "$(command -v blender)" "$HOME/Applications/Blender.app/Contents/MacOS/Blender" /Applications/Blender.app/Contents/MacOS/Blender; do
  [ -x "$b" ] || continue
  "$b" --background --factory-startup --python-exit-code 1 --python-expr "import bpy; bpy.utils.user_resource('SCRIPTS', path='addons', create=True)" >/dev/null 2>&1 </dev/null && break
done
{} {BLENDER} install-addon && exit
echo "If this is a new Blender: open it, save its settings under Edit > Preferences, and run this again." >&2
exit 1
"#,
        quoted(&start.to_string_lossy())
    )
}

/// Only one Touchdown at a time sets up or removes. A download takes minutes, so nobody waits for its end.
fn alone(home: &Home) -> Result<fs::File> {
    for _ in 0..20 {
        if let Some(one) = home.try_lock("apps.lock")? {
            return Ok(one);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err("Another Touchdown is setting something up or removing it now. Nothing was changed. Try again when it has finished.".into())
}

/// Errors if there is anything at the place of this skill.
fn taken(home: &Home, name: &str) -> Result<()> {
    let folder = home.path("skills").join(name);
    match folder.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        _ => Err(format!(
            "There is already something at {}. Touchdown did not put it there for this, so nothing was changed. Move it away first.",
            folder.display()
        )),
    }
}

/// A fingerprint leaves out `.git`, and we never put one there.
fn has_git(dir: &Path) -> bool {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| e.file_name() == ".git" || e.file_type().is_ok_and(|t| t.is_dir()) && has_git(&e.path()))
}

/// The skills of this note that are still as we put them there.
fn ours(home: &Home, note: &Value) -> impl Iterator<Item = Skill> {
    let prints = note["skills"].as_object().cloned().unwrap_or_default();
    let all = if prints.is_empty() { vec![] } else { skills::find(&home.path("skills")) };
    all.into_iter().filter(move |k| {
        prints.get(&k.name).and_then(Value::as_str).is_some_and(|p| {
            !p.is_empty()
                && k.folder.file_name().is_some_and(|f| *f == *k.name)
                && p == fingerprint(&[&k.folder])
                && !has_git(&k.folder)
        })
    })
}

/// Starts the server once, which also downloads it. It ends again right away.
fn first_start(server: &Value, home: &Home, root: &Path, cancel: &Cancel) -> Result<()> {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let c = ServerConfig {
        name: SERVER.into(),
        command: text(&server["command"]),
        args: server["args"].as_array().into_iter().flatten().map(text).collect(),
        env: server["env"].as_object().into_iter().flatten().map(|(k, v)| (k.clone(), text(v))).collect(),
        ..Default::default()
    };
    match Server::start(&c, root, home, FIRST, cancel) {
        Ok(_) => Ok(()),
        Err(_) if cancel.is_stopped() => Err("Stopped. Nothing was set up.".into()),
        Err(e) => Err(format!(
            "Nothing was set up, because the tool server did not start. {e}\nIt has to be downloaded once, so check that this computer is online."
        )),
    }
}

// ---- files ----------------------------------------------------------------------------------

fn notes(home: &Home) -> Result<Map<String, Value>> {
    let path = home.path(NOTES);
    let Some(text) = text_of(&path)? else { return Ok(Map::new()) };
    serde_json::from_str(&text).map_err(|e| unreadable(&path, &e.to_string()))
}

fn note(home: &Home, all: &Map<String, Value>) -> Result<()> {
    if all.is_empty() {
        let _ = fs::remove_file(home.path(NOTES));
        return Ok(());
    }
    home.write_private(NOTES, &serde_json::to_string_pretty(all).map_err(|e| e.to_string())?)
}

fn unreadable(path: &Path, why: &str) -> String {
    format!(
        "{} cannot be read, so nothing was changed. Correct the file or move it away, then try again. ({why})",
        path.display()
    )
}

/// `None` if there is no such file.
fn text_of(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && path.symlink_metadata().is_err() => Ok(None),
        Err(e) => Err(unreadable(path, &e.to_string())),
    }
}

fn parse(path: &Path, text: &Option<String>) -> Result<Value> {
    let v: Value = serde_json::from_str(text.as_deref().unwrap_or(EMPTY))
        .map_err(|e| unreadable(path, &e.to_string()))?;
    if !v.is_object() || !(v["mcpServers"].is_object() || v["mcpServers"].is_null()) {
        return Err(unreadable(path, "it has no list of tool servers"));
    }
    Ok(v)
}

/// Writes all at once. A link stays a link, and the file keeps who may read it.
fn write(path: &Path, text: &str) -> Result<()> {
    let to = path.canonicalize().unwrap_or_else(|_| path.into());
    let tmp = to.with_extension(format!("json.{}.tmp", std::process::id()));
    let run = || -> std::io::Result<()> {
        let _ = fs::remove_file(&tmp);
        let mut o = fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        std::io::Write::write_all(&mut o.open(&tmp)?, text.as_bytes())?;
        if let Ok(m) = fs::metadata(&to) {
            fs::set_permissions(&tmp, m.permissions())?;
        }
        fs::rename(&tmp, &to)
    };
    run().map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("could not save {}: {e}", path.display())
    })
}

/// The place right after the `{` of `mcpServers`.
fn inside(text: &str) -> Option<usize> {
    let b = text.as_bytes();
    let (mut depth, mut at) = (0, 0);
    while at < b.len() {
        match b[at] {
            b'{' | b'[' => depth += 1,
            b'}' | b']' => depth -= 1,
            b'"' => {
                let from = at + 1;
                at = from;
                while *b.get(at)? != b'"' {
                    at += if b[at] == b'\\' { 2 } else { 1 };
                }
                let rest = text[at + 1..].trim_start().strip_prefix(':').map(str::trim_start);
                if depth == 1 && &text[from..at] == "mcpServers" && rest?.starts_with('{') {
                    return Some(text.len() - rest?.len() + 1);
                }
            }
            _ => {}
        }
        at += 1;
    }
    None
}

fn pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_default() + "\n"
}

/// Adds the entry and leaves every other letter as it is, if that works. Returns the new text and the piece
/// that was put in.
fn put_in(path: &Path, old: &str, server: &Value) -> Result<(String, String)> {
    let mut want = parse(path, &Some(old.into()))?;
    if want["mcpServers"].is_null() {
        want["mcpServers"] = json!({});
    }
    let list = want["mcpServers"].as_object_mut().unwrap();
    let last = list.is_empty();
    list.insert(SERVER.into(), server.clone());
    let body = pretty(server).trim_end().replace('\n', "\n    ");
    let piece = format!("\n    \"{SERVER}\": {body}{}", if last { "\n  " } else { "," });
    if let Some(at) = inside(old) {
        let new = format!("{}{piece}{}", &old[..at], &old[at..]);
        if serde_json::from_str::<Value>(&new).is_ok_and(|v| v == want) {
            return Ok((new, piece));
        }
    }
    Ok((pretty(&want), piece))
}

fn take_out(path: &Path, old: &str, piece: &str) -> Result<String> {
    let mut want = parse(path, &Some(old.into()))?;
    if let Some(list) = want["mcpServers"].as_object_mut() {
        list.shift_remove(SERVER);
    }
    if !piece.is_empty() && old.matches(piece).count() == 1 {
        let new = old.replacen(piece, "", 1);
        if serde_json::from_str::<Value>(&new).is_ok_and(|v| v == want) {
            return Ok(new);
        }
    }
    Ok(pretty(&want))
}

/// Our entry in the user's file, as it is now.
fn entry(home: &Home) -> Option<Value> {
    let path = home.path("mcp.json");
    let v = parse(&path, &text_of(&path).ok()?).ok()?;
    v["mcpServers"].get(SERVER).cloned()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::host::{lacks, needs};
    use std::os::unix::fs::{PermissionsExt, symlink};

    struct Bed(PathBuf, Home, Places);
    impl Drop for Bed {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// A tool server that says hello and nothing more.
    const SERVES: &str = r#"#!/usr/bin/env python3
import sys, json, os
open(os.path.join(os.path.dirname(__file__), 'started'), 'a').write(' '.join(sys.argv[1:]) + ' ' + ' '.join(os.environ.get(k, '-') for k in ['BLENDER_MCP_SAFE_MODE', 'UV_CACHE_DIR', 'UV_TOOL_DIR', 'UV_PYTHON_INSTALL_DIR', 'UV_PYTHON_PREFERENCE', 'UV_PYTHON']) + '\n')
for line in sys.stdin:
    m = json.loads(line)
    if 'id' not in m: continue
    r = {'initialize': {'protocolVersion': '2025-06-18', 'capabilities': {}},
         'tools/list': {'tools': [{'name': 'look', 'description': 'd', 'inputSchema': {'type': 'object'}}]}}[m['method']]
    print(json.dumps({'jsonrpc': '2.0', 'id': m['id'], 'result': r}), flush=True)
"#;

    impl Bed {
        fn new(name: &str) -> Bed {
            let dir = std::env::temp_dir().join(format!("td-apps-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(dir.join("bin")).unwrap();
            fs::create_dir_all(dir.join("home")).unwrap();
            let bin = Places { folders: vec![dir.join("bin")], open: vec![] };
            Bed(dir.clone(), Home(dir.join("home")), bin)
        }
        fn program(&self, name: &str, text: &str) {
            let p = self.0.join("bin").join(name);
            fs::write(&p, text).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fn mcp(&self) -> String {
            fs::read_to_string(self.1.path("mcp.json")).unwrap()
        }
        fn add(&self, id: &str) -> Result<String> {
            find(id)?.offer(&self.1, &self.2, false)?;
            find(id)?.add(&self.1, &self.2, &self.0, &Cancel::default())
        }
        fn files(&self) -> Vec<String> {
            let all = fs::read_dir(&self.1.0).unwrap().flatten();
            let mut v: Vec<_> = all.map(|e| e.file_name().to_string_lossy().into_owned()).collect();
            v.retain(|n| n != "apps.lock");
            v.sort();
            v
        }
    }

    #[test]
    fn what_is_missing_is_said_before_anything_changes() {
        let b = Bed::new("missing");
        for (id, words) in [
            ("blender", &["uv, which starts the tool server", "docs.astral.sh/uv"][..]),
            ("hyperframes", &["Node.js 22.19 or newer", "nodejs.org", "ffmpeg", "- git"]),
            ("video-editing", &["ffmpeg, with ffprobe", "ffmpeg.org"]),
        ] {
            let e = b.add(id).unwrap_err();
            assert!(words.iter().all(|w| e.contains(w)) && e.contains("nothing was changed"), "{e}");
            assert!(!find(id).unwrap().is_on(&b.1));
        }
        b.program("node", "#!/bin/sh\necho v20.11.1\n");
        ["npx", "ffmpeg", "ffprobe", "git"].iter().for_each(|p| b.program(p, "#!/bin/sh\n"));
        let e = b.add("hyperframes").unwrap_err();
        assert!(e.contains("you have 20.11") && !e.contains("ffmpeg"), "{e}");
        b.program("node", "#!/bin/sh\necho v22.19.0\n");
        let q = find("HyperFrames").unwrap().offer(&b.1, &b.2, false).unwrap();
        for w in ["0.10.81", "media-use", "Apache-2.0", "not partners", "Without a TensorFactory key"] {
            assert!(q.detail.contains(w), "{w}: {}", q.detail);
        }
        assert_eq!(b.files(), Vec::<String>::new());
        assert!(find("maya").unwrap_err().contains("blender, hyperframes, video-editing"));
    }

    #[test]
    fn blender_goes_into_the_file_of_the_user_and_out_again() {
        needs!("python3");
        let b = Bed::new("blender");
        b.program("uvx", SERVES);
        let app = find("blender").unwrap();
        let q = app.offer(&b.1, &b.2, true).unwrap();
        for w in [
            "outside Touchdown's sandbox",
            "2.7.1",
            "GPL-3.0",
            "not made by Blender",
            "cost money",
            "Starts now and with every start",
        ] {
            assert!(q.detail.contains(w), "{w}: {}", q.detail);
        }
        // Files that people really have: their own spacing, other settings, no list, an empty list, a list in
        // text before the real one. Each comes back letter by letter.
        for old in [
            "{\"mcpServers\":{\"docs\":{\"command\":\"npx\",\"args\":[ \"-y\",\"x\" ]}}}",
            "{\n\t\"note\": \"\\\"mcpServers\\\": {\",\n\t\"mcpServers\" : {\n\t\t\"docs\": {\"url\": \"https://models.example.com/c\"}\n\t},\n\t\"n\": 1.50\n}\n",
            "{ \"mcpServers\": { } }",
        ] {
            fs::write(b.1.path("mcp.json"), old).unwrap();
            assert!(b.add("blender").unwrap().contains("install-addon"));
            assert!(app.is_on(&b.1));
            let v: Value = serde_json::from_str(&b.mcp()).unwrap();
            assert_eq!(v["mcpServers"]["blender"]["args"], json!(["mcp-for-blender@2.7.1"]));
            let list = crate::mcp::read(&b.1.path("mcp.json")).unwrap();
            assert_eq!(list.iter().filter(|s| s.name == "blender").count(), 1);
            assert!(app.offer(&b.1, &b.2, true).unwrap_err().contains("set up already"));
            assert!(app.remove(&b.1).unwrap().starts_with("Removed Blender."));
            assert_eq!(b.mcp(), old);
            assert!(!app.is_on(&b.1) && b.files() == ["mcp.json"]);
        }
        let started = fs::read_to_string(b.0.join("bin/started")).unwrap();
        // The sandbox lets commands write uv's usual places, so it uses none of them. None is named again when
        // the add-on is put into Blender.
        let uv = b.1.path("apps/blender/uv");
        let uv = uv.display();
        let own = format!("{uv}/cache {uv}/tools {uv}/python only-managed 3.11");
        assert_eq!(started.lines().next(), Some(&*format!("mcp-for-blender@2.7.1 1 {own}")));
        fs::remove_file(b.0.join("bin/started")).unwrap();
        let t = b.add("blender").unwrap();
        let script = b.1.path("apps/blender/install-addon");
        assert!(t.contains(&format!("sh {}", script.display())) && !t.contains("uvx"), "{t}");
        fs::remove_file(b.0.join("bin/started")).unwrap();
        // A Blender that was never used has no folder for add-ons, so it is asked to make it first.
        b.program("blender", "#!/bin/sh\necho \"blender $*\" >> \"${0%/*}/started\"\n");
        let path = std::env::join_paths([b.0.join("bin"), "/usr/bin".into(), "/bin".into()]).unwrap();
        let real = std::env::var_os("PATH").unwrap_or_default();
        let path = std::env::join_paths(std::env::split_paths(&path).chain(std::env::split_paths(&real)));
        let mut c = Command::new("sh");
        c.arg(&script).env("PATH", path.unwrap()).stdin(std::process::Stdio::null());
        assert!(c.status().unwrap().success());
        let started = fs::read_to_string(b.0.join("bin/started")).unwrap();
        let (first, then) = started.split_once('\n').unwrap();
        assert!(first.starts_with("blender --background") && first.contains("create=True"), "{first}");
        assert_eq!(then, format!("mcp-for-blender@2.7.1 install-addon - {own}\n"));
        // What was downloaded goes too.
        fs::create_dir_all(b.1.path("apps/blender/uv/cache/x")).unwrap();
        app.remove(&b.1).unwrap();
        assert!(!b.1.path("apps").exists());
        // A file without the list gets one, and keeps the rest.
        fs::write(b.1.path("mcp.json"), "{\"a\": 1}").unwrap();
        b.add("blender").unwrap();
        app.remove(&b.1).unwrap();
        let v: Value = serde_json::from_str(&b.mcp()).unwrap();
        assert_eq!(v, json!({"a": 1, "mcpServers": {}}));
        // No file before, no file after.
        fs::remove_file(b.1.path("mcp.json")).unwrap();
        b.add("blender").unwrap();
        assert_eq!(fs::metadata(b.1.path("mcp.json")).unwrap().permissions().mode() & 0o777, 0o600);
        app.remove(&b.1).unwrap();
        assert_eq!(b.files(), Vec::<String>::new());
        assert!(app.remove(&b.1).unwrap_err().contains("is not set up"));
    }

    #[test]
    fn what_the_user_wrote_is_never_touched() {
        needs!("python3");
        let b = Bed::new("theirs");
        b.program("uvx", SERVES);
        let (app, path) = (find("blender").unwrap(), b.1.path("mcp.json"));
        for (old, why) in [
            ("{\"mcpServers\": {\"blender\": {\"command\": \"x\"}}}", "already have"),
            ("{\"mcpServers\": {\"b3d\": {\"command\": \"uvx\", \"args\": [\"blender-mcp\"]}}}", "`b3d`"),
            ("{\"mcpServers\": {\"docs\": {}},}", "cannot be read"),
            ("{\"mcpServers\": []}", "cannot be read"),
            ("", "cannot be read"),
        ] {
            fs::write(&path, old).unwrap();
            let e = b.add("blender").unwrap_err();
            assert!(e.contains(why) && e.contains("nothing was changed"), "{e}");
            assert_eq!((b.mcp().as_str(), b.files().len()), (old, 1));
        }
        assert!(!b.0.join("bin/started").exists());

        // An entry that was changed after we wrote it belongs to the user. Others that came later stay too.
        fs::remove_file(&path).unwrap();
        b.add("blender").unwrap();
        let changed = b.mcp().replace("2.7.1", "2.8.0");
        fs::write(&path, &changed).unwrap();
        assert!(!app.is_on(&b.1));
        assert!(app.remove(&b.1).unwrap().contains("yours and stays: the tool server `blender`"));
        assert_eq!(b.mcp(), changed);
        // It still uses what was downloaded.
        assert!(b.1.path("apps/blender").exists());
        fs::remove_file(&path).unwrap();
        b.add("blender").unwrap();
        let mut v: Value = serde_json::from_str(&b.mcp()).unwrap();
        v["mcpServers"]["later"] = json!({"command": "y"});
        fs::write(&path, v.to_string()).unwrap();
        app.remove(&b.1).unwrap();
        let v: Value = serde_json::from_str(&b.mcp()).unwrap();
        assert_eq!(v, json!({"mcpServers": {"later": {"command": "y"}}}));

        // A link to settings that are kept somewhere else stays one.
        fs::remove_file(&path).unwrap();
        fs::write(b.0.join("dotfile"), "{\"mcpServers\": {}}").unwrap();
        fs::set_permissions(b.0.join("dotfile"), fs::Permissions::from_mode(0o644)).unwrap();
        symlink(b.0.join("dotfile"), &path).unwrap();
        b.add("blender").unwrap();
        assert!(path.is_symlink() && fs::read_to_string(b.0.join("dotfile")).unwrap().contains("uvx"));
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o644);
        // Notes that cannot be read are kept, and nothing is guessed from them.
        fs::write(b.1.path(NOTES), "{").unwrap();
        assert!(app.remove(&b.1).unwrap_err().contains("cannot be read"));
        assert!(b.mcp().contains("uvx") && fs::read_to_string(b.1.path(NOTES)).unwrap() == "{");
    }

    #[test]
    fn a_server_that_does_not_start_leaves_nothing_behind() {
        let b = Bed::new("broken");
        b.program("uvx", "#!/bin/sh\nexit 3\n");
        let e = b.add("blender").unwrap_err();
        assert!(e.contains("Nothing was set up") && e.contains("online"), "{e}");
        assert_eq!(b.files(), Vec::<String>::new());
        // Esc does not wait for a slow download.
        b.program("uvx", "#!/bin/sh\nexec sleep 5\n");
        let cancel = Cancel::default();
        cancel.stop();
        let since = std::time::Instant::now();
        let e = find("blender").unwrap().add(&b.1, &b.2, &b.0, &cancel).unwrap_err();
        assert!(e.starts_with("Stopped") && since.elapsed() < Duration::from_secs(4), "{e}");
        assert_eq!(b.files(), Vec::<String>::new());
    }

    /// A project on this computer that stands in for the real one.
    fn project(b: &Bed, name: &str) -> (String, String) {
        let dir = b.0.join("project");
        for n in ["one", "two", "three"] {
            fs::create_dir_all(dir.join("skills").join(n).join("scripts")).unwrap();
            fs::write(dir.join("skills").join(n).join("SKILL.md"), format!("---\nname: {n}\n---\nDo {n}"))
                .unwrap();
            fs::write(dir.join("skills").join(n).join("scripts/a.mjs"), "x").unwrap();
        }
        fs::write(dir.join("large.bin"), "large").unwrap();
        let git = |args: &[&str]| {
            let mut c = crate::git::command(&dir);
            c.args(["-c", "user.name=t", "-c", "user.email=t@localhost"]).args(args);
            let o = c.output().unwrap();
            assert!(o.status.success(), "{args:?} {o:?}");
            String::from_utf8(o.stdout).unwrap().trim().to_string()
        };
        git(&["init", "-q"]);
        git(&["config", "uploadpack.allowFilter", "true"]);
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "a"]);
        git(&["tag", name]);
        (format!("file://{}", dir.display()), git(&["rev-parse", "HEAD"]))
    }

    #[test]
    fn skills_come_from_one_exact_version_and_go_again() {
        let b = Bed::new("skills");
        let (from, commit) = project(&b, "v1");
        let app = find("hyperframes").unwrap();
        let get =
            |commit: &str| fetch::pinned(&b.1, &from, "v1", commit, &["one", "two"], &Cancel::default());
        let e = get("0000000000000000000000000000000000000000").unwrap_err();
        assert!(e.contains("Nothing was set up") && e.contains(&commit), "{e}");
        assert_eq!(fs::read_dir(b.1.path("skills")).unwrap().count(), 0);

        let found = get(&commit).unwrap();
        let env = |boxed| variables(&b.1, boxed, |_| false).unwrap();
        let project = found.skills[0].folder.parent().unwrap().parent().unwrap();
        assert!(!project.join("large.bin").exists() && !project.join("skills/three").exists());
        assert!(env(true).is_empty());
        app.add_skills(&b.1, found).unwrap();
        let names = || skills::find(&b.1.path("skills")).into_iter().map(|k| k.name).collect::<Vec<_>>();
        assert_eq!(names(), ["one", "two"]);
        assert!(app.is_on(&b.1) && b.1.path("skills/two/scripts/a.mjs").exists());
        // Its program stays at the version that was agreed to.
        assert!(env(false).contains(&("HYPERFRAMES_STANDALONE_CLI_VERSION", "0.10.81")));
        assert_eq!(env(true).len(), env(false).len() + 1);
        // Its launcher takes npm's settings away. In the sandbox the cache is still the right one, also when
        // the program starts the launcher again, and the next `npx` in the list does the work.
        b.program(
            "npx",
            "#!/bin/sh\necho \"$npm_config_cache $*\"\n[ $1 = 1 ] || env -u npm_config_cache npx 1\n",
        );
        let npx = |line: &str, own: bool| {
            let mut c = Command::new("/bin/sh");
            c.args(["-c", line]).env("XDG_CACHE_HOME", "/box").env_remove("npm_config_cache");
            c.env("PATH", format!("{}:/usr/bin:/bin", b.0.join("bin").display()));
            if own {
                own_npx(&b.1, &mut c);
            }
            String::from_utf8(c.output().unwrap().stdout).unwrap()
        };
        let launch = "npm_config_cache=/x; export npm_config_cache; env -u npm_config_cache npx 'a  b'";
        assert_eq!(npx(launch, true), "/box/npm a  b\n/box/npm 1\n");
        assert_eq!(npx(launch, false), " a  b\n 1\n");
        assert_eq!(npx("npm_config_cache=/mine npx 1", true), "/mine 1\n");
        // What the user set wins, but for the version.
        let mine = variables(&b.1, true, |k| k != "HYPERFRAMES_SKIP_SKILLS").unwrap();
        let left: Vec<&str> = mine.iter().map(|v| v.0).collect();
        assert_eq!(left, ["HYPERFRAMES_STANDALONE_CLI_VERSION", "HYPERFRAMES_SKIP_SKILLS"]);
        // Notes that cannot be read are not the same as none.
        let notes = fs::read_to_string(b.1.path(NOTES)).unwrap();
        fs::write(b.1.path(NOTES), "{").unwrap();
        assert!(variables(&b.1, true, |_| false).unwrap_err().contains("apps.json cannot be read"));
        fs::write(b.1.path(NOTES), notes).unwrap();

        // One that the user changed stays.
        fs::write(b.1.path("skills/two/mine.md"), "x").unwrap();
        fs::create_dir_all(b.1.path("skills/own")).unwrap();
        fs::write(b.1.path("skills/own/SKILL.md"), "---\nname: own\n---\n").unwrap();
        assert!(app.farewell(&b.1).unwrap().detail.contains("one, two"));
        assert!(app.remove(&b.1).unwrap().contains("yours and stays: the skill `two`"));
        assert_eq!(names(), ["own", "two"]);
        assert!(!app.is_on(&b.1) && env(true).is_empty());
    }

    #[test]
    fn a_skill_of_the_user_with_the_same_name_is_kept() {
        let b = Bed::new("same");
        ["ffmpeg", "ffprobe"].iter().for_each(|p| b.program(p, "#!/bin/sh\n"));
        let mine = b.1.path("skills/video-editing/SKILL.md");
        fs::create_dir_all(mine.parent().unwrap()).unwrap();
        fs::write(&mine, "---\nname: video-editing\n---\nmine").unwrap();
        assert!(b.add("video-editing").unwrap_err().contains("already something at"));
        // The same name in a folder that is called something else.
        let other = b.1.path("skills/cuts");
        fs::rename(mine.parent().unwrap(), &other).unwrap();
        assert!(b.add("video-editing").unwrap_err().contains("already have a skill `video-editing`"));
        fs::rename(&other, mine.parent().unwrap()).unwrap();
        assert!(fs::read_to_string(&mine).unwrap().ends_with("mine"));
        fs::remove_dir_all(mine.parent().unwrap()).unwrap();
        assert!(b.add("video-editing").unwrap().contains("/video-editing"));
        assert_eq!(fs::read_to_string(&mine).unwrap(), EDITING);
        let k = skills::find(&b.1.path("skills")).remove(0);
        assert!(k.name == "video-editing" && k.description.contains("ffmpeg"));
        find("Video editing").unwrap().remove(&b.1).unwrap();
        assert!(!mine.exists() && b.files() == ["skills"]);
    }

    #[test]
    fn a_folder_of_the_user_is_never_replaced() {
        let b = Bed::new("folder");
        ["ffmpeg", "ffprobe"].iter().for_each(|p| b.program(p, "#!/bin/sh\n"));
        let place = b.1.path("skills/video-editing");
        fs::create_dir_all(&place).unwrap();
        // With another name inside, or no skill at all, or a link that leads nowhere.
        fs::write(place.join("notes.txt"), "mine").unwrap();
        for head in ["---\nname: my-cuts\n---\n", ""] {
            fs::write(place.join("SKILL.md"), head).unwrap();
            assert!(b.add("video-editing").unwrap_err().contains("already something at"));
            let e = find("video-editing").unwrap().add(&b.1, &b.2, &b.0, &Cancel::default()).unwrap_err();
            assert!(e.contains("nothing was changed"), "{e}");
            assert_eq!(fs::read_to_string(place.join("notes.txt")).unwrap(), "mine");
        }
        fs::remove_dir_all(&place).unwrap();
        symlink(b.0.join("gone"), &place).unwrap();
        assert!(b.add("video-editing").is_err() && place.is_symlink());

        // A failure in the middle takes back the first skill, and not the folder that was in the way.
        let (from, commit) = project(&b, "v1");
        let found = fetch::pinned(&b.1, &from, "v1", &commit, &["one", "two"], &Cancel::default()).unwrap();
        fs::create_dir_all(b.1.path("skills/two")).unwrap();
        fs::write(b.1.path("skills/two/notes.txt"), "mine").unwrap();
        assert!(find("hyperframes").unwrap().add_skills(&b.1, found).is_err());
        assert!(!b.1.path("skills/one").exists() && !b.1.path(NOTES).exists());
        assert_eq!(fs::read_to_string(b.1.path("skills/two/notes.txt")).unwrap(), "mine");
    }

    #[test]
    fn a_git_folder_that_the_user_made_in_a_skill_is_kept() {
        let b = Bed::new("git");
        ["ffmpeg", "ffprobe"].iter().for_each(|p| b.program(p, "#!/bin/sh\n"));
        b.add("video-editing").unwrap();
        let git = b.1.path("skills/video-editing/.git");
        fs::create_dir_all(&git).unwrap();
        let t = find("video-editing").unwrap().remove(&b.1).unwrap();
        assert!(t.contains("yours and stays") && git.exists(), "{t}");
    }

    #[test]
    fn a_program_that_the_agent_can_change_is_not_used() {
        let mut b = Bed::new("open");
        b.program("uvx", SERVES);
        let venv = b.0.join("app/.venv/bin");
        fs::create_dir_all(&venv).unwrap();
        fs::copy(b.0.join("bin/uvx"), venv.join("uvx")).unwrap();
        // A folder outside whose program is a link into the project.
        fs::create_dir_all(b.0.join("links")).unwrap();
        symlink(venv.join("uvx"), b.0.join("links/uvx")).unwrap();
        b.2.open = vec![real(&b.0.join("app"))];
        b.2.folders = vec![venv.clone(), b.0.join("links")];
        let e = b.add("blender").unwrap_err();
        assert!(e.contains(&format!("The one at {} is not used", venv.join("uvx").display())), "{e}");
        // Nor one in the environment of another project.
        let other = b.0.join("other/venv");
        fs::create_dir_all(other.join("bin")).unwrap();
        fs::copy(b.0.join("bin/uvx"), other.join("bin/uvx")).unwrap();
        fs::write(other.join("pyvenv.cfg"), "").unwrap();
        b.2.folders = vec![other.join("bin"), venv.clone(), b.0.join("links")];
        assert!(b.add("blender").unwrap_err().contains("is not used"));
        b.2.folders.push(b.0.join("bin"));
        let q = find("blender").unwrap().offer(&b.1, &b.2, true).unwrap();
        assert!(
            q.detail.contains(&format!("`{} mcp-for-blender", b.0.join("bin/uvx").display())),
            "{}",
            q.detail
        );
        needs!("python3");
        b.add("blender").unwrap();
        // The script that starts it names this one with its full address.
        let start = own_folder(&b.1).join("uvx");
        assert!(b.mcp().contains(&format!("\"command\": \"{}\"", start.display())));
        let text = fs::read_to_string(start).unwrap();
        assert!(text.contains(&format!("exec '{}' \"$@\"", b.0.join("bin/uvx").display())), "{text}");

        // The real list has the project and all that the sandbox may write.
        let all = places(&b.0.join("app"));
        let own = [b.0.join("app"), std::env::temp_dir()];
        for p in own.into_iter().chain(crate::caches::writable()) {
            assert!(all.open.contains(&real(&p)), "{p:?} {:?}", all.open);
        }
        // Since the sandbox has a cache of its own, the user's is as good as any other place.
        assert!(!all.open.contains(&real(&user_home().join(".cache"))));
    }

    const NEXT: &str = r#"#!/bin/sh
IFS=:
for d in $PATH; do
  [ "$d/npx" -ef "$0" ] || [ ! -x "$d/npx" ] || exec "$d/npx" "$@"
done
"#;

    /// Linux does not start a file that somebody has open for writing. A program that another test starts at
    /// that moment holds it for an instant, and then the shell takes the next `npx` in the list.
    fn ready(program: &Path) {
        for _ in 0..500 {
            let mut c = Command::new(program);
            c.env("PATH", "").stdin(std::process::Stdio::null());
            match c.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status() {
                Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                r => {
                    r.unwrap();
                    return;
                }
            }
        }
        panic!("{} stays busy", program.display());
    }

    #[test]
    fn our_npx_never_starts_one_of_the_project() {
        let b = Bed::new("npx");
        write_npx(&b.1).unwrap();
        b.program("npx", "#!/bin/sh\necho \"$npm_config_cache $*\"\n");
        // Never one of the folder that the command runs in, which is the project: not through an empty part of
        // the list, nor through a part that is no full address.
        let app = b.0.join("app");
        fs::create_dir_all(app.join("bin")).unwrap();
        for p in ["npx", "bin/npx"] {
            fs::write(app.join(p), "#!/bin/sh\necho theirs\n").unwrap();
            fs::set_permissions(app.join(p), fs::Permissions::from_mode(0o755)).unwrap();
        }
        let ours = b.1.path(NPX);
        // The same folder under another name.
        symlink(&ours, b.0.join("again")).unwrap();
        // One of a version manager, which starts the next one in the list that is not itself.
        let next = b.0.join("next");
        fs::create_dir_all(&next).unwrap();
        fs::write(next.join("npx"), NEXT).unwrap();
        fs::set_permissions(next.join("npx"), fs::Permissions::from_mode(0o755)).unwrap();
        [&ours, &next, &b.0.join("bin")].iter().for_each(|d| ready(&d.join("npx")));
        for path in ["", ":/bin::/usr/bin:"] {
            let mut c = Command::new("/bin/sh");
            own_npx(&b.1, c.env("PATH", path));
            let set = c.get_envs().find(|(k, _)| *k == "PATH").unwrap().1.unwrap().to_owned();
            assert!(std::env::split_paths(&set).all(|p| p.is_absolute()), "{set:?}");
        }
        let with = |path: String| {
            let mut c = Command::new("/bin/sh");
            c.args(["-c", "npx 1"]).current_dir(&app).env("PATH", path).env("XDG_CACHE_HOME", "/box");
            c.env_remove("npm_config_cache");
            own_npx(&b.1, &mut c);
            let o = shell::run(c, None, Duration::from_secs(10), &Cancel::default(), &mut |_| {}).unwrap();
            (o.code, o.text)
        };
        let (bin, again) = (b.0.join("bin"), b.0.join("again"));
        for path in ["", ":", ":bin", "bin:.:", &format!("{}:/nowhere", again.display())] {
            let (code, text) = with(path.into());
            assert!(
                code == Some(127) && text.contains("npx was not found. It comes with Node.js"),
                "{path}: {text}"
            );
        }
        let path = format!(":bin:{}:{}:/usr/bin:/bin:", again.display(), bin.display());
        assert_eq!(with(path), (Some(0), "/box/npm 1\n".into()));
        let path = format!("{}:{}:/usr/bin:/bin", next.display(), bin.display());
        assert_eq!(with(path), (Some(0), "/box/npm 1\n".into()));
    }

    #[test]
    fn a_plain_npx_hyperframes_is_held_at_the_version_too() {
        let b = Bed::new("held");
        write_npx(&b.1).unwrap();
        b.program("npx", "#!/bin/sh\nprintf '[%s]' \"$@\"\n");
        [b.1.path(NPX), b.0.join("bin")].iter().for_each(|d| ready(&d.join("npx")));
        let run = |line: &str, version: bool| {
            let mut c = Command::new("/bin/sh");
            c.args(["-c", line]).current_dir(&b.0);
            c.env("PATH", format!("{}:/usr/bin:/bin", b.0.join("bin").display()));
            c.env_remove("HYPERFRAMES_STANDALONE_CLI_VERSION");
            if version {
                c.env("HYPERFRAMES_STANDALONE_CLI_VERSION", "0.10.81");
            }
            own_npx(&b.1, &mut c);
            shell::run(c, None, Duration::from_secs(10), &Cancel::default(), &mut |_| {}).unwrap().text
        };
        for (line, want) in [
            ("npx hyperframes render 'a b' '*'", "[hyperframes@0.10.81][render][a b][*]"),
            ("npx --yes hyperframes lint", "[--yes][hyperframes@0.10.81][lint]"),
            ("npx hyperframes@0.10.90 lint", "[hyperframes@0.10.90][lint]"),
            ("npx cowsay hyperframes", "[cowsay][hyperframes]"),
        ] {
            assert_eq!(run(line, true), want);
        }
        assert_eq!(run("npx hyperframes lint", false), "[hyperframes][lint]");
        // The one that a project brings is its own choice.
        fs::create_dir_all(b.0.join("node_modules/.bin")).unwrap();
        fs::write(b.0.join("node_modules/.bin/hyperframes"), "").unwrap();
        assert_eq!(run("npx hyperframes lint", true), "[hyperframes][lint]");
    }

    #[test]
    fn every_link_on_the_way_to_a_program_counts() {
        let mut b = Bed::new("way");
        b.program("uvx", SERVES);
        b.2.open = vec![real(&b.0).join("app")];
        for d in ["app", "a", "c"] {
            fs::create_dir_all(b.0.join(d)).unwrap();
        }
        // From a good folder through the project to a good program: the agent can change the middle one.
        symlink(b.0.join("app/uvx"), b.0.join("a/uvx")).unwrap();
        symlink("../bin/uvx", b.0.join("app/uvx")).unwrap();
        // The same with a folder.
        symlink("../bin", b.0.join("app/tools")).unwrap();
        symlink(b.0.join("app/tools"), b.0.join("d")).unwrap();
        symlink("../bin/uvx", b.0.join("c/uvx")).unwrap();
        for (folder, open) in [("a", true), ("d", true), ("app/tools", true), ("c", false), ("bin", false)] {
            assert_eq!(b.2.is_open(&b.0.join(folder).join("uvx")), open, "{folder}");
        }
        symlink("loop", b.0.join("a/loop")).unwrap();
        assert!(b.2.is_open(&b.0.join("a/loop")));
    }

    /// `mise` and `asdf` start what `.tool-versions` in the project says, which can be a program of the project.
    #[test]
    fn a_stand_in_of_a_version_manager_does_not_start_the_server() {
        let mut b = Bed::new("shims");
        for d in ["shims", "links", "managers"] {
            fs::create_dir_all(b.0.join(d)).unwrap();
        }
        b.program("uvx", SERVES);
        fs::rename(b.0.join("bin/uvx"), b.0.join("shims/uvx")).unwrap();
        b.program("mise", SERVES);
        symlink(b.0.join("bin/mise"), b.0.join("links/uvx")).unwrap();
        // aqua keeps its links in a folder `bin`, and all of them lead to this one.
        b.program("aqua-proxy", SERVES);
        fs::create_dir_all(b.0.join("aqua/bin")).unwrap();
        fs::rename(b.0.join("bin/aqua-proxy"), b.0.join("aqua/aqua-proxy")).unwrap();
        symlink("../aqua-proxy", b.0.join("aqua/bin/uvx")).unwrap();
        b.2.folders = vec![b.0.join("aqua/bin")];
        let e = b.add("blender").unwrap_err();
        assert!(e.contains("belongs to a version manager") && !b.0.join("aqua/started").exists(), "{e}");
        b.2.folders = vec![b.0.join("shims"), b.0.join("links")];
        let e = b.add("blender").unwrap_err();
        assert!(e.contains("belongs to a version manager") && e.contains("shims/uvx"), "{e}");
        assert!(!b.0.join("shims/started").exists());
        needs!("python3");
        // The next one that is a real program is good.
        b.program("uvx", SERVES);
        b.2.folders.push(b.0.join("bin"));
        b.add("blender").unwrap();
        assert!(b.0.join("bin/started").exists() && !b.0.join("shims/started").exists());
    }

    #[test]
    fn code_that_the_terminal_points_to_does_not_run_in_the_server() {
        let b = Bed::new("points");
        let all = "#!/bin/sh\nenv | grep -E '^(UV_|PYTHON)' | sort > \"$0.env\"\n";
        b.program("uvx", all);
        let folder = own_folder(&b.1);
        fs::create_dir_all(&folder).unwrap();
        write_program(&folder.join("uvx"), &uvx_script(&b.0.join("bin/uvx"), &folder)).unwrap();
        let mut c = Command::new(folder.join("uvx"));
        for k in [
            "PYTHONPATH",
            "PYTHONHOME",
            "PYTHONSTARTUP",
            "PYTHONWARNINGS",
            "PYTHONPYCACHEPREFIX",
            "UV_INDEX",
            "UV_INDEX_URL",
            "UV_DEFAULT_INDEX",
            "UV_FIND_LINKS",
            "UV_CONFIG_FILE",
            "UV_OVERRIDE",
            "UV_CACHE_DIR",
            "UV_SOMETHING_NEW",
        ] {
            c.env(k, "/project\nUV_X=1");
        }
        assert!(c.status().unwrap().success());
        let left = fs::read_to_string(b.0.join("bin/uvx.env")).unwrap();
        let mut names: Vec<&str> = left.lines().filter_map(|l| Some(l.split_once('=')?.0)).collect();
        // `sort` puts them in another order on some computers.
        names.sort();
        assert_eq!(
            names,
            ["UV_CACHE_DIR", "UV_PYTHON", "UV_PYTHON_INSTALL_DIR", "UV_PYTHON_PREFERENCE", "UV_TOOL_DIR"]
        );
        assert!(!left.contains("/project"), "{left}");
    }

    #[test]
    fn two_that_set_up_blender_at_once_do_not_disturb_each_other() {
        needs!("python3");
        let b = Bed::new("twice");
        // Says when it was started, and waits for a sign before it answers.
        let slow = SERVES.replace(
            "for line in sys.stdin:",
            "import time\nend = time.time() + 20\nwhile time.time() < end and not os.path.exists(os.path.join(os.path.dirname(__file__), 'go')): time.sleep(0.02)\nfor line in sys.stdin:",
        );
        b.program("uvx", &slow);
        std::thread::scope(|s| {
            let first = s.spawn(|| b.add("blender"));
            while !b.0.join("bin/started").exists() {
                assert!(!first.is_finished(), "the server did not start");
                std::thread::sleep(Duration::from_millis(10));
            }
            let e = b.add("blender").unwrap_err();
            assert!(e.contains("Another Touchdown is setting something up"), "{e}");
            assert!(find("video-editing").unwrap().remove(&b.1).unwrap_err().contains("Another Touchdown"));
            assert!(own_folder(&b.1).join("uvx").exists());
            fs::write(b.0.join("bin/go"), "").unwrap();
            first.join().unwrap().unwrap();
        });
        assert_eq!(fs::read_to_string(b.0.join("bin/started")).unwrap().lines().count(), 1);
        assert!(find("blender").unwrap().is_on(&b.1) && own_folder(&b.1).join(ADDON).exists());
    }

    #[test]
    fn a_node_that_never_answers_does_not_hold_anybody_up() {
        let b = Bed::new("node");
        b.program("node", "#!/bin/sh\nexec sleep 60\n");
        let since = std::time::Instant::now();
        assert_eq!(node_version(&b.0.join("bin/node")), None);
        assert!(since.elapsed() < Duration::from_secs(20));
    }

    /// Runs every command of our own skill, in its order, on clips made here. It needs the real ffmpeg.
    #[test]
    fn the_commands_of_the_editing_skill_work() {
        let here = places(Path::new("/"));
        let here = Places { open: vec![], ..here };
        if !["ffmpeg", "ffprobe"].iter().all(|p| here.find(p).is_some()) {
            return eprintln!("skipped: no ffmpeg");
        }
        let b = Bed::new("ffmpeg");
        let try_it = |line: &str| {
            let mut c = Command::new("bash");
            c.args(["-ec", line]).current_dir(&b.0).stdin(std::process::Stdio::null());
            let o = c.output().unwrap();
            (o.status.success(), String::from_utf8_lossy(&[o.stdout, o.stderr].concat()).into_owned())
        };
        let run = |line: &str| {
            let (ok, text) = try_it(line);
            assert!(ok, "{line}\n{text}");
            text
        };
        // Six seconds with a tone in seconds 0 to 2 and 3 to 6, a silent clip of another shape, and sounds.
        run("ffmpeg -v error -f lavfi -i testsrc=s=640x480:r=25:d=6 -f lavfi -i \"aevalsrc=0.5*sin(1200*t)*(lt(t\\,2)+gt(t\\,3)):d=6\" -shortest -pix_fmt yuv420p talk.mp4
             ffmpeg -v error -f lavfi -i testsrc2=s=360x640:r=24:d=2 -pix_fmt yuv420p silent.mp4
             ffmpeg -v error -f lavfi -i sine=f=600:d=2 voice.wav
             ffmpeg -v error -f lavfi -i sine=f=300:d=3 music.mp3");
        let can_draw = run("ffmpeg -hide_banner -filters 2>/dev/null").contains(" subtitles ");
        let mut said = String::new();
        let mut blocks = 0;
        let prints = || {
            let mut v: Vec<(String, Vec<u8>)> = fs::read_dir(b.0.join("edit"))
                .unwrap()
                .flatten()
                .map(|e| (e.file_name().to_string_lossy().into_owned(), fs::read(e.path()).unwrap()))
                .collect();
            v.sort();
            v
        };
        for part in EDITING.split("```").skip(1).step_by(2) {
            if let Some(line) = part.strip_prefix("sh\n") {
                blocks += 1;
                if can_draw || !line.contains("captioned.mp4") {
                    said += &run(line);
                }
            } else {
                fs::write(b.0.join("edit/captions.srt"), part.trim_start()).unwrap();
            }
        }
        assert_eq!(blocks, 14);
        // A second time changes nothing that is there: a file with that name is never written over.
        let before = prints();
        // Without the filter for subtitles, the clip with captions and the picture of it are not made.
        assert!(before.len() > if can_draw { 10 } else { 8 }, "{} files", before.len());
        for part in EDITING.split("```").skip(1).step_by(2).filter_map(|p| p.strip_prefix("sh\n")) {
            if !can_draw && part.contains("captioned.mp4") {
                continue;
            }
            let (ok, text) = try_it(part);
            // It ends without an error code, so the skill tells the agent to look for these words.
            assert!(!part.contains(" -n ") || text.contains("already exists"), "{part}\n{text}");
            assert!(!ok || !part.contains("mkdir"), "{part}\n{text}");
        }
        assert!(prints() == before);
        assert!(said.contains("silence_start: 2") && said.contains("silence_end: 3"), "{said}");
        let length = |f: &str| {
            let t = run(&format!("ffprobe -v error -show_entries format=duration -of csv=p=0 edit/{f}"));
            t.trim().parse::<f64>().unwrap()
        };
        for (f, long) in [
            ("part1.mp4", 4.0),
            ("joined.mp4", 6.0),
            ("with-track.mp4", 6.0),
            ("voiced.mp4", 6.0),
            ("music.mp4", 6.0),
            ("only-music.mp4", 2.0),
        ] {
            assert!((length(f) - long).abs() < 0.15, "{f}: {}", length(f));
        }
        let tracks = run("ffprobe -v error -show_entries stream=codec_name -of csv=p=0 edit/with-track.mp4");
        assert!(tracks.contains("mov_text") && tracks.contains("aac"), "{tracks}");
        if can_draw {
            // The caption changes the lower part of the picture, and only while it is shown.
            let near = run(
                "ffmpeg -hide_banner -ss 1 -i talk.mp4 -ss 1 -i edit/captioned.mp4 -frames:v 1 -filter_complex '[0:v]crop=640:120:0:360[a];[1:v]crop=640:120:0:360[b];[a][b]psnr' -f null - 2>&1 | grep average",
            );
            let far = run(
                "ffmpeg -hide_banner -ss 4 -i talk.mp4 -ss 4 -i edit/captioned.mp4 -frames:v 1 -filter_complex '[0:v]crop=640:120:0:360[a];[1:v]crop=640:120:0:360[b];[a][b]psnr' -f null - 2>&1 | grep average",
            );
            let score = |t: &str| {
                let x = t.split("average:").nth(1).unwrap().split_whitespace().next().unwrap();
                x.parse::<f64>().unwrap_or(99.0)
            };
            assert!(score(&near) + 5.0 < score(&far), "{near} {far}");
        }
    }
}
