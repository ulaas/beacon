//! What an agent has changed: the files and lines of its worktree that
//! differ from where its branch left the main checkout's, committed or
//! not, with the difference itself to read. Only ever reads: nothing
//! here changes a repository.

use crate::agent::{git, repository};
use std::path::Path;

/// The most lines of a difference that are kept to show.
const MOST_LINES: usize = 20_000;
/// The largest new file whose text is shown.
const MOST_NEW: u64 = 200_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub files: usize,
    pub added: usize,
    pub removed: usize,
    /// Commits on the agent's branch since it left the main checkout's.
    pub commits: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The name of a file, before its changes.
    File,
    /// Where in the file a run of changes is.
    Hunk,
    Added,
    Removed,
    Same,
    /// Something said about a file in place of its text.
    Note,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub kind: Kind,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub branch: String,
    /// The branch the main checkout is on, which a merge would go into.
    pub into: String,
    /// Whether this is the main checkout itself, not a worktree beside it.
    pub main: bool,
    /// Files with changes that are not committed, new ones among them.
    pub uncommitted: usize,
    /// The commit the changes are counted from, shortened.
    pub base: String,
    pub counts: Counts,
    pub lines: Vec<Line>,
    /// Why there is nothing to show, when there is not.
    pub problem: Option<String>,
}

fn line(kind: Kind, text: impl Into<String>) -> Line {
    // A tab has no width of its own in the view.
    Line { kind, text: text.into().replace('\t', "    ") }
}

/// What the checkout at `dir` has changed since its branch left the
/// branch the main checkout is on.
pub fn report(dir: &Path) -> Report {
    match gather(dir) {
        Ok(report) => report,
        Err(problem) => Report { problem: Some(problem), ..Report::default() },
    }
}

fn gather(dir: &Path) -> Result<Report, String> {
    let repo = repository(dir)?;
    let branch = git(dir, &["rev-parse", "--abbrev-ref", "HEAD"])?;
    let main = git(&repo, &["rev-parse", "HEAD"])?;
    let into = git(&repo, &["rev-parse", "--abbrev-ref", "HEAD"])?;
    let top = git(dir, &["rev-parse", "--show-toplevel"])?;
    let home = Path::new(&top).canonicalize().is_ok_and(|top| repo.canonicalize().is_ok_and(|repo| repo == top));
    let uncommitted = git(dir, &["status", "--porcelain"])?.lines().count();
    let base = git(dir, &["merge-base", "HEAD", &main])?;
    let commits = git(dir, &["rev-list", "--count", &format!("{base}..HEAD")])?.parse().unwrap_or(0);
    let mut counts = Counts { commits, ..Counts::default() };
    for row in git(dir, &["diff", "--numstat", &base])?.lines() {
        let mut parts = row.split('\t');
        // A binary file has "-" for both numbers.
        counts.added += parts.next().and_then(|n| n.parse::<usize>().ok()).unwrap_or(0);
        counts.removed += parts.next().and_then(|n| n.parse::<usize>().ok()).unwrap_or(0);
        counts.files += 1;
    }
    let mut lines = parse(&git(dir, &["diff", "--no-color", "--no-ext-diff", &base])?);
    // Files git does not know yet are new in full.
    for name in git(dir, &["ls-files", "--others", "--exclude-standard", "-z"])?.split('\0').filter(|n| !n.is_empty()) {
        counts.files += 1;
        lines.push(line(Kind::File, format!("{name}  (new, not yet added)")));
        let path = dir.join(name);
        // Only a file is read: a pipe has no size and would never end.
        let text = std::fs::metadata(&path).ok().filter(|m| m.is_file() && m.len() <= MOST_NEW).and_then(|_| std::fs::read(&path).ok()).and_then(|bytes| String::from_utf8(bytes).ok());
        match text {
            Some(text) => {
                counts.added += text.lines().count();
                lines.extend(text.lines().map(|l| line(Kind::Added, format!("+{l}"))));
            }
            None => lines.push(line(Kind::Note, "A large file, or not text.")),
        }
    }
    if lines.len() > MOST_LINES {
        let more = lines.len() - MOST_LINES;
        lines.truncate(MOST_LINES);
        lines.push(line(Kind::Note, format!("{more} more lines are not shown.")));
    }
    Ok(Report { branch, into, main: home, uncommitted, base: base.chars().take(8).collect(), counts, lines, problem: None })
}

/// The lines of `git diff`'s output worth showing, each with its kind.
fn parse(diff: &str) -> Vec<Line> {
    let mut lines = Vec::new();
    // Before the first "@@" of a file its lines are about the file.
    let mut heading = true;
    for row in diff.lines() {
        if let Some(names) = row.strip_prefix("diff --git ") {
            heading = true;
            // "a/src/x.rs b/src/x.rs": the name after the change.
            let name = names.rsplit_once(" b/").map_or(names, |(_, name)| name);
            lines.push(line(Kind::File, name));
        } else if row.starts_with("@@") {
            heading = false;
            lines.push(line(Kind::Hunk, row));
        } else if heading {
            if let Some(what) = ["new file", "deleted file", "rename from", "rename to", "Binary files"].iter().find(|p| row.starts_with(**p)) {
                lines.push(line(Kind::Note, if *what == "Binary files" { "Not text." } else { row }));
            }
        } else if row.starts_with('+') {
            lines.push(line(Kind::Added, row));
        } else if row.starts_with('-') {
            lines.push(line(Kind::Removed, row));
        } else if !row.starts_with('\\') {
            lines.push(line(Kind::Same, row));
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_difference_is_read_into_its_kinds_of_line() {
        let diff = "diff --git a/src/a.rs b/src/a.rs\nindex 1..2 100644\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,3 +1,3 @@\n fn a() {\n-\told();\n+\tnew();\n }\n\\ No newline at end of file\ndiff --git a/pic.png b/pic.png\nnew file mode 100644\nBinary files /dev/null and b/pic.png differ";
        let lines = parse(diff);
        let kinds: Vec<(Kind, &str)> = lines.iter().map(|l| (l.kind, l.text.as_str())).collect();
        assert_eq!(
            kinds,
            [
                (Kind::File, "src/a.rs"),
                (Kind::Hunk, "@@ -1,3 +1,3 @@"),
                (Kind::Same, " fn a() {"),
                (Kind::Removed, "-    old();"),
                (Kind::Added, "+    new();"),
                (Kind::Same, " }"),
                (Kind::File, "pic.png"),
                (Kind::Note, "new file mode 100644"),
                (Kind::Note, "Not text."),
            ]
        );
    }

    #[test]
    fn an_agents_changes_are_counted_from_where_its_branch_began() {
        let home = std::env::temp_dir().join(format!("beacon-review-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let repo = home.join("app");
        std::fs::create_dir_all(&repo).unwrap();
        let commit = |dir: &Path, message: &str| {
            git(dir, &["add", "-A"]).unwrap();
            git(dir, &["-c", "user.name=Test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false", "commit", "-q", "-m", message]).unwrap();
        };
        if git(&repo, &["init", "-q"]).is_err() {
            return; // no git on this machine
        }
        git(&repo, &["config", "core.autocrlf", "false"]).unwrap();
        std::fs::write(repo.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        commit(&repo, "first");

        let (at, made) = crate::agent::prepare(&repo, "fix", None).unwrap();
        assert!(made);
        // Nothing yet.
        let none = report(&at.path);
        assert_eq!((none.problem.clone(), none.counts, none.lines.len()), (None, Counts::default(), 0));
        assert_eq!(none.branch, "agent/fix");

        // One commit, one change not committed, one file git has not seen.
        std::fs::write(at.path.join("a.txt"), "one\n2\nthree\n").unwrap();
        commit(&at.path, "two becomes 2");
        std::fs::write(at.path.join("a.txt"), "one\n2\nthree\nfour\n").unwrap();
        std::fs::write(at.path.join("b.txt"), "new\nfile\n").unwrap();
        // The main checkout moving on does not count as the agent's work.
        std::fs::write(repo.join("c.txt"), "theirs\n").unwrap();
        commit(&repo, "elsewhere");

        let got = report(&at.path);
        assert_eq!(got.problem, None);
        assert_eq!(got.counts, Counts { files: 2, added: 4, removed: 1, commits: 1 });
        assert_eq!((got.uncommitted, got.main, report(&repo).main), (2, false, true));
        assert_eq!(got.into, git(&repo, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap());
        let texts: Vec<&str> = got.lines.iter().map(|l| l.text.as_str()).collect();
        assert!(texts.contains(&"-two") && texts.contains(&"+2") && texts.contains(&"+four") && texts.contains(&"+file"), "{texts:?}");
        assert!(!texts.iter().any(|t| t.contains("theirs")));
        assert_eq!(got.lines.iter().filter(|l| l.kind == Kind::File).count(), 2);

        // A new file with a name beyond ASCII is named as it is, and read.
        std::fs::write(at.path.join("\u{e7}ay.txt"), "tea\n").unwrap();
        let got = report(&at.path);
        assert!(got.lines.contains(&line(Kind::File, "\u{e7}ay.txt  (new, not yet added)")) && got.lines.contains(&line(Kind::Added, "+tea")), "{:?}", got.lines);
        // Something that is no file is not read: a pipe would never end.
        #[cfg(unix)]
        {
            // Git passes over a pipe itself, but not a link to one.
            let made = std::process::Command::new("mkfifo").arg(at.path.join("pipe")).status().is_ok_and(|s| s.success()) && std::os::unix::fs::symlink("pipe", at.path.join("link")).is_ok();
            let got = report(&at.path);
            let named = got.lines.iter().position(|l| l.text.starts_with("link  (new"));
            assert!(!made || named.is_some_and(|i| got.lines.get(i + 1) == Some(&line(Kind::Note, "A large file, or not text."))), "{:?}", got.lines);
        }

        // Somewhere that is no repository says so.
        assert!(report(&home).problem.is_some());
        let _ = std::fs::remove_dir_all(&home);
    }
}
