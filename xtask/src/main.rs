//! Project tasks, run as `cargo xtask <task>`.
//!
//!   cargo xtask install [--dir <directory>]
//!       Build Beacon in release mode and copy it to `~/.local/bin`
//!       (or the directory given). On Linux, also give the desktop an
//!       entry for it, with its icon, so that it is among the
//!       applications.
//!
//!   cargo xtask icon
//!       Draw the development icon again into `assets/icon`.

mod icon;

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::{env, fs};

const USAGE: &str = "usage: cargo xtask install [--dir <directory>] | icon";

fn home() -> Option<PathBuf> {
    env::var_os("USERPROFILE").or_else(|| env::var_os("HOME")).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// Whether `dir` is one of the directories on PATH.
fn on_path(dir: &Path) -> bool {
    let same = |a: &Path, b: &Path| match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    };
    env::var_os("PATH").is_some_and(|path| env::split_paths(&path).any(|p| same(&p, dir)))
}

/// Where a program in the way is moved to: its whole name and `.old`
/// (`beacon.exe.old`), which is the name the updater and the installer
/// look for to clear away.
fn aside_name(to: &Path) -> PathBuf {
    let mut name = to.file_name().unwrap_or_default().to_os_string();
    name.push(".old");
    to.with_file_name(name)
}

/// Copy `from` to `to`. A program that is running cannot be overwritten
/// on Windows, but it can be renamed: move the old one aside and try
/// again, so installing works while Beacon or its session daemon runs.
fn replace(from: &Path, to: &Path) -> std::io::Result<Option<PathBuf>> {
    let Err(first) = fs::copy(from, to) else { return Ok(None) };
    if !to.exists() {
        return Err(first);
    }
    let aside = aside_name(to);
    let _ = fs::remove_file(&aside);
    fs::rename(to, &aside).map_err(|_| first)?;
    fs::copy(from, to)?;
    Ok(Some(aside))
}

/// One argument of a desktop entry's `Exec` line, quoted by its rules.
fn exec_quote(arg: &str) -> String {
    let mut out = String::from("\"");
    for c in arg.chars() {
        // Escaped for the command line, and the backslash once more for
        // being in a string of the file; a percent sign starts a field code.
        match c {
            '"' | '`' | '$' => out.extend(['\\', '\\', c]),
            '\\' => out.push_str("\\\\\\\\"),
            '%' => out.push_str("%%"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The desktop entry for the program at `program`.
fn desktop_entry(program: &Path) -> String {
    let program = program.to_string_lossy();
    format!(
        "[Desktop Entry]\nType=Application\nName=Beacon\nGenericName=Terminal\nComment=A terminal with tabs, panes and sessions that outlive the window\nTryExec={program}\nExec={}\nIcon={APP_ID}\nTerminal=false\nCategories=System;TerminalEmulator;\nKeywords=shell;prompt;command;commandline;\nStartupNotify=true\nStartupWMClass={APP_ID}\nX-TerminalArgExec=-e\nX-TerminalArgAppId=--app-id=\nX-TerminalArgTitle=--title=\nX-TerminalArgDir=--working-directory=\n",
        exec_quote(&program)
    )
}

/// The entry for the settings window, which has an application id of its
/// own: hidden from the menus, it is there to give that window the
/// program's icon and name.
fn settings_entry(program: &Path) -> String {
    let program = program.to_string_lossy();
    format!(
        "[Desktop Entry]\nType=Application\nName=Beacon Settings\nComment=The settings of Beacon\nTryExec={program}\nExec={}\nIcon={APP_ID}\nTerminal=false\nNoDisplay=true\nStartupWMClass={SETTINGS_ID}\n",
        exec_quote(&program)
    )
}

/// What the desktop knows the program by: the name of its entry and of
/// its icon, and the application id its terminal windows carry.
const APP_ID: &str = "beacon";

/// The application id the settings window carries, and the name of its entry.
const SETTINGS_ID: &str = "beacon-settings";

/// Sizes of the icon given to the desktop: those drawn by `cargo xtask
/// icon` that an icon theme has a place for.
const DESKTOP_ICONS: [u32; 2] = [32, 256];

/// Put the entry and icons for `program` where the desktop looks for a
/// user's own applications. Returns what was written.
fn install_desktop(root: &Path, program: &Path) -> Result<Vec<PathBuf>, String> {
    let data = env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()).map(PathBuf::from).or_else(|| home().map(|h| h.join(".local").join("share"))).ok_or("cannot find the home directory")?;
    let write = |to: PathBuf, bytes: &[u8]| -> Result<PathBuf, String> {
        let folder = to.parent().unwrap_or(&to);
        fs::create_dir_all(folder).map_err(|e| format!("could not create {}: {e}", folder.display()))?;
        fs::write(&to, bytes).map_err(|e| format!("could not write {}: {e}", to.display()))?;
        Ok(to)
    };
    let mut written = Vec::new();
    for size in DESKTOP_ICONS {
        let from = root.join("assets").join("icon").join(format!("beacon-{size}.png"));
        let image = fs::read(&from).map_err(|e| format!("could not read {}: {e}", from.display()))?;
        written.push(write(data.join("icons").join("hicolor").join(format!("{size}x{size}")).join("apps").join(format!("{APP_ID}.png")), &image)?);
    }
    // An absolute path: the desktop may not have the directory on its PATH.
    let program = program.canonicalize().map_err(|e| format!("could not find {}: {e}", program.display()))?;
    written.push(write(data.join("applications").join(format!("{APP_ID}.desktop")), desktop_entry(&program).as_bytes())?);
    written.push(write(data.join("applications").join(format!("{SETTINGS_ID}.desktop")), settings_entry(&program).as_bytes())?);
    Ok(written)
}

fn install(dir: Option<PathBuf>) -> Result<(), String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().ok_or("cannot find the workspace")?.to_path_buf();
    let dir = match dir {
        Some(dir) => dir,
        None => home().ok_or("cannot find the home directory")?.join(".local").join("bin"),
    };

    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let status = Command::new(cargo).args(["build", "--release", "--package", "beacon-app"]).current_dir(&root).status().map_err(|e| format!("could not run cargo: {e}"))?;
    if !status.success() {
        return Err("the release build failed".into());
    }

    let name = format!("beacon{}", env::consts::EXE_SUFFIX);
    let target = env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).unwrap_or_else(|| root.join("target"));
    let built = target.join("release").join(&name);
    if !built.is_file() {
        return Err(format!("the build did not produce {}", built.display()));
    }
    fs::create_dir_all(&dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    let dest = dir.join(&name);
    let aside = replace(&built, &dest).map_err(|e| format!("could not write {}: {e}", dest.display()))?;

    println!("installed {}", dest.display());
    if cfg!(all(unix, not(target_os = "macos"))) {
        for file in install_desktop(&root, &dest)? {
            println!("installed {}", file.display());
        }
    }
    if let Some(aside) = aside {
        println!("note: the previous copy was in use and was moved to {}; a running Beacon or session daemon keeps using it until restarted (`beacon --end-sessions` ends the daemon's shells)", aside.display());
    }
    if !on_path(&dir) {
        println!("note: {} is not on your PATH; add it to run `beacon` from anywhere", dir.display());
    }
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("install") => match &args[1..] {
            [] => install(None),
            [flag, dir] if flag == "--dir" => install(Some(PathBuf::from(dir))),
            _ => Err(USAGE.into()),
        },
        Some("icon") => {
            let dir = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap_or(Path::new(".")).join("assets").join("icon");
            icon::write(&dir).map(|files| println!("wrote {} to {}", files.join(", "), dir.display())).map_err(|e| format!("could not write the icon: {e}"))
        }
        _ => Err(USAGE.into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("xtask: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_in_the_way_keeps_its_whole_name_before_old() {
        assert_eq!(aside_name(Path::new("bin/beacon.exe")), Path::new("bin/beacon.exe.old"));
        assert_eq!(aside_name(Path::new("bin/beacon")), Path::new("bin/beacon.old"));
    }

    #[test]
    fn the_desktop_entry_runs_the_program_wherever_it_is() {
        assert_eq!(exec_quote("/home/me/.local/bin/beacon"), "\"/home/me/.local/bin/beacon\"");
        assert_eq!(exec_quote(r#"/opt/my $apps/100%/a"b\c"#), r#""/opt/my \\$apps/100%%/a\\"b\\\\c""#);
        let entry = desktop_entry(Path::new("/opt/my apps/beacon"));
        assert!(entry.contains("\nExec=\"/opt/my apps/beacon\"\n") && entry.contains("\nTryExec=/opt/my apps/beacon\n"), "{entry}");
        assert!(entry.contains("\nIcon=beacon\n") && entry.contains("\nStartupWMClass=beacon\n"), "{entry}");
        assert!(entry.contains("\nX-TerminalArgExec=-e\n"), "{entry}");
        let entry = settings_entry(Path::new("/opt/my apps/beacon"));
        assert!(entry.contains("\nIcon=beacon\n") && entry.contains("\nStartupWMClass=beacon-settings\n") && entry.contains("\nNoDisplay=true\n"), "{entry}");
    }
}
