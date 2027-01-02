/// Cuts at a character boundary.
pub fn head(s: &str, max: usize) -> &str {
    let mut i = max.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    &s[..i]
}

pub fn tail(s: &str, max: usize) -> &str {
    let mut i = s.len().saturating_sub(max);
    while !s.is_char_boundary(i) {
        i += 1;
    }
    &s[i..]
}

/// Keeps the start and the end, where errors usually are.
pub fn middle_cut(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let (a, b) = (head(s, max / 3), tail(s, max - max / 3));
    format!("{a}\n… {} characters left out …\n{b}", s.len() - a.len() - b.len())
}

pub fn one_line(s: &str, max: usize) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() <= max {
        s
    } else {
        s.chars().take(max.saturating_sub(1)).collect::<String>() + "…"
    }
}

/// Names in a sentence, without letting a long list fill it.
pub fn some(names: &[String]) -> String {
    let more = names.len().saturating_sub(10);
    let list = names.iter().take(10).map(|n| one_line(n, 120)).collect::<Vec<_>>().join(", ");
    if more > 0 { format!("{list} and {more} more") } else { list }
}

pub fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Words back into one line a shell would read the same way.
pub fn join_words(words: &[String]) -> String {
    let plain = |w: &str| !w.is_empty() && w.chars().all(|c| c.is_alphanumeric() || "-_./:=@%+,".contains(c));
    words.iter().map(|w| if plain(w) { w.clone() } else { quote(w) }).collect::<Vec<_>>().join(" ")
}

/// A folder in the project as one word for the shell. A name that starts with `-` would be read as an option.
pub(crate) fn folder_word(name: &str) -> String {
    let safe = if name.starts_with('-') { format!("./{name}") } else { name.into() };
    join_words(&[safe])
}

/// The folder and the rest of a line like `cd web && npm test`, also when the folder is quoted.
pub(crate) fn after_cd(line: &str) -> Option<(String, &str)> {
    let rest = line.trim().strip_prefix("cd ")?.trim_start();
    let (mut dir, mut quote, mut chars) = (String::new(), None, rest.char_indices());
    while let Some((i, c)) = chars.next() {
        match (quote, c) {
            (Some(q), _) if c == q => quote = None,
            (Some('\''), _) => dir.push(c),
            (None, '\'' | '"') => quote = Some(c),
            (None, '\\') => dir.push(chars.next()?.1),
            (None, ' ') => {
                let rest = rest[i..].trim_start().strip_prefix("&& ")?.trim_start();
                return (!dir.is_empty()).then_some((dir, rest));
            }
            // The shell would put something else there.
            (_, '$' | '`' | '\\')
            | (None, '~' | '*' | '?' | '[' | '&' | ';' | '|' | '<' | '>' | '(' | '\n') => {
                return None;
            }
            _ => dir.push(c),
        }
    }
    None
}

/// Changes the folder `from` to `to` wherever the text names it or something inside it, but not in names
/// that only begin the same way.
pub(crate) fn move_paths(text: &str, from: &std::path::Path, to: &std::path::Path) -> String {
    let (from, to) = (from.to_string_lossy(), to.to_string_lossy());
    // On a Mac, `/tmp` and `/var` are links to `/private/...`, and programs note either.
    let short = from.strip_prefix("/private").filter(|_| cfg!(target_os = "macos"));
    let in_name = |c: char| c.is_alphanumeric() || "_-.".contains(c);
    let mut text = text.to_string();
    for from in [Some(&*from), short].into_iter().flatten().filter(|f| f.len() > 1) {
        let mut new = String::with_capacity(text.len());
        let mut done = 0;
        for (i, _) in text.match_indices(from) {
            let end = i + from.len();
            if !text[..i].ends_with(in_name) && !text[end..].starts_with(in_name) {
                new += &text[done..i];
                new += &to;
                done = end;
            }
        }
        new += &text[done..];
        text = new;
    }
    text
}

#[cfg(test)]
mod tests {
    use super::{after_cd, folder_word, join_words, move_paths};

    #[test]
    fn a_folder_is_read_as_it_was_written() {
        for name in ["web", "my back", "it's", "-P", "--", "-", "a\"b", "$x", "a/b c"] {
            let line = format!("cd {} && npm test", folder_word(name));
            let (dir, rest) = after_cd(&line).unwrap();
            assert_eq!((dir.strip_prefix("./").unwrap_or(&dir), rest), (name, "npm test"), "{line}");
        }
        assert_eq!(folder_word("-P"), "./-P");
        for line in ["cd $x && a", "cd a; b && c", "cd a", "cd 'a && b", "npm test"] {
            assert_eq!(after_cd(line), None, "{line}");
        }
    }
    use std::path::Path;

    #[test]
    fn shell_metacharacters_stay_literal() {
        let words = ["echo", "a&b", "$HOME/x", "a<b", "a>b", "~/x"].map(String::from);
        assert_eq!(join_words(&words), "echo 'a&b' '$HOME/x' 'a<b' 'a>b' '~/x'");
    }

    #[test]
    fn moves_a_folder_and_not_its_neighbours() {
        let go = |t: &str| move_paths(t, Path::new("/a/app"), Path::new("/b/app"));
        assert_eq!(go("/a/app"), "/b/app");
        assert_eq!(go("#!/a/app/.venv/bin/python\nx = '/a/app'"), "#!/b/app/.venv/bin/python\nx = '/b/app'");
        assert_eq!(
            go("/usr/bin:/a/app/bin:/a/app-two/bin:/x/a/app"),
            "/usr/bin:/b/app/bin:/a/app-two/bin:/x/a/app"
        );
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn knows_both_names_of_temporary_folders() {
        let go = |t: &str| move_paths(t, Path::new("/private/tmp/app"), Path::new("/private/var/app"));
        assert_eq!(go("/tmp/app/src:/private/tmp/app"), "/private/var/app/src:/private/var/app");
    }
}
