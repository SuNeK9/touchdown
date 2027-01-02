//! A check that could not even start, because its tool wanted to download packages and the sandbox has no
//! internet. That says nothing about the code. It counts only if the tool itself says so at the very end of the
//! output, and nothing was built or tested before.

use regex::Regex;
use std::sync::OnceLock;

/// Set for commands without internet. Trying again helps nobody there: npm takes more than a minute until it
/// gives up, and Cargo eleven seconds. Pip is not here: without its warnings it does not say what is wrong.
pub(crate) const NO_RETRY: [(&str, &str); 3] =
    [("CARGO_NET_RETRY", "0"), ("npm_config_fetch_retries", "0"), ("UV_HTTP_RETRIES", "0")];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tool {
    Cargo,
    Npm,
    Uv,
    Pip,
    Yarn,
    Bun,
    Pnpm,
    Go,
    Shards,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unfetched {
    tool: Tool,
    /// The first package that it asked for. Another one can have the wrong name.
    package: Option<String>,
    /// Other parts of the check ran before it, and all of them ended well.
    pub(crate) after: bool,
}

impl Unfetched {
    /// What was not tested, and why.
    pub(crate) fn untested(&self) -> String {
        let what = match self.after {
            true => "The first part passes, but the rest of the check did not run.",
            false => "No tests ran.",
        };
        format!("{what} {}", self.why())
    }

    /// What happened, in one sentence.
    pub(crate) fn why(&self) -> String {
        let tool = match self.tool {
            Tool::Cargo => "Cargo",
            Tool::Npm => "npm",
            Tool::Uv => "uv",
            Tool::Pip => "pip",
            Tool::Yarn => "Yarn",
            Tool::Bun => "Bun",
            Tool::Pnpm => "pnpm",
            Tool::Go => "Go",
            Tool::Shards => "shards",
        };
        let what = self.package.as_ref().map_or("packages".into(), |p| format!("packages such as `{p}`"));
        format!("{tool} could not get {what}, because the sandbox has no internet.")
    }

    /// What the user can do.
    pub(crate) fn advice(&self) -> &'static str {
        match self.tool {
            Tool::Cargo => "Run `cargo fetch` once yourself, then try again.",
            Tool::Npm => "Install it once yourself with npm, then try again.",
            Tool::Uv => "Get it once yourself, for example with `uv sync`, then try again.",
            Tool::Pip => "Install it once yourself with pip, then try again.",
            Tool::Yarn => "Run `yarn install` once yourself, then try again.",
            Tool::Bun => "Run `bun install` once yourself, then try again.",
            Tool::Pnpm => "Run `pnpm install` once yourself, then try again.",
            Tool::Go => "Run `go mod download` once yourself, then try again.",
            Tool::Shards => "Run `shards install` once yourself, then try again.",
        }
    }

    /// Whether this file says which packages the tool wants, or where from.
    pub(crate) fn asks(&self, path: &str) -> bool {
        let name = path.rsplit('/').next().unwrap_or(path);
        match self.tool {
            Tool::Cargo => {
                matches!(name, "Cargo.toml" | "Cargo.lock")
                    || [".cargo/config.toml", ".cargo/config"].iter().any(|f| path.ends_with(f))
            }
            Tool::Npm => {
                matches!(name, "package.json" | "package-lock.json" | "npm-shrinkwrap.json" | ".npmrc")
            }
            Tool::Yarn => {
                matches!(name, "package.json" | "yarn.lock" | ".yarnrc" | ".yarnrc.yml" | ".npmrc")
            }
            Tool::Bun => {
                matches!(name, "package.json" | "bun.lock" | "bun.lockb" | "bunfig.toml" | ".npmrc")
            }
            Tool::Pnpm => {
                matches!(name, "package.json" | "pnpm-lock.yaml" | "pnpm-workspace.yaml" | ".npmrc")
            }
            Tool::Go => matches!(name, "go.mod" | "go.sum" | "go.work" | "go.work.sum"),
            Tool::Shards => matches!(name, "shard.yml" | "shard.lock" | "shard.override.yml"),
            Tool::Uv | Tool::Pip => {
                matches!(name, "pyproject.toml" | "uv.lock" | "uv.toml" | "setup.py" | "setup.cfg")
                    || name.contains("requirements") && (name.ends_with(".txt") || name.ends_with(".in"))
            }
        }
    }

    /// The file that people write the names in.
    pub(crate) fn list(&self) -> &'static str {
        match self.tool {
            Tool::Cargo => "Cargo.toml",
            Tool::Npm | Tool::Yarn | Tool::Bun | Tool::Pnpm => "package.json",
            Tool::Go => "go.mod",
            Tool::Shards => "shard.yml",
            Tool::Uv => "pyproject.toml",
            Tool::Pip => "the list of packages",
        }
    }
}

fn fits(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("built-in pattern"))
}

/// Reads the output of a check that ended with this code.
pub(crate) fn read(code: Option<i32>, text: &str) -> Option<Unfetched> {
    static BEGAN: OnceLock<Regex> = OnceLock::new();
    let began = concat!(
        r"(?m)^\s*(Compiling|Checking|Finished|Running|Doc-tests) |^running \d+ tests?$",
        // Go, for packages that it did test.
        r"|^ok\s+\S+\s+(?:\(cached\)|[\d.]+s)|^=== RUN ",
    );
    let found = last_word(code, text)?;
    let ran = super::read(false, text).passed.is_some_and(|n| n > 0);
    (!ran && !fits(&BEGAN, began).is_match(text)).then_some(found)
}

/// The same check with `mark` between its parts, if this output leaves open which part ended with that message.
/// Only for plain parts joined with `&&`. There, a part starts only if all before it ended well, so the mark
/// proves that they did, and what follows it comes from the next part alone.
pub(crate) fn with_marks(line: &str, mark: &str, code: Option<i32>, text: &str) -> Option<String> {
    let parts: Vec<&str> = line.split("&&").map(str::trim).collect();
    let plain = |p: &&str| !p.is_empty() && !p.contains(|c: char| ";&|<>$`#()\\\n\r'\"".contains(c));
    if parts.len() < 2 || !parts.iter().all(plain) {
        return None;
    }
    last_word(code, text)?;
    Some(parts.join(&format!(" && echo {mark} && ")))
}

/// Reads the output of the check with marks.
pub(crate) fn read_after(mark: &str, code: Option<i32>, text: &str) -> Option<Unfetched> {
    // The words of the parts before still count: a failure that they name is one.
    last_word(code, text)?;
    let lines: Vec<&str> = text.lines().collect();
    let at = lines.iter().rposition(|l| l.trim_end() == mark)?;
    read(code, &lines[at + 1..].join("\n")).map(|u| Unfetched { after: true, ..u })
}

/// Whether the last thing in the output is such a message, and nothing in it speaks of a failure.
fn last_word(code: Option<i32>, text: &str) -> Option<Unfetched> {
    let mut lines: Vec<&str> = text.lines().map(str::trim_end).filter(|l| !l.is_empty()).collect();
    // Make adds a line, and an exit code of its own.
    static MAKE: OnceLock<Regex> = OnceLock::new();
    let make =
        fits(&MAKE, r"^g?make(?:\[\d+\])?: (?:\*\*\* \[.*\] Error (\d+)|(?:Leaving|Entering) directory .*)$");
    let mut code = code?;
    while let Some(c) = lines.last().and_then(|l| make.captures(l)) {
        // The innermost one has the code of the tool.
        if let Some(n) = c.get(1).and_then(|n| n.as_str().parse().ok()).filter(|_| code != 0) {
            code = n;
        }
        lines.pop();
    }
    let (found, before) = match code {
        101 => (cargo(&lines)?, None),
        1 => match npm(&lines).or_else(|| pip(&lines)) {
            Some(u) => (u, None),
            None => {
                let (u, start) = [yarn, berry, bun, pnpm, go, shards].iter().find_map(|tool| tool(&lines))?;
                (u, Some(lines[..start].join("\n")))
            }
        },
        2 => (uv(&lines)?, None),
        _ => return None,
    };
    // Some tools say that something failed in the message itself.
    let text = before.as_deref().unwrap_or(text);
    let c = super::read(false, text);
    let quiet = c.failed.is_empty() && c.broken.unwrap_or(0) == 0 && !crate::referee::says_fail(text);
    quiet.then_some(found)
}

fn here(line: &str) -> bool {
    ["127.0.0.1", "localhost", "[::1]"].iter().any(|h| line.contains(h))
}

/// `error: failed to get ...`, then the causes, down to the one that counts.
fn cargo(lines: &[&str]) -> Option<Unfetched> {
    static OPENS: OnceLock<Regex> = OnceLock::new();
    static NET: OnceLock<Regex> = OnceLock::new();
    let opens = concat!(
        r"^error: (?:failed to get `([^`]+)` as a dependency of",
        r"|failed to download from `[^`]*?(?:/crates/([^/`]+)/[^/`]+/download)?`$|failed to download `([^` ]+)[^`]*`$",
        r"|no matching package named `([^`]+)` found$",
        r"|failed to select a version for the requirement `([\w-]+))",
    );
    let net = concat!(
        r"^  \[\d+\] .*(?:[Cc]ould not|Couldn't) (?:resolve (?:host|proxy)|connect to server)",
        r"|^  failed to resolve address for |^  attempting to make an HTTP request, but --offline was specified$",
        r"|can't check for updates in offline mode \(--offline\)$",
        r"|\boffline mode \(.*\bcan sometimes cause surprising resolution failures",
        // Git says it itself, before Cargo does.
        r"|^(?:fatal: unable to access '.*': |ssh: )Could not resolve host",
    );
    let start = lines.iter().rposition(|l| l.starts_with("error"))?;
    let name = fits(&OPENS, opens).captures(lines[start])?;
    let more = [
        "  ",
        "Caused by:",
        "note: ",
        "help: ",
        "location searched: ",
        "required by package ",
        "candidate versions found ",
        "As a reminder, you're using offline mode",
    ];
    let own = |l: &&str| more.iter().any(|m| l.starts_with(m));
    if !lines[start + 1..].iter().all(own) {
        return None;
    }
    let git = lines[..start].iter().rev().take_while(|l| l.starts_with("fatal: ") || l.starts_with("ssh: "));
    let net = fits(&NET, net);
    lines[start..].iter().chain(git).any(|l| net.is_match(l) && !here(l)).then(|| Unfetched {
        tool: Tool::Cargo,
        package: name.iter().skip(1).flatten().next().map(|m| m.as_str().into()),
        after: false,
    })
}

/// Npm and npx: every line from the code on is npm's.
fn npm(lines: &[&str]) -> Option<Unfetched> {
    static WHAT: OnceLock<Regex> = OnceLock::new();
    let own = |l: &str| l.starts_with("npm error") || l.starts_with("npm ERR!");
    let start = lines.iter().rposition(|l| !own(l)).map_or(0, |i| i + 1);
    let all = &lines[start..];
    let code = |l: &&str| ["code ENOTFOUND", "code EAI_AGAIN"].iter().any(|c| l.ends_with(c));
    let what = r"^npm \S+ (?:network )?request to https?://[^/\s]+/(?:\S*/)?((?:@[\w.-]+(?:/|%2[fF]))?[\w.-]+) failed, reason: ";
    let what = all.iter().find_map(|l| fits(&WHAT, what).captures(l).filter(|_| !here(l)))?;
    all.iter().any(code).then(|| Unfetched {
        tool: Tool::Npm,
        package: Some(what[1].replace("%2f", "/").replace("%2F", "/")),
        after: false,
    })
}

/// `error: Failed to fetch: https://...`, then the causes.
fn uv(lines: &[&str]) -> Option<Unfetched> {
    static WHAT: OnceLock<Regex> = OnceLock::new();
    let start = lines.iter().rposition(|l| !l.starts_with("  "))?;
    let all = &lines[start..];
    let what = r"^(?:error|  cause): Failed to fetch: `?https?://[^\s`]*?(?:/simple/([\w.-]+)/?)?`?$";
    let what = all.iter().find_map(|l| fits(&WHAT, what).captures(l).filter(|_| !here(l)))?;
    let dns = |l: &&str| *l == "  cause: dns error";
    (all[0].starts_with("error: ") && all.iter().any(dns)).then(|| Unfetched {
        tool: Tool::Uv,
        package: what.get(1).map(|m| m.as_str().into()),
        after: false,
    })
}

/// Its last lines are the same for a wrong name. Only the warnings before them tell that nobody was reached.
fn pip(lines: &[&str]) -> Option<Unfetched> {
    static WHAT: OnceLock<Regex> = OnceLock::new();
    static NET: OnceLock<Regex> = OnceLock::new();
    let (last, rest) = lines.split_last()?;
    let what = fits(&WHAT, r"^ERROR: No matching distribution found for ([\w.-]+)").captures(last)?;
    let (none, rest) = rest.split_last()?;
    let net = concat!(
        r"^WARNING: Retrying \(Retry\(total=0, .* after connection broken by .*",
        r"(?:nodename nor servname|[Nn]ame or service not known|[Tt]emporary failure in name resolution)",
    );
    (none.ends_with("(from versions: none)") && fits(&NET, net).is_match(rest.last()?)).then(|| Unfetched {
        tool: Tool::Pip,
        package: Some(what[1].into()),
        after: false,
    })
}

/// What a tool below could not get, and the line where its message starts. Nothing before it may be an error of
/// the same tool: `other` has the words for that.
fn message(
    tool: Tool,
    package: Option<&str>,
    lines: &[&str],
    start: usize,
    other: &Regex,
) -> Option<(Unfetched, usize)> {
    let alone = !lines[..start].iter().any(|l| other.is_match(l));
    alone.then(|| (Unfetched { tool, package: package.map(Into::into), after: false }, start))
}

/// Yarn 1, seen with 1.22.22. It does not say which package it wanted.
fn yarn(lines: &[&str]) -> Option<(Unfetched, usize)> {
    static ERROR: OnceLock<Regex> = OnceLock::new();
    static OTHER: OnceLock<Regex> = OnceLock::new();
    let visit = |l: &str, run: bool| {
        l.strip_prefix("info Visit ")
            .and_then(|l| l.strip_suffix(" for documentation about this command."))
            .and_then(|l| l.split_once("/docs/cli/"))
            .is_some_and(|(_, command)| (command == "run") == run)
    };
    let mut end = lines.len();
    // `yarn test` adds these two, whatever went wrong in the script.
    while end > 2 && visit(lines[end - 1], true) && lines[end - 2] == "error Command failed with exit code 1."
    {
        end -= 2;
    }
    let (last, rest) = lines[..end].split_last()?;
    let at = rest.iter().rposition(|l| !l.starts_with("    at "))?;
    let error = r"^error Error: getaddrinfo (?:ENOTFOUND|EAI_AGAIN) \S+$";
    if !visit(last, false) || !fits(&ERROR, error).is_match(lines[at]) || here(lines[at]) {
        return None;
    }
    let again = "info There appears to be trouble with your network connection. Retrying...";
    let start = lines[..at].iter().rposition(|l| *l != again)? + 1;
    (start < at).then(|| message(Tool::Yarn, None, lines, start, fits(&OTHER, "^error ")))?
}

/// Yarn 2 and later. The whole message is known from 3.2.2, its start from 4.12.0, and the source of 4.19.0
/// (StreamReport.ts, Report.ts) still writes the same. It names no package either.
fn berry(lines: &[&str]) -> Option<(Unfetched, usize)> {
    static OWN: OnceLock<Regex> = OnceLock::new();
    static NET: OnceLock<Regex> = OnceLock::new();
    static OTHER: OnceLock<Regex> = OnceLock::new();
    let own = concat!(
        r"^➤ YN0000: (?:┌ |└ Completed|· Yarn |Failed with errors)|^    at ",
        // Notes about peers, old packages, and what is not in the cache or new in the lockfile.
        r"|^➤ YN00(?:02|13|60|61|85|86): ",
    );
    let net = r"^➤ YN0001: │ RequestError: getaddrinfo (?:ENOTFOUND|EAI_AGAIN) \S+$";
    let (own, net) = (fits(&OWN, own), fits(&NET, net));
    let far = |l: &&str| net.is_match(l) && !here(l);
    if !lines.last()?.starts_with("➤ YN0000: Failed with errors") {
        return None;
    }
    let start = lines.iter().rposition(|l| !own.is_match(l) && !far(l)).map_or(0, |i| i + 1);
    let found = lines[start..].iter().any(far);
    found.then(|| message(Tool::Yarn, None, lines, start, fits(&OTHER, "^➤ ")))?
}

/// Bun, bunx and `bun run`, seen with 1.4.2.
fn bun(lines: &[&str]) -> Option<(Unfetched, usize)> {
    static NET: OnceLock<Regex> = OnceLock::new();
    static THEN: OnceLock<Regex> = OnceLock::new();
    static SCRIPT: OnceLock<Regex> = OnceLock::new();
    static OTHER: OnceLock<Regex> = OnceLock::new();
    let net = r"^error: DNSResolveFailed downloading (?:package manifest|tarball) (@?[^\s@]+)(?:@\S+)?$";
    let then = fits(&THEN, r"^error: (@?[^\s@]+)@\S+ failed to resolve$");
    let script = fits(&SCRIPT, r#"^error: script "[^"]*" exited with code 1$"#);
    let net = fits(&NET, net);
    let end = lines.iter().rposition(|l| !script.is_match(l))? + 1;
    let own = |l: &&str| net.is_match(l) || then.is_match(l);
    let start = lines[..end].iter().rposition(|l| !own(l)).map_or(0, |i| i + 1);
    let all = &lines[start..end];
    let names: Vec<&str> =
        all.iter().filter_map(|l| net.captures(l)).map(|c| c.get(1).map_or("", |m| m.as_str())).collect();
    // A package that failed for a reason of its own is another matter.
    let known = all.iter().filter_map(|l| then.captures(l)).all(|c| names.contains(&&c[1]));
    known.then(|| message(Tool::Bun, Some(names.first()?), lines, start, fits(&OTHER, "^error: ")))?
}

/// Pnpm 10: seen in full from 10.24.0, and in the source of 10.29.2 (reportError.ts, npm-resolver/src/fetch.ts).
/// The words of pnpm 11 are not known here, and pnpm 12 has others.
fn pnpm(lines: &[&str]) -> Option<(Unfetched, usize)> {
    static WHAT: OnceLock<Regex> = OnceLock::new();
    static MORE: OnceLock<Regex> = OnceLock::new();
    static OTHER: OnceLock<Regex> = OnceLock::new();
    let what = concat!(
        r"^\s*ERR_PNPM_META_FETCH_FAIL\s+GET https?://[^/\s]+/(?:\S*/)?((?:@[\w.-]+(?:/|%2[fF]))?[\w.-]+): ",
        r"request to \S+ failed, reason: getaddrinfo (?:ENOTFOUND|EAI_AGAIN) \S+$",
    );
    let more = concat!(
        r"^This error happened while installing (?:a direct dependency|the dependencies) of |^ at \S+$",
        // Of a script, whatever went wrong in it.
        r"|^\s*ELIFECYCLE\s+(?:Test failed\. See above for more details\.|Command failed with exit code 1\.)$",
        // It wanted the version of itself that package.json names.
        r"|^\s*ERROR\s+Command failed with exit code 1: pnpm add pnpm@|^For help, run: pnpm help",
    );
    let (what, more) = (fits(&WHAT, what), fits(&MORE, more));
    let start = lines.iter().rposition(|l| !more.is_match(l))?;
    let name = what.captures(lines[start]).filter(|_| !here(lines[start]))?;
    let name = name[1].replace("%2f", "/").replace("%2F", "/");
    message(Tool::Pnpm, Some(&name), lines, start, fits(&OTHER, r"^\s*(?:ERR_PNPM_|ELIFECYCLE\s|ERROR\s)"))
}

/// Go, from the source of 1.27.5 (test.go, mvs/errors.go, modfetch/proxy.go, toolchain/select.go) and from
/// output of `go test` that people posted in 2026. A wrong import also ends with `[setup failed]`, so every line
/// has to be one of these.
fn go(lines: &[&str]) -> Option<(Unfetched, usize)> {
    static GET: OnceLock<Regex> = OnceLock::new();
    static NEEDS: OnceLock<Regex> = OnceLock::new();
    static SETUP: OnceLock<Regex> = OnceLock::new();
    static ALSO: OnceLock<Regex> = OnceLock::new();
    static OTHER: OnceLock<Regex> = OnceLock::new();
    let get = concat!(
        r#"^(?:.+\.go:\d+:\d+: |go: (?:download go\S+: )?|\t)([^\s@]+)@v[^\s:]+: Get "https?://[^"]+": "#,
        r"dial tcp: lookup ([^\s:]+)(?: on \S+)?: \S",
    );
    let get = fits(&GET, get);
    let needs = fits(&NEEDS, r"^(?:.+\.go:\d+:\d+: |go: |\t)[^\s@]+@v\S+ requires$");
    let setup = fits(&SETUP, r"^FAIL\t(\S+) \[setup failed\]$");
    let also = fits(&ALSO, r"^go: downloading \S+ \S+$|^\?\s+\S+\s+\[no test files\]$|^FAIL$|^# \S+$");
    fn far<'a>(get: &Regex, l: &'a str) -> Option<regex::Captures<'a>> {
        get.captures(l).filter(|c| &c[2] != "localhost")
    }
    let own = |l: &&str| far(get, l).is_some() || [needs, setup, also].iter().any(|r| r.is_match(l));
    let start = lines.iter().rposition(|l| !own(l)).map_or(0, |i| i + 1);
    let all = &lines[start..];
    let first = all.iter().find_map(|l| far(get, l))?;
    // Each of its messages has to go on until it names the network.
    let ends = |i: usize| all.get(i + 1).is_some_and(|l| l.starts_with('\t') && own(l));
    let starts = |i: usize| all.get(i + 1).is_some_and(|l| l.contains(".go:") && own(l));
    let whole = all.iter().enumerate().all(|(i, l)| match l {
        l if needs.is_match(l) => ends(i),
        l if l.starts_with("# ") => starts(i),
        l => setup.captures(l).is_none_or(|c| all.contains(&format!("# {}", &c[1]).as_str())),
    });
    let other = r"^(?:# |go: |package |FAIL\b|--- FAIL|panic: )|\.go:\d+";
    whole.then(|| message(Tool::Go, first.get(1).map(|m| m.as_str()), lines, start, fits(&OTHER, other)))?
}

/// The package tool of Crystal, seen with 0.20.0. The name is that of the repository.
fn shards(lines: &[&str]) -> Option<(Unfetched, usize)> {
    static CLONE: OnceLock<Regex> = OnceLock::new();
    static NET: OnceLock<Regex> = OnceLock::new();
    static OTHER: OnceLock<Regex> = OnceLock::new();
    let clone = r"^E: Failed to clone (https?://\S*?([^\s/]+?)(?:\.git)?/?): Failed git clone ";
    let net = r"^fatal: unable to access '.*': Could not resolve host: \S+$";
    let (last, rest) = lines.split_last()?;
    let what = fits(&CLONE, clone).captures(rest.last()?)?;
    let far = fits(&NET, net).is_match(last) && !here(&what[1]);
    let start = rest.len() - 1;
    far.then(|| message(Tool::Shards, Some(&what[2]), lines, start, fits(&OTHER, "^E: ")))?
}

#[cfg(test)]
mod tests {
    use super::*;

    // All of these are what the tools printed on a Mac in the sandbox, in 2026.
    const INDEX: &str = "    Updating crates.io index\nerror: failed to get `serde` as a dependency of package `w v0.1.0 (/w)`\n\nCaused by:\n  failed to load source for dependency `serde`\n\nCaused by:\n  unable to update registry `crates-io`\n\nCaused by:\n  download of config.json failed\n\nCaused by:\n  [6] Could not resolve hostname (Could not resolve host: index.crates.io)\n";
    const CRATE: &str = " Downloading crates ...\nerror: failed to download from `https://static.crates.io/crates/adler2/2.0.1/download`\n\nCaused by:\n  [6] Could not resolve hostname (Could not resolve host: static.crates.io)\n";
    const GIT: &str = "    Updating git repository `https://github.com/serde-rs/serde`\nerror: failed to get `serde` as a dependency of package `w v0.1.0 (/w)`\n\nCaused by:\n  failed to load source for dependency `serde`\n\nCaused by:\n  unable to update https://github.com/serde-rs/serde\n\nCaused by:\n  failed to clone into: /h/git/db/serde-1b10f8d7b61b7b51\n\nCaused by:\n  network failure seems to have happened\n  if a proxy or similar is necessary `net.git-fetch-with-cli` may help here\n  https://doc.rust-lang.org/cargo/reference/config.html#netgit-fetch-with-cli\n\nCaused by:\n  failed to resolve address for github.com: nodename nor servname provided, or not known; class=Net (12)\n";
    const GIT_ITSELF: &str = "    Updating git repository `https://github.com/serde-rs/serde`\nfatal: unable to access 'https://github.com/serde-rs/serde/': Could not resolve host: github.com\nerror: failed to get `serde` as a dependency of package `w v0.1.0 (/w)`\n\nCaused by:\n  failed to load source for dependency `serde`\n\nCaused by:\n  `git fetch` failed for https://github.com/serde-rs/serde\n\n  help: re-try with `net.git-fetch-with-cli = false` to see if it resolves the problem\n";
    const OFFLINE: &str = "error: no matching package named `serde` found\nlocation searched: crates.io index\nrequired by package `w v0.1.0 (/w)`\nnote: offline mode (via `--offline`) can sometimes cause surprising resolution failures\nhelp: if this error is too confusing you may wish to retry without `--offline`\n";
    const OFFLINE_CRATE: &str = "error: failed to download `adler2 v2.0.1`\n\nCaused by:\n  attempting to make an HTTP request, but --offline was specified\n";
    const NPM: &str = "\n> a@1.0.0 test\n> npx vitest run\n\nnpm error code ENOTFOUND\nnpm error syscall getaddrinfo\nnpm error errno ENOTFOUND\nnpm error network request to https://registry.npmjs.org/vitest failed, reason: getaddrinfo ENOTFOUND registry.npmjs.org\nnpm error network This is a problem related to network connectivity.\nnpm error network\nnpm error A complete log of this run can be found in: /h/_logs/0.log\n";
    const UV: &str = "Using CPython 3.14.8\nCreating virtual environment at: .venv\nerror: Failed to fetch: https://pypi.org/simple/six/\n  cause: error sending request for url (https://pypi.org/simple/six/)\n  cause: client error (Connect)\n  cause: dns error\n  cause: failed to lookup address information: nodename nor servname provided, or not known\n";
    const UV_AGAIN: &str = "error: Request failed after 3 retries in 6.1s\n  cause: Failed to fetch: https://pypi.org/simple/six/\n  cause: error sending request for url (https://pypi.org/simple/six/)\n  cause: client error (Connect)\n  cause: dns error\n  cause: failed to lookup address information: nodename nor servname provided, or not known\n";
    const PIP: &str = "WARNING: Retrying (Retry(total=1, connect=None, read=None, redirect=None, status=None)) after connection broken by 'NewConnectionError('<x>: Failed to establish a new connection: [Errno 8] nodename nor servname provided, or not known')': /simple/six/\nWARNING: Retrying (Retry(total=0, connect=None, read=None, redirect=None, status=None)) after connection broken by 'NewConnectionError('<x>: Failed to establish a new connection: [Errno 8] nodename nor servname provided, or not known')': /simple/six/\nERROR: Could not find a version that satisfies the requirement six (from versions: none)\nERROR: No matching distribution found for six\n";
    const YARN: &str = "yarn install v1.22.22\nwarning package.json: No license field\ninfo No lockfile found.\n[1/4] Resolving packages...\ninfo There appears to be trouble with your network connection. Retrying...\ninfo There appears to be trouble with your network connection. Retrying...\nerror Error: getaddrinfo ENOTFOUND registry.yarnpkg.com\n    at GetAddrInfoReqWrap.onlookupall [as oncomplete] (node:dns:122:26)\ninfo Visit https://yarnpkg.com/en/docs/cli/install for documentation about this command.\n";
    const YARN_RUN: &str = "error Command failed with exit code 1.\ninfo Visit https://yarnpkg.com/en/docs/cli/run for documentation about this command.\n";
    const BUN: &str = "bun install v1.4.2 (744846f84)\nResolving dependencies\nResolved, downloaded and extracted [12]\nerror: DNSResolveFailed downloading package manifest is-odd\n\nerror: DNSResolveFailed downloading package manifest left-pad\nerror: is-odd@3.0.1 failed to resolve\nerror: left-pad@1.3.0 failed to resolve\n";
    const BUN_LOCKED: &str = "bun install v1.4.2 (744846f84)\nerror: DNSResolveFailed downloading tarball left-pad@1.3.0\nerror: script \"test\" exited with code 1\n";
    // These are not from here: the comment at each function says where they are from.
    const BERRY: &str = "➤ YN0000: ┌ Resolution step\n➤ YN0001: │ RequestError: getaddrinfo ENOTFOUND registry.yarnpkg.com\n    at ClientRequest.<anonymous> (/w/.yarn/releases/yarn-3.2.2.cjs:195:14361)\n    at GetAddrInfoReqWrap.onlookup [as oncomplete] (node:dns:107:26)\n➤ YN0000: └ Completed in 7s 503ms\n➤ YN0000: Failed with errors in 7s 509ms\n";
    const PNPM: &str = " WARN  GET https://registry.npmjs.org/prisma error (ENOTFOUND). Will retry in 10 seconds. 2 retries left.\n\u{2009}ERR_PNPM_META_FETCH_FAIL\u{2009} GET https://registry.npmjs.org/prisma: request to https://registry.npmjs.org/prisma failed, reason: getaddrinfo ENOTFOUND registry.npmjs.org\n\nThis error happened while installing a direct dependency of /w\n";
    const PNPM_ITSELF: &str = " ERR_PNPM_META_FETCH_FAIL  GET https://registry.npmjs.org/pnpm: request to https://registry.npmjs.org/pnpm failed, reason: getaddrinfo ENOTFOUND registry.npmjs.org\n\nThis error happened while installing a direct dependency of /w/.tools/pnpm/10.24.0_tmp_44\n ERROR  Command failed with exit code 1: pnpm add pnpm@10.24.0 --loglevel=error\nFor help, run: pnpm help config\n";
    const GO: &str = "# example.com/k/ginhelpers\nginhelpers/ginhelpers.go:21:2: github.com/gin-gonic/gin@v1.12.0: Get \"https://proxy.golang.org/github.com/gin-gonic/gin/@v/v1.12.0.mod\": dial tcp: lookup proxy.golang.org: no such host\n# example.com/k/middleware\nginhelpers/ginhelpers.go:21:2: github.com/gin-gonic/gin@v1.12.0: Get \"https://proxy.golang.org/github.com/gin-gonic/gin/@v/v1.12.0.mod\": dial tcp: lookup proxy.golang.org: no such host\nFAIL\texample.com/k/ginhelpers [setup failed]\n?   \texample.com/k/docs\t[no test files]\nFAIL\texample.com/k/middleware [setup failed]\nFAIL\n";
    const GO_CHAIN: &str = "# example.com/k/log\nlog/log.go:20:2: golang.org/x/text@v0.45.0 requires\n\tgolang.org/x/mod@v0.43.0: Get \"https://proxy.golang.org/golang.org/x/mod/@v/v0.43.0.mod\": dial tcp: lookup proxy.golang.org on [::1]:53: read udp [::1]:1->[::1]:53: read: connection refused\nFAIL\texample.com/k/log [setup failed]\nFAIL\n";
    const GO_ITSELF: &str = "go: downloading go1.26.12 (linux/amd64)\ngo: download go1.26.12: golang.org/toolchain@v0.0.1-go1.26.12.linux-amd64: Get \"https://proxy.golang.org/golang.org/toolchain/@v/v0.0.1-go1.26.12.linux-amd64.zip\": dial tcp: lookup proxy.golang.org on 10.0.0.2:53: server misbehaving\n";

    const SHARDS: &str = "I: Resolving dependencies\nI: Fetching https://github.com/example/far.git\nE: Failed to clone https://github.com/example/far.git: Failed git clone -c core.askPass=true -c init.templateDir= --mirror --quiet -- https://github.com/example/far.git /h/.cache/shards/github.com/example/far.git.\nfatal: unable to access 'https://github.com/example/far.git/': Could not resolve host: github.com\n\n";

    #[test]
    fn yarn_bun_pnpm_and_go_say_it_too() {
        let yarn =
            |s: &str| (format!("yarn run v1.22.22\n$ yarn install && node t.js\n{YARN}{s}"), Tool::Yarn);
        for ((text, tool), package) in [
            ((YARN.to_string(), Tool::Yarn), None),
            (yarn(YARN_RUN), None),
            ((BERRY.into(), Tool::Yarn), None),
            ((BUN.into(), Tool::Bun), Some("is-odd")),
            ((BUN_LOCKED.into(), Tool::Bun), Some("left-pad")),
            ((BUN_LOCKED.replace("left-pad@", "@biomejs/biome@"), Tool::Bun), Some("@biomejs/biome")),
            ((PNPM.into(), Tool::Pnpm), Some("prisma")),
            ((PNPM.replace("org/prisma", "org/@types%2Fnode"), Tool::Pnpm), Some("@types/node")),
            (
                (
                    format!("{PNPM}\u{2009}ELIFECYCLE\u{2009} Test failed. See above for more details.\n"),
                    Tool::Pnpm,
                ),
                Some("prisma"),
            ),
            ((PNPM_ITSELF.into(), Tool::Pnpm), Some("pnpm")),
            ((GO.into(), Tool::Go), Some("github.com/gin-gonic/gin")),
            ((GO_CHAIN.into(), Tool::Go), Some("golang.org/x/mod")),
            ((GO_ITSELF.into(), Tool::Go), Some("golang.org/toolchain")),
            ((SHARDS.into(), Tool::Shards), Some("far")),
        ] {
            let want = Some(Unfetched { tool, package: package.map(Into::into), after: false });
            assert_eq!(read(Some(1), &text), want, "{text}");
            assert_eq!(read(Some(1), &format!("{text}assertion failed\n")), None, "{text}");
            assert_eq!(read(Some(2), &text), None, "{text}");
            let make = format!("{text}make: *** [test] Error 1\n");
            assert_eq!(read(Some(2), &make), want, "{make}");
            // Something ran before, or failed.
            for before in [
                "3 passed in 0.10s\n",
                "2 failed, 1 passed in 0.10s\n",
                "FAILED a.py::one\n",
                "ok  \texample.com/k/a\t0.012s\n",
                "ok  \texample.com/k/a\t(cached)\n",
                "--- FAIL: TestAdds (0.00s)\nFAIL\nFAIL\texample.com/k/a\t0.012s\n",
                "FAIL\texample.com/k/a [build failed]\n",
            ] {
                assert_eq!(read(Some(1), &format!("{before}{text}")), None, "{before}{text}");
            }
            let near = ["registry.yarnpkg.com", "registry.npmjs.org", "proxy.golang.org", "github.com"];
            let near = near.iter().fold(text.clone(), |t, h| t.replace(h, "localhost"));
            if tool != Tool::Bun {
                assert_eq!(read(Some(1), &near), None, "{near}");
            }
        }
    }

    #[test]
    fn an_error_of_these_tools_that_is_not_the_internet_is_a_failure() {
        let (yarn_head, _) = YARN.split_once("info There").unwrap();
        let import = "# example.com/k/b\nb/b.go:3:8: package example.com/k/nope is not in std (/go/src/example.com/k/nope)\nFAIL\texample.com/k/b [setup failed]\n";
        for text in [
            // A script that failed, also with such words of its own.
            format!("$ node t.js\nError: getaddrinfo ENOTFOUND registry.yarnpkg.com\n    at x (t.js:1:1)\nNode.js v22.20.0\n{YARN_RUN}"),
            format!("{YARN}$ node t.js\nAssertionError: 1 == 2\n{YARN_RUN}"),
            format!("{yarn_head}error Error: getaddrinfo ENOTFOUND registry.yarnpkg.com\n{YARN_RUN}"),
            YARN.replace("error Error: getaddrinfo ENOTFOUND registry.yarnpkg.com", "error Couldn't find package \"nope\" on the \"npm\" registry."),
            YARN.replace("info There appears to be trouble with your network connection. Retrying...\n", ""),
            format!("error Your lockfile needs to be updated, but yarn was run with `--frozen-lockfile`.\n{YARN}"),
            BERRY.replace("RequestError: getaddrinfo ENOTFOUND registry.yarnpkg.com", "Error: x"),
            BERRY.replace("➤ YN0000: └", "➤ YN0028: │ The lockfile would have been modified by this install\n➤ YN0000: └"),
            BERRY.replace("➤ YN0000: Failed with errors in 7s 509ms\n", ""),
            BUN.replace("DNSResolveFailed", "ConnectionRefused"),
            format!("{BUN}error: nope@1.0.0 failed to resolve\n"),
            format!("error: lockfile had changes, but lockfile is frozen\n{BUN}"),
            "error: script \"test\" exited with code 1\n".into(),
            format!("{BUN}a.test.ts:\n(fail) adds [0.1ms]\nerror: script \"test\" exited with code 1\n"),
            PNPM.replace("reason: getaddrinfo ENOTFOUND registry.npmjs.org", "reason: certificate has expired"),
            PNPM.replace("ERR_PNPM_META_FETCH_FAIL", "ERR_PNPM_FETCH_404"),
            format!("{PNPM}AssertionError: 1 == 2\n ELIFECYCLE  Test failed. See above for more details.\n"),
            format!(" ERR_PNPM_OUTDATED_LOCKFILE  Cannot install\n{PNPM}"),
            // One package has a wrong import, another one is missing.
            import.into(),
            format!("{import}{GO}"),
            GO.replacen("# example.com/k/middleware\n", "# example.com/k/middleware\nm/m.go:4:2: no required module provides package example.com/x; to add it:\n\tgo get example.com/x\n", 1),
            GO.replace("FAIL\n", "FAIL\texample.com/k/other [setup failed]\nFAIL\n"),
            GO.replace("FAIL\n", "ok  \texample.com/k/a\t0.012s\nFAIL\n"),
            GO.replace("FAIL\n", "FAIL\texample.com/k/a [build failed]\nFAIL\n"),
            GO.replace("dial tcp: lookup proxy.golang.org: no such host", "404 Not Found"),
            SHARDS.replace("Could not resolve host: github.com", "The requested URL returned error: 403"),
            "I: Fetching https://github.com/example/far.git\nE: Unable to satisfy the following requirements:\n\n- `far (~> 9.0)` required by `shard.yml`\nE: Failed to resolve dependencies\n".into(),
            format!("E: Failed no such path: /w/nowhere\n{SHARDS}"),
            GO_CHAIN.replace("requires\n\tgolang.org/x/mod@v0.43.0: Get", "requires\n\tgolang.org/x/mod@v0.43.0: parsing go.mod: Get"),
        ] {
            assert_eq!(read(Some(1), &text), None, "{text}");
        }
    }

    #[test]
    fn each_tool_says_what_it_could_not_get() {
        for (code, text, tool, package) in [
            (101, INDEX, Tool::Cargo, "serde"),
            (101, CRATE, Tool::Cargo, "adler2"),
            (101, GIT, Tool::Cargo, "serde"),
            (101, GIT_ITSELF, Tool::Cargo, "serde"),
            (101, OFFLINE, Tool::Cargo, "serde"),
            (101, OFFLINE_CRATE, Tool::Cargo, "adler2"),
            (1, NPM, Tool::Npm, "vitest"),
            (2, UV, Tool::Uv, "six"),
            (2, UV_AGAIN, Tool::Uv, "six"),
            (1, PIP, Tool::Pip, "six"),
        ] {
            let want = Some(Unfetched { tool, package: Some(package.into()), after: false });
            assert_eq!(read(Some(code), text), want, "{text}");
            // Its words at the wrong end, or with another code, are only words.
            assert_eq!(read(Some(code), &format!("{text}assertion failed\n")), None, "{text}");
            assert_eq!(read(Some(7), text), None, "{text}");
        }
        let make = format!("cargo test\n{INDEX}make[1]: *** [part] Error 101\nmake: *** [test] Error 2\n");
        assert!(read(Some(2), &make).is_some());
        assert_eq!(read(Some(2), &make.replace("Error 101", "Error 1")), None);
        let scoped = NPM.replace("org/vitest", "org/@vitest%2fui");
        assert_eq!(read(Some(1), &scoped).unwrap().package.as_deref(), Some("@vitest/ui"));
    }

    #[test]
    fn whatever_ran_before_may_be_the_reason() {
        for before in [
            "   Compiling app v0.1.0 (/app)\n",
            "    Finished `test` profile [unoptimized] target(s) in 0.91s\n",
            "\nrunning 1 test\n",
            "2 failed, 1 passed in 0.10s\n",
            "FAILED a.py::one\n",
            "3 passed in 0.10s\n",
        ] {
            for (code, text) in [(101, INDEX), (1, NPM), (2, UV), (1, PIP)] {
                assert_eq!(read(Some(code), &format!("{before}{text}")), None, "{before}{text}");
            }
        }
    }

    #[test]
    fn another_reason_than_the_internet_is_a_failure() {
        let path = "error: failed to load manifest for dependency `foo`\n\nCaused by:\n  failed to read `/w/nofoo/Cargo.toml`\n\nCaused by:\n  No such file or directory (os error 2)\n";
        // With internet, or from a registry on this computer, which can be reached.
        let wrong = "    Updating crates.io index\nerror: no matching package named `serde_jsonn` found\nlocation searched: crates.io index\nrequired by package `w v0.1.0 (/w)`\n";
        let near = "error: failed to get `serde` as a dependency of package `w v0.1.0 (/w)`\n\nCaused by:\n  [7] Could not connect to server (Failed to connect to 127.0.0.1 port 9 after 0 ms: Could not connect to server)\n";
        let script = "error: failed to run custom build command for `x v0.1.0 (/w)`\n\nCaused by:\n  process didn't exit successfully\n  --- stderr\n  [6] Could not resolve hostname (Could not resolve host: example.com)\n";
        for text in [path, wrong, near, script] {
            assert_eq!(read(Some(101), text), None, "{text}");
            let loud = format!("curl: (6) Could not resolve host: example.com\n{text}");
            assert_eq!(read(Some(101), &loud), None, "{loud}");
        }
        let far = near.replace("127.0.0.1", "10.1.2.3");
        assert!(read(Some(101), &far).is_some());
        let (_, end) = PIP.split_once("ERROR").unwrap();
        assert_eq!(read(Some(1), &format!("ERROR{end}")), None);
        assert_eq!(read(Some(1), &NPM.replace("ENOTFOUND", "E404")), None);
        assert_eq!(read(Some(2), &UV.replace("  cause: dns error\n", "")), None);
    }

    #[test]
    fn a_mark_proves_that_the_part_before_ended_well() {
        let marks = |line: &str, text: &str| with_marks(line, "MARK", Some(101), text);
        let text = format!("3 passed in 0.10s\n{INDEX}");
        assert_eq!(read(Some(101), &text), None);
        assert_eq!(
            marks("npm test && cargo test -q && x", &text).as_deref(),
            Some("npm test && echo MARK && cargo test -q && echo MARK && x")
        );
        // Not where a failure can get lost, or where the parts are not plain.
        for line in [
            "cargo test",
            "npm test; cargo test",
            "npm test || true && cargo test",
            "npm test | tee log && cargo test",
            "sh -c 'a && b' && cargo test",
            "npm test & cargo test",
            "(npm test) && cargo test",
            "npm test &&& cargo test",
            "npm test\nx && cargo test",
        ] {
            assert_eq!(marks(line, &text), None, "{line}");
        }
        assert_eq!(marks("a && b", "3 passed in 0.10s\n"), None, "another failure");
        assert_eq!(marks("a && b", &format!("1 failed in 0.10s\n{INDEX}")), None);

        let after = |text: &str| read_after("MARK", Some(101), text);
        let u = after(&format!("3 passed in 0.10s\nMARK\n{INDEX}")).unwrap();
        assert!(u.untested().starts_with("The first part passes, but the rest"), "{u:?}");
        for no in [
            // The first part has the last word, the second one began, or something failed.
            text.clone(),
            format!("MARK\n3 passed in 0.10s\n{INDEX}"),
            format!("MARK\n   Compiling app v0.1.0 (/app)\n{INDEX}"),
            format!("1 failed in 0.10s\nMARK\n{INDEX}"),
            format!("a MARK\n{INDEX}"),
        ] {
            assert_eq!(after(&no), None, "{no}");
        }
    }
}
