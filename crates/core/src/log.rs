//! Where the time and money of each request went. One line per request, only on the user's computer,
//! without anything that was said.

use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::Path;

const FILE: &str = "turns.jsonl";
const KEEP: usize = 1000;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Entry {
    /// Seconds since 1970.
    pub time: u64,
    pub model: String,
    /// `passed`, `finished`, `failing`, `stopped` or `error`.
    pub outcome: String,
    pub seconds: f64,
    /// Parts of `seconds`. The rest is Touchdown itself, and waiting for answers.
    pub model_seconds: f64,
    pub tool_seconds: f64,
    pub check_seconds: f64,
    /// Answers of the main model.
    pub calls: u32,
    pub input: u64,
    pub cached: u64,
    pub output: u64,
    /// Everything this request cost, also helpers, reviews and pictures.
    pub cost: f64,
    pub edits: u32,
    pub failed_edits: u32,
    pub checks: u32,
    /// Why text that a provider had kept was paid in full again.
    pub cache_lost: Vec<String>,
}

pub fn add(brain: &Path, e: &Entry) {
    let path = brain.join(FILE);
    let mut all = std::fs::read_to_string(&path).unwrap_or_default();
    let Ok(line) = serde_json::to_string(e) else { return };
    // A log is never worth an error message.
    let _ = if all.lines().count() >= KEEP * 2 {
        let old: Vec<&str> = all.lines().collect();
        all = old[old.len() - KEEP..].join("\n") + "\n" + &line + "\n";
        std::fs::write(&path, all)
    } else {
        let file = std::fs::OpenOptions::new().append(true).create(true).open(&path);
        file.and_then(|mut f| f.write_all((line + "\n").as_bytes()))
    };
}

pub fn read(brain: &Path) -> Vec<Entry> {
    let text = std::fs::read_to_string(brain.join(FILE)).unwrap_or_default();
    text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

/// How often the cache was lost, and why.
fn lost(all: &[Entry]) -> String {
    let mut why: std::collections::BTreeMap<&str, usize> = Default::default();
    all.iter().flat_map(|e| &e.cache_lost).for_each(|w| *why.entry(w).or_default() += 1);
    let list: Vec<String> = why.iter().map(|(w, n)| format!("{w} {n}")).collect();
    if list.is_empty() { "never".into() } else { list.join(", ") }
}

/// A length of time as people read it: `8.4s`, `1m 36s` or `3h 47m`.
fn duration(seconds: f64) -> String {
    let seconds = seconds.max(0.0);
    let tenths = (seconds * 10.0).round();
    if tenths < 600.0 {
        format!("{:.1}s", tenths / 10.0)
    } else if seconds.round() < 3600.0 {
        let total = seconds.round() as u64;
        format!("{}m {:02}s", total / 60, total % 60)
    } else {
        let minutes = (seconds / 60.0).round() as u64;
        format!("{}h {:02}m", minutes / 60, minutes % 60)
    }
}

/// The value in the middle, or 0 without any.
fn middle(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied().unwrap_or(0.0)
}

/// The model without the level it was chosen through: `name (best)` is `name`.
fn model_name(model: &str) -> &str {
    let levels = [" (auto)", " (fast)", " (balanced)", " (best)"];
    match levels.iter().find_map(|l| model.strip_suffix(l)).unwrap_or(model).trim() {
        "" => "unknown",
        name => name,
    }
}

/// The cost for each model that requests were started with, or nothing if there is only one.
fn by_model(all: &[Entry]) -> String {
    let mut models: std::collections::BTreeMap<&str, Vec<&Entry>> = Default::default();
    all.iter().for_each(|e| models.entry(model_name(&e.model)).or_default().push(e));
    if models.len() < 2 {
        return String::new();
    }
    let dollars = touchdown_models::catalog::dollars;
    let mut models: Vec<(f64, &str, Vec<&Entry>)> =
        models.into_iter().map(|(name, list)| (list.iter().map(|e| e.cost).sum(), name, list)).collect();
    models.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut rows = vec![["By model", "requests", "passed", "cost", "middle one"].map(String::from)];
    rows.extend(models.iter().map(|(cost, name, list)| {
        [
            format!("  {name}"),
            list.len().to_string(),
            list.iter().filter(|e| e.outcome == "passed").count().to_string(),
            dollars(*cost),
            dollars(middle(list.iter().map(|e| e.cost).collect())),
        ]
    }));
    // A name is never cut, because people copy it. One that is too long for its column, which holds
    // names of up to 30 characters after two spaces, gets a line of its own above its numbers.
    let wide = |s: &String| s.chars().count();
    let name = rows.iter().map(|r| wide(&r[0])).filter(|w| *w <= 32).max().unwrap_or(0).max(18);
    let mut out = String::from("\n");
    for [a, b, c, d, e] in &rows {
        let a = if wide(a) > name {
            out += &format!("{a}\n");
            ""
        } else {
            a
        };
        out += &format!("{a:<name$} {b:>8} {c:>8} {d:>8} {e:>11}\n");
    }
    out + "\nA request counts for the model it was started with, with all it cost, also helpers\n\
           and reviews that ran on other models.\n"
}

/// What `touchdown stats` shows.
pub fn table(all: &[Entry]) -> String {
    let sum = |f: &dyn Fn(&Entry) -> f64| all.iter().map(f).sum::<f64>();
    let share =
        |part: f64, of: f64| if of > 0.0 { format!("{:.0}%", part / of * 100.0) } else { "–".into() };
    let middle = |f: &dyn Fn(&Entry) -> f64| middle(all.iter().map(f).collect());
    let time = sum(&|e| e.seconds);
    let count = |o: &str| all.iter().filter(|e| e.outcome == o).count();
    let dollars = touchdown_models::catalog::dollars;
    let rows = [
        (
            "Requests",
            format!(
                "{} ({} with a passing check, {} still failing)",
                all.len(),
                count("passed"),
                count("failing")
            ),
        ),
        (
            "Time",
            format!("{} in all, {} for the middle one", duration(time), duration(middle(&|e| e.seconds))),
        ),
        ("  model", share(sum(&|e| e.model_seconds), time)),
        ("  tools", share(sum(&|e| e.tool_seconds), time)),
        ("  checks", share(sum(&|e| e.check_seconds), time)),
        (
            "Cost",
            format!(
                "{} in all, {} for the middle one",
                dollars(sum(&|e| e.cost)),
                dollars(middle(&|e| e.cost))
            ),
        ),
        (
            "Model calls",
            format!("{:.1} for each request", sum(&|e| e.calls as f64) / all.len().max(1) as f64),
        ),
        ("Input from cache", share(sum(&|e| e.cached as f64), sum(&|e| e.input as f64))),
        ("Cache lost", lost(all)),
        ("Edits that failed", share(sum(&|e| e.failed_edits as f64), sum(&|e| e.edits as f64))),
    ];
    rows.iter().map(|(k, v)| format!("{k:<18} {v}\n")).collect::<String>() + &by_model(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_read_as_seconds_minutes_or_hours() {
        assert_eq!(duration(8.4), "8.4s");
        assert_eq!(duration(59.96), "1m 00s");
        assert_eq!(duration(96.0), "1m 36s");
        assert_eq!(duration(3599.7), "1h 00m");
        assert_eq!(duration(13596.0), "3h 47m");
        assert_eq!(duration(4100.0), "1h 08m");
    }

    #[test]
    fn keeps_a_bounded_log_and_adds_it_up() {
        let d = std::env::temp_dir().join(format!("td-log-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let e = Entry {
            outcome: "passed".into(),
            seconds: 10.0,
            model_seconds: 5.0,
            input: 100,
            cached: 80,
            calls: 4,
            ..Entry::default()
        };
        let line = serde_json::to_string(&e).unwrap() + "\n";
        std::fs::write(d.join(FILE), line.repeat(KEEP * 2) + "broken\n").unwrap();
        add(&d, &e);
        let all = read(&d);
        assert_eq!(all.len(), KEEP);
        let t = table(&all);
        assert!(t.contains("50%") && t.contains("80%") && t.contains("4.0 for each"), "{t}");
        assert!(table(&[]).contains("Requests"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    fn request(model: &str, cost: f64, outcome: &str) -> Entry {
        Entry { model: model.into(), cost, outcome: outcome.into(), ..Entry::default() }
    }

    /// The lines of `table` from "By model" on.
    fn part(all: &[Entry]) -> Vec<String> {
        table(all).lines().skip_while(|l| !l.starts_with("By model")).map(String::from).collect()
    }

    #[test]
    fn shows_the_cost_by_model_with_the_most_expensive_first() {
        let all = [
            request("small-model", 0.004, "passed"),
            request("large-model (best)", 0.5, "passed"),
            request("small-model (fast)", 0.002, "finished"),
            request("large-model", 0.25, "failing"),
            request("large-model (auto)", 1.5, "passed"),
            request("", 0.01, "error"),
        ];
        assert_eq!(
            part(&all),
            [
                "By model           requests   passed     cost  middle one",
                "  large-model             3        2    $2.25       $0.50",
                "  unknown                 1        0    $0.01       $0.01",
                "  small-model             2        1   $0.006      $0.004",
                "",
                "A request counts for the model it was started with, with all it cost, also helpers",
                "and reviews that ran on other models.",
            ]
        );
    }

    #[test]
    fn one_model_has_no_part_of_its_own() {
        let all = [request("a", 0.5, "passed"), request("a (best)", 0.5, "passed")];
        assert!(part(&all).is_empty());
        assert!(table(&all).ends_with("Edits that failed  –\n"));
        assert!(part(&[request("", 0.5, "passed")]).is_empty() && part(&[]).is_empty());
    }

    #[test]
    fn a_long_model_name_stays_whole_and_the_columns_line_up() {
        let (most, long) = ("a".repeat(30), "b".repeat(31));
        let all = [request(&most, 0.5, "passed"), request(&long, 0.25, "passed"), request("c", 0.0, "error")];
        assert_eq!(
            part(&all)[..5],
            [
                "By model                         requests   passed     cost  middle one",
                "  aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa        1        1    $0.50       $0.50",
                "  bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                "                                        1        1    $0.25       $0.25",
                "  c                                     1        0       $0          $0",
            ]
        );
        // Without a name that fits, the column keeps the width it has for short ones.
        assert_eq!(part(&[request(&long, 0.5, "passed"), request("c", 0.0, "error")])[0].len(), 57);
    }
}
