//! The options launchers give a terminal: the program to run in the
//! window, and what the window is called. The desktop entry names them,
//! for `xdg-terminal-exec` and what is built on it.

use std::path::PathBuf;

/// What the command line asks of this one window.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Launch {
    /// The command line to run in place of the shell. The window closes
    /// when it ends.
    pub command: Option<String>,
    /// Where the first shell, or the command, starts.
    pub dir: Option<PathBuf>,
    /// The application id the window carries, when not Beacon's own.
    pub app_id: Option<String>,
    pub title: Option<String>,
}

impl Launch {
    /// Take the launcher's options out of `args`. What is left are
    /// Beacon's own flags: everything after `-e` is the program's, even
    /// where it looks like one of them.
    pub fn take(args: Vec<String>) -> (Self, Vec<String>) {
        let mut launch = Launch::default();
        // `beacon ctl` and the like have arguments of their own.
        if args.first().is_some_and(|a| !a.starts_with('-') || a == "--finish-update") {
            return (launch, args);
        }
        let mut own = Vec::new();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            if arg == "-e" || arg == "--" {
                let line = args.by_ref().map(|word| quote(&word)).collect::<Vec<_>>().join(" ");
                launch.command = (!line.is_empty()).then_some(line);
                break;
            }
            let (name, value) = match arg.split_once('=') {
                Some((name, value)) => (name, Some(value.to_string())),
                None => (arg.as_str(), None),
            };
            if !matches!(name, "--app-id" | "--title" | "--working-directory") {
                own.push(arg);
                continue;
            }
            let value = value.or_else(|| args.next()).filter(|v| !v.is_empty());
            match name {
                "--app-id" => launch.app_id = value,
                "--title" => launch.title = value,
                _ => launch.dir = value.map(PathBuf::from),
            }
        }
        // A program's window is for that program: it brings back no
        // earlier session, and leaves none behind.
        if launch.command.is_some() {
            while let Some(at) = own.iter().position(|a| a == "--session" || a == "--pane" || a == "--persist") {
                own.drain(at..(at + 2).min(own.len()));
            }
            own.extend(["--persist".into(), "off".into()]);
        }
        (launch, own)
    }
}

/// One word of a command line, as the pseudo-terminal's side reads it.
fn quote(word: &str) -> String {
    if !word.is_empty() && word.chars().all(|c| c.is_ascii_alphanumeric() || "/._-=:+,@%".contains(c)) {
        return word.to_string();
    }
    let mut out = String::from("\"");
    let mut slashes = 0;
    for c in word.chars() {
        // On Windows a backslash is itself, except before a quote.
        match c {
            '\\' if cfg!(windows) => slashes += 1,
            '\\' => out.push('\\'),
            '"' => out.extend(std::iter::repeat_n('\\', slashes + 1)),
            _ => slashes = 0,
        }
        if c == '"' {
            slashes = 0;
        }
        out.push(c);
    }
    out.extend(std::iter::repeat_n('\\', slashes));
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn take(args: &[&str]) -> (Launch, Vec<String>) {
        Launch::take(args.iter().map(|s| s.to_string()).collect())
    }

    #[test]
    fn what_follows_the_command_is_the_commands() {
        let (launch, own) = take(&["--opacity", "0.5", "--app-id=org.omarchy.terminal", "--title", "My tool", "--working-directory=/tmp", "-e", "tool", "--daemon", "--title=x"]);
        assert_eq!(launch, Launch { command: Some("tool --daemon --title=x".into()), dir: Some("/tmp".into()), app_id: Some("org.omarchy.terminal".into()), title: Some("My tool".into()) });
        assert_eq!(own, ["--opacity", "0.5", "--persist", "off"]);
    }

    #[test]
    fn a_command_has_no_session() {
        assert_eq!(take(&["--session", "work", "--pane", "3", "--persist", "on", "--", "top"]).1, ["--persist", "off"]);
        assert_eq!(take(&["--session", "work"]).1, ["--session", "work"]);
        // Nothing to run is a window as usual.
        assert_eq!(take(&["-e"]), (Launch::default(), vec![]));
    }

    #[test]
    fn subcommands_keep_their_arguments() {
        let args = ["ctl", "spawn", "tool", "-e", "--title=x"];
        assert_eq!(take(&args), (Launch::default(), args.map(String::from).to_vec()));
    }

    #[cfg(unix)]
    #[test]
    fn words_are_quoted() {
        assert_eq!(quote("plain-1.0"), "plain-1.0");
        assert_eq!(quote(""), "\"\"");
        assert_eq!(quote(r#"echo "a\b"; $x"#), r#""echo \"a\\b\"; $x""#);
    }

    #[cfg(windows)]
    #[test]
    fn words_are_quoted() {
        assert_eq!(quote(r"C:\my dir\"), r#""C:\my dir\\""#);
        assert_eq!(quote(r#"a\"b"#), r#""a\\\"b""#);
    }
}
