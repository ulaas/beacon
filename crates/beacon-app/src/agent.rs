//! Agents: a coding agent started in a git worktree of its own, so that
//! several can work on one repository without touching each other's
//! files or the user's checkout.
//!
//! Starting the agent `fix-login` in the repository `C:\work\app` makes
//! the branch `agent/fix-login` (from HEAD, or a given base), checks it
//! out as a worktree at `C:\work\app.worktrees\fix-login`, and runs the
//! agent command there, in a pane named `fix-login`. Starting it again reuses the worktree.
//!
//! When the agent is done its branch can be merged into the branch the
//! main checkout is on, and its worktree and branch removed. Both are
//! only done when the user says so, and a merge that does not go through
//! cleanly is undone, leaving the main checkout as it was.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Where an agent works.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    /// The main checkout of the repository.
    pub repo: PathBuf,
    /// The agent's worktree.
    pub path: PathBuf,
    pub branch: String,
}

/// Check a name for an agent: it becomes a directory and a branch, so
/// it is kept to letters, digits and `-`, `_`, `.` between them.
pub fn check_name(name: &str) -> Result<(), String> {
    let plain = |c: char| c.is_alphanumeric();
    let problem = if name.is_empty() {
        "is empty"
    } else if name.chars().count() > 60 {
        "is longer than 60 characters"
    } else if !name.chars().all(|c| plain(c) || matches!(c, '-' | '_' | '.')) {
        "may only have letters, digits, '-', '_' and '.'"
    } else if !name.starts_with(plain) || !name.ends_with(plain) {
        "must start and end with a letter or digit"
    } else if name.contains("..") {
        "may not contain '..'"
    } else if name.to_ascii_lowercase().ends_with(".lock") {
        "may not end with '.lock'"
    } else {
        return Ok(());
    };
    Err(format!("the agent name \"{name}\" {problem}"))
}

/// Where the agent `name` of the repository at `repo` works.
pub fn place(repo: &Path, name: &str) -> Place {
    let folder = repo.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "repository".into());
    let path = repo.parent().unwrap_or(repo).join(format!("{folder}.worktrees")).join(name);
    Place { repo: repo.to_path_buf(), path, branch: format!("agent/{name}") }
}

/// Run git in `dir` and return what it printed.
pub(crate) fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let mut command = Command::new("git");
    // File names as they are, not with every letter beyond ASCII escaped.
    command.arg("-C").arg(dir).args(["-c", "core.quotePath=false"]).args(args);
    #[cfg(windows)]
    {
        // This program has no console; do not let git open one.
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = command.output().map_err(|e| format!("could not run git: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        let said = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if said.is_empty() { format!("git {} failed", args.join(" ")) } else { said })
    }
}

/// The directory holding a checkout's shared git data: the same for a
/// repository and all its worktrees.
fn common_dir(dir: &Path) -> Result<PathBuf, String> {
    let text = git(dir, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
    Path::new(&text).canonicalize().map_err(|e| format!("{text}: {e}"))
}

/// The main checkout of the repository `dir` is in, also when `dir` is
/// inside one of its worktrees.
pub fn repository(dir: &Path) -> Result<PathBuf, String> {
    let common = common_dir(dir).map_err(|e| format!("{} is not in a git repository ({e})", dir.display()))?;
    match common.parent() {
        Some(root) if common.file_name().is_some_and(|n| n == ".git") => Ok(plain_path(root)),
        _ => Err(format!("{} is a bare repository; agents need one with a checkout", common.display())),
    }
}

/// Without the `\\?\` prefix Windows adds when making a path canonical,
/// which programs started in that directory do not all accept.
fn plain_path(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC") => PathBuf::from(rest),
        _ => path.to_path_buf(),
    }
}

/// Make sure the agent `name` has its worktree in the repository `dir`
/// belongs to, creating the branch (from `base`, or HEAD) and the
/// worktree when they do not exist. Returns the place, and whether the
/// worktree was made now.
pub fn prepare(dir: &Path, name: &str, base: Option<&str>) -> Result<(Place, bool), String> {
    check_name(name)?;
    let at = place(&repository(dir)?, name);
    if at.path.exists() {
        // Only reuse a directory that is this repository's worktree.
        return match (common_dir(&at.path), common_dir(&at.repo)) {
            (Ok(theirs), Ok(ours)) if theirs == ours => Ok((at, false)),
            _ => Err(format!("{} exists and is not a worktree of {}", at.path.display(), at.repo.display())),
        };
    }
    let path = at.path.to_string_lossy();
    let has_branch = git(&at.repo, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{}", at.branch)]).is_ok();
    let made = if has_branch {
        git(&at.repo, &["worktree", "add", &path, &at.branch])
    } else {
        let mut args = vec!["worktree", "add", "-b", &at.branch, &path];
        args.extend(base);
        git(&at.repo, &args)
    };
    made.map_err(|e| format!("could not make the worktree {path}: {e}"))?;
    Ok((at, true))
}

/// Start the agent `name` for the repository `dir` is in, as a pane of
/// the session daemon at `pipe` (started if it is not running).
/// Returns the pane, the place, and whether the worktree was made now.
pub fn start(pipe: &str, dir: &Path, name: &str, base: Option<&str>, command: &str) -> Result<(u64, Place, bool), String> {
    let (at, made) = prepare(dir, name, base)?;
    let launch = std::env::current_exe().ok().map(|program| beacon_mux::Launch { program, args: vec!["--daemon".into(), "--pipe".into(), pipe.to_string()] });
    let mut client = beacon_mux::Client::connect(pipe, launch, std::sync::Arc::new(|| {})).map_err(|e| format!("session daemon: {e}"))?;
    let pane = client.spawn_wait_in(command, 120, 30, &at.path.to_string_lossy(), name).map_err(|e| format!("could not run \"{command}\": {e}"))?;
    Ok((pane, at, made))
}

/// An agent's worktree and the main checkout, each with its branch.
struct Pair {
    repo: PathBuf,
    tree: PathBuf,
    branch: String,
    into: String,
}

fn pair(dir: &Path) -> Result<Pair, String> {
    let repo = repository(dir)?;
    let top = git(dir, &["rev-parse", "--show-toplevel"])?;
    let tree = plain_path(&Path::new(&top).canonicalize().map_err(|e| format!("{top}: {e}"))?);
    if tree == repo {
        return Err(format!("{} is the repository's main checkout, not an agent's worktree", tree.display()));
    }
    let on = |dir: &Path, what: &str| git(dir, &["symbolic-ref", "--quiet", "--short", "HEAD"]).map_err(|_| format!("{what} {} is not on a branch", dir.display()));
    Ok(Pair { branch: on(&tree, "the worktree")?, into: on(&repo, "the main checkout")?, repo, tree })
}

pub(crate) fn count(n: usize, one: &str, many: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {many}") }
}

/// Why a merge did not go through.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stuck {
    /// Both branches changed these files. Nothing was changed.
    Conflict { branch: String, into: String, files: Vec<String> },
    /// The merge of the agent's branch is under way in the main
    /// checkout at `repo`, with these files still to settle.
    Underway { branch: String, into: String, repo: PathBuf, files: Vec<String> },
    Other(String),
}

/// The first few of `files`, and how many more there are.
fn listed(files: &[String]) -> String {
    let shown = files.iter().take(4).map(String::as_str).collect::<Vec<_>>().join(", ");
    if files.len() > 4 { format!("{shown} and {} more", files.len() - 4) } else { shown }
}

impl Stuck {
    /// What happened, for the user.
    pub fn text(&self) -> String {
        match self {
            Stuck::Conflict { branch, into, files } => format!("{branch} does not merge into {into} as it is: {} changed on both.\nNothing was changed.", listed(files)),
            Stuck::Underway { branch, into, repo, files } if files.is_empty() => format!("The merge of {branch} into {into} is under way in {}, with everything settled. Merge (M) finishes it.", repo.display()),
            Stuck::Underway { branch, into, repo, files } => format!("The merge of {branch} into {into} is under way in {}. Settle {} there and git add each; then Merge (M) finishes it, or undoes it.", repo.display(), listed(files)),
            Stuck::Other(text) => text.clone(),
        }
    }
}

/// What to ask an agent on `branch`, so that its branch merges into `into`.
pub fn settle_request(branch: &str, into: &str, files: &[String]) -> String {
    format!("Merge the branch {into} into your branch {branch} and settle the conflicts ({}), keeping what both sides meant. Run the tests if there are any, then commit the merge.", listed(files))
}

/// The files of a merge under way in `repo` that are still to settle.
fn unsettled(repo: &Path) -> Vec<String> {
    git(repo, &["diff", "--name-only", "--diff-filter=U", "-z"]).unwrap_or_default().split('\0').filter(|f| !f.is_empty()).map(str::to_string).collect()
}

fn merging(repo: &Path) -> bool {
    git(repo, &["rev-parse", "--verify", "--quiet", "MERGE_HEAD"]).is_ok()
}

/// The merge under way in the main checkout, if it is of this agent's
/// branch: of where the branch is, or of where it was before the agent
/// went on committing.
fn underway(pair: &Pair) -> Result<Stuck, String> {
    let Pair { repo, branch, into, .. } = pair;
    if !merging(repo) {
        Err(format!("No merge is under way in {}.", repo.display()))
    } else if git(repo, &["merge-base", "--is-ancestor", "MERGE_HEAD", branch]).is_err() {
        Err(format!("A merge of something other than {branch} is under way in {}. Finish or abort it first.", repo.display()))
    } else {
        Ok(Stuck::Underway { branch: branch.clone(), into: into.clone(), repo: repo.clone(), files: unsettled(repo) })
    }
}

/// Merge the branch of the agent's worktree at `dir` into the branch
/// the main checkout is on. Refuses when the main checkout has changes
/// that are not committed; a merge with conflicts is undone. Returns
/// what was done.
pub fn merge(dir: &Path) -> Result<String, Stuck> {
    merge_with(dir, false)
}

/// As [`merge`], but a merge with conflicts is left under way in the
/// main checkout, for the user to settle there.
pub fn merge_by_hand(dir: &Path) -> Result<String, Stuck> {
    merge_with(dir, true)
}

fn merge_with(dir: &Path, keep: bool) -> Result<String, Stuck> {
    let pair = pair(dir).map_err(Stuck::Other)?;
    let Pair { repo, branch, into, .. } = &pair;
    let other = |e: String| Stuck::Other(e);
    if merging(repo) {
        return Err(underway(&pair).unwrap_or_else(Stuck::Other));
    }
    let dirty = git(repo, &["status", "--porcelain", "--untracked-files=no"]).map_err(other)?.lines().count();
    if dirty > 0 {
        return Err(Stuck::Other(format!("{} has {} not committed. Commit or stash them, then merge {branch} again. Nothing was changed.", repo.display(), count(dirty, "change", "changes"))));
    }
    let ahead: usize = git(repo, &["rev-list", "--count", &format!("HEAD..{branch}")]).map_err(other)?.parse().unwrap_or(0);
    if ahead == 0 {
        return Ok(format!("{into} already has everything on {branch}."));
    }
    match git(repo, &["merge", "--no-edit", branch]) {
        Ok(_) => Ok(format!("Merged {} of {branch} into {into}.", count(ahead, "commit", "commits"))),
        Err(_) if merging(repo) && keep => Err(underway(&pair).unwrap_or_else(Stuck::Other)),
        Err(_) if merging(repo) => {
            let files = unsettled(repo);
            match git(repo, &["merge", "--abort"]) {
                Ok(_) => Err(Stuck::Conflict { branch: branch.clone(), into: into.clone(), files }),
                Err(e) => Err(Stuck::Other(format!("{branch} does not merge into {into} ({}), and the merge could not be undone: {e}\nSee git status in {}.", listed(&files), repo.display()))),
            }
        }
        Err(e) => Err(Stuck::Other(format!("Could not merge {branch} into {into}: {e}"))),
    }
}

/// Finish the merge of the agent's branch that is under way in the main
/// checkout, once every file is settled. Returns what was done.
pub fn merge_finish(dir: &Path) -> Result<String, String> {
    let pair = pair(dir)?;
    match underway(&pair)? {
        Stuck::Underway { files, repo, .. } if !files.is_empty() => Err(format!("Still to settle in {}: {}. Settle each and git add it, then finish again.", repo.display(), listed(&files))),
        _ => {
            git(&pair.repo, &["commit", "--no-edit"]).map_err(|e| format!("Could not finish the merge: {e}"))?;
            // What the agent committed while the merge was under way is not in it.
            let later: usize = git(&pair.repo, &["rev-list", "--count", &format!("HEAD..{}", pair.branch)]).ok().and_then(|n| n.parse().ok()).unwrap_or(0);
            let more = if later > 0 { format!(" {} has {} since; merge again for those.", pair.branch, count(later, "commit", "commits")) } else { String::new() };
            Ok(format!("Finished the merge of {} into {}.{more}", pair.branch, pair.into))
        }
    }
}

/// Undo the merge of the agent's branch that is under way in the main
/// checkout. Returns what was done.
pub fn merge_abort(dir: &Path) -> Result<String, String> {
    let pair = pair(dir)?;
    underway(&pair)?;
    git(&pair.repo, &["merge", "--abort"]).map_err(|e| format!("Could not undo the merge: {e}"))?;
    Ok(format!("{} is as it was; {} is not merged.", pair.into, pair.branch))
}

/// Whether the agent's worktree at `dir` can be removed. With `lose`
/// anything can; without, only one with nothing uncommitted and no
/// commits the main checkout's branch lacks.
pub fn removable(dir: &Path, lose: bool) -> Result<(), String> {
    let Pair { repo, tree, branch, into } = pair(dir)?;
    if lose {
        return Ok(());
    }
    let left = git(&tree, &["status", "--porcelain"])?.lines().count();
    if left > 0 {
        return Err(format!("{branch} has {} not committed, which removing it would lose. Nothing was removed.", count(left, "change", "changes")));
    }
    let ahead: usize = git(&repo, &["rev-list", "--count", &format!("HEAD..{branch}")])?.parse().unwrap_or(0);
    if ahead > 0 {
        return Err(format!("{branch} has {} that {into} does not, which removing it would lose. Nothing was removed.", count(ahead, "commit", "commits")));
    }
    Ok(())
}

/// Remove the agent's worktree at `dir`, and its branch when that is an
/// agent's (`agent/...`). Nothing may be running in the worktree; it is
/// tried for a few seconds, since programs take a moment to leave.
/// Returns what was done.
pub fn remove(dir: &Path, lose: bool) -> Result<String, String> {
    removable(dir, lose)?;
    let Pair { repo, tree, branch, .. } = pair(dir)?;
    let path = tree.to_string_lossy();
    let mut args = vec!["worktree", "remove"];
    if lose {
        args.push("--force");
    }
    args.push(&path);
    let mut tries = 0;
    while let Err(e) = git(&repo, &args) {
        tries += 1;
        if tries > 12 {
            return Err(format!("Could not remove the worktree {path}: {e}\nIs something still running there?"));
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    if !branch.starts_with("agent/") {
        return Ok(format!("Removed the worktree {path}. The branch {branch} is kept: it is not an agent's."));
    }
    match git(&repo, &["branch", if lose { "-D" } else { "-d" }, &branch]) {
        Ok(_) => Ok(format!("Removed the worktree {path} and the branch {branch}.")),
        Err(e) => Err(format!("Removed the worktree {path}, but not the branch {branch}: {e}")),
    }
}

/// Run `beacon agent`; `args` are the words after `agent`. Returns the exit code.
pub fn run(args: &[String], config: &crate::config::Config) -> i32 {
    const USAGE: &str = "usage: beacon agent <name> [--repo directory] [--base branch-or-commit] [--command \"command line\"] [--pipe name]";
    let flag = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let mut names = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--repo" | "--base" | "--command" | "--pipe" => i += 1,
            word => names.push(word),
        }
        i += 1;
    }
    let [name] = names[..] else {
        eprintln!("{USAGE}");
        return 2;
    };
    let dir = flag("--repo").map(PathBuf::from).or_else(|| std::env::current_dir().ok()).unwrap_or_default();
    let pipe = flag("--pipe").unwrap_or_else(beacon_mux::default_pipe);
    let command = flag("--command").unwrap_or_else(|| config.agent.command.clone());
    match start(&pipe, &dir, name, flag("--base").as_deref(), &command) {
        Ok((pane, at, made)) => {
            println!("agent {name}: pane {pane}, branch {}, {} {}", at.branch, if made { "new worktree" } else { "existing worktree" }, at.path.display());
            0
        }
        Err(e) => {
            eprintln!("beacon: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_that_are_safe_as_a_folder_and_a_branch_pass() {
        for good in ["fix-login", "a", "v2.1_retry", "\u{e7}ay", "7"] {
            assert_eq!(check_name(good), Ok(()), "{good}");
        }
        for bad in ["", "-x", "x-", ".hidden", "a b", "a/b", "a\\b", "a..b", "x.lock", "a:b", "what?", &"n".repeat(61)] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn an_agent_works_beside_the_repository_on_its_own_branch() {
        let at = place(Path::new(r"C:\work\app"), "fix-login");
        assert_eq!(at.path, Path::new(r"C:\work\app.worktrees").join("fix-login"));
        assert_eq!(at.branch, "agent/fix-login");
        assert_eq!(at.repo, Path::new(r"C:\work\app"));
    }

    /// A repository with one commit, and a way to commit all of a checkout.
    fn scratch(name: &str) -> Option<(PathBuf, PathBuf, impl Fn(&Path, &str))> {
        let home = std::env::temp_dir().join(format!("beacon-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let repo = home.join("app");
        std::fs::create_dir_all(&repo).unwrap();
        let commit = |dir: &Path, message: &str| {
            git(dir, &["add", "-A"]).unwrap();
            git(dir, &["-c", "user.name=Test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false", "commit", "-q", "-m", message]).unwrap();
        };
        git(&repo, &["init", "-q"]).ok()?; // no git on this machine
        for (key, value) in [("core.autocrlf", "false"), ("user.name", "Test"), ("user.email", "test@example.invalid"), ("commit.gpgsign", "false")] {
            git(&repo, &["config", key, value]).unwrap();
        }
        std::fs::write(repo.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        commit(&repo, "first");
        Some((home, repo, commit))
    }

    #[test]
    fn an_agents_branch_is_merged_and_its_worktree_removed() {
        let Some((home, repo, commit)) = scratch("merge") else { return };
        let (at, _) = prepare(&repo, "fix", None).unwrap();
        let into = git(&repo, &["symbolic-ref", "--short", "HEAD"]).unwrap();

        // The main checkout is not an agent's worktree.
        assert!(merge(&repo).unwrap_err().text().contains("main checkout"));
        assert!(remove(&repo, true).unwrap_err().contains("main checkout"));
        // Nothing to merge yet.
        assert_eq!(merge(&at.path).unwrap(), format!("{into} already has everything on agent/fix."));

        std::fs::write(at.path.join("a.txt"), "one\n2\nthree\n").unwrap();
        commit(&at.path, "two becomes 2");
        std::fs::write(at.path.join("note.txt"), "not committed\n").unwrap();

        // Not while the main checkout has work that is not committed.
        std::fs::write(repo.join("a.txt"), "one\ntwo\nthree\nmine\n").unwrap();
        assert!(merge(&at.path).unwrap_err().text().contains("not committed"));
        assert_eq!(std::fs::read_to_string(repo.join("a.txt")).unwrap(), "one\ntwo\nthree\nmine\n");
        git(&repo, &["checkout", "--", "a.txt"]).unwrap();

        // Unmerged commits and uncommitted files are only lost when that is asked for.
        assert!(removable(&at.path, false).unwrap_err().contains("1 change not committed"));
        std::fs::remove_file(at.path.join("note.txt")).unwrap();
        assert!(remove(&at.path, false).unwrap_err().contains("1 commit that"));
        assert!(at.path.exists());

        assert_eq!(merge(&at.path).unwrap(), format!("Merged 1 commit of agent/fix into {into}."));
        assert_eq!(std::fs::read_to_string(repo.join("a.txt")).unwrap(), "one\n2\nthree\n");

        // Merged and clean, it goes, with its branch.
        assert!(remove(&at.path, false).unwrap().contains("and the branch agent/fix"));
        assert!(!at.path.exists());
        assert!(git(&repo, &["rev-parse", "--verify", "--quiet", "refs/heads/agent/fix"]).is_err());

        // One whose work is thrown away.
        let (lost, _) = prepare(&repo, "lost", None).unwrap();
        std::fs::write(lost.path.join("b.txt"), "x\n").unwrap();
        commit(&lost.path, "never merged");
        std::fs::write(lost.path.join("c.txt"), "y\n").unwrap();
        assert!(removable(&lost.path, false).is_err() && removable(&lost.path, true).is_ok());
        remove(&lost.path, true).unwrap();
        assert!(!lost.path.exists());
        assert!(git(&repo, &["rev-parse", "--verify", "--quiet", "refs/heads/agent/lost"]).is_err());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_merge_with_conflicts_leaves_the_main_checkout_as_it_was() {
        let Some((home, repo, commit)) = scratch("conflict") else { return };
        let (at, _) = prepare(&repo, "fix", None).unwrap();
        std::fs::write(at.path.join("a.txt"), "one\n2\nthree\n").unwrap();
        commit(&at.path, "two becomes 2");
        std::fs::write(repo.join("a.txt"), "one\nTWO\nthree\n").unwrap();
        commit(&repo, "two becomes TWO");
        let before = git(&repo, &["rev-parse", "HEAD"]).unwrap();

        let stuck = merge(&at.path).unwrap_err();
        assert_eq!(stuck, Stuck::Conflict { branch: "agent/fix".into(), into: git(&repo, &["symbolic-ref", "--short", "HEAD"]).unwrap(), files: vec!["a.txt".into()] });
        let said = stuck.text();
        assert!(said.contains("a.txt changed on both") && said.contains("Nothing was changed"), "{said}");
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]).unwrap(), before);
        assert_eq!(git(&repo, &["status", "--porcelain"]).unwrap(), "");
        assert!(git(&repo, &["rev-parse", "--verify", "--quiet", "MERGE_HEAD"]).is_err());
        assert_eq!(std::fs::read_to_string(repo.join("a.txt")).unwrap(), "one\nTWO\nthree\n");
        // Nothing is under way to finish or undo.
        assert!(merge_finish(&at.path).unwrap_err().contains("No merge is under way"));
        assert!(merge_abort(&at.path).is_err());

        // Settled by hand: the merge is left under way, and undone on request.
        let stuck = merge_by_hand(&at.path).unwrap_err();
        assert!(matches!(&stuck, Stuck::Underway { files, .. } if files == &["a.txt".to_string()]), "{stuck:?}");
        assert!(stuck.text().contains("Settle a.txt"));
        assert!(std::fs::read_to_string(repo.join("a.txt")).unwrap().contains("<<<<<<<"));
        // Asking to merge again says the same; finishing waits for the file.
        assert_eq!(merge(&at.path).unwrap_err(), stuck);
        assert!(merge_finish(&at.path).unwrap_err().contains("Still to settle"));
        assert!(merge_abort(&at.path).unwrap().contains("is not merged"));
        assert_eq!((git(&repo, &["rev-parse", "HEAD"]).unwrap(), git(&repo, &["status", "--porcelain"]).unwrap()), (before.clone(), String::new()));

        // And finished, once the file is settled and added.
        merge_by_hand(&at.path).unwrap_err();
        std::fs::write(repo.join("a.txt"), "one\nTWO and 2\nthree\n").unwrap();
        git(&repo, &["add", "a.txt"]).unwrap();
        assert!(matches!(merge(&at.path).unwrap_err(), Stuck::Underway { files, .. } if files.is_empty()));
        assert!(merge_finish(&at.path).unwrap().starts_with("Finished the merge of agent/fix into"));
        assert_ne!(git(&repo, &["rev-parse", "HEAD"]).unwrap(), before);
        assert_eq!(git(&repo, &["rev-list", "--count", "HEAD..agent/fix"]).unwrap(), "0");
        assert!(settle_request("agent/fix", "master", &["a.txt".into()]).contains("Merge the branch master into your branch agent/fix"));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_merge_under_way_is_still_the_agents_after_it_commits_again() {
        let Some((home, repo, commit)) = scratch("later") else { return };
        let (at, _) = prepare(&repo, "fix", None).unwrap();
        // A name beyond ASCII comes back as it is, not escaped.
        std::fs::write(at.path.join("\u{e7}ay.txt"), "one\n").unwrap();
        commit(&at.path, "tea");
        std::fs::write(repo.join("\u{e7}ay.txt"), "ONE\n").unwrap();
        commit(&repo, "TEA");
        let before = git(&repo, &["rev-parse", "HEAD"]).unwrap();
        let stuck = merge_by_hand(&at.path).unwrap_err();
        assert!(matches!(&stuck, Stuck::Underway { files, .. } if files == &["\u{e7}ay.txt".to_string()]), "{stuck:?}");

        // The agent goes on working while the user settles the merge.
        std::fs::write(at.path.join("b.txt"), "more\n").unwrap();
        commit(&at.path, "more");
        assert_eq!(merge(&at.path).unwrap_err(), stuck, "it is still this agent's merge");
        assert!(merge_finish(&at.path).unwrap_err().contains("Still to settle"));
        assert!(merge_abort(&at.path).unwrap().contains("is not merged"));
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]).unwrap(), before);

        // Finished, it says what came after; a merge of another branch is not the agent's.
        merge_by_hand(&at.path).unwrap_err();
        std::fs::write(at.path.join("c.txt"), "and more\n").unwrap();
        commit(&at.path, "and more");
        std::fs::write(repo.join("\u{e7}ay.txt"), "one and ONE\n").unwrap();
        git(&repo, &["add", "-A"]).unwrap();
        let done = merge_finish(&at.path).unwrap();
        assert!(done.starts_with("Finished the merge of agent/fix into") && done.contains("agent/fix has 1 commit since"), "{done}");
        let (other, _) = prepare(&repo, "other", Some(&before)).unwrap();
        std::fs::write(other.path.join("\u{e7}ay.txt"), "another\n").unwrap();
        commit(&other.path, "another");
        merge_by_hand(&other.path).unwrap_err();
        assert!(merge_abort(&at.path).unwrap_err().contains("something other than agent/fix"));
        assert!(merge_abort(&other.path).is_ok());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn canonical_windows_paths_lose_their_prefix() {
        assert_eq!(plain_path(Path::new(r"\\?\C:\work\app")), Path::new(r"C:\work\app"));
        assert_eq!(plain_path(Path::new(r"\\?\UNC\server\share")), Path::new(r"\\?\UNC\server\share"));
        assert_eq!(plain_path(Path::new("/home/me/app")), Path::new("/home/me/app"));
    }
}
