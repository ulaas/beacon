//! Shell integration: have the common shells tell the terminal which
//! directory they are in (OSC 7) each time they show a prompt, so Beacon
//! can start things where the user is; and have them mark their prompts
//! (OSC 133), so the view can go from one to the next.
//!
//! No profile is touched. PowerShell, cmd and fish get a few words more
//! on their command line, and nushell is told to do what it can by
//! itself. Bash and zsh have no such words, so each is
//! pointed at a small startup file of Beacon's, kept in its data
//! directory, that reads the user's own and then adds the report. A
//! login bash reads no file a command line can name, so it is started as
//! a bash that is not one, from a file that reads what a login bash
//! does. A command line that already tells the shell what to run is left
//! as it is.

use std::path::{Path, PathBuf};

/// What PowerShell runs once it has loaded the user's profile: wrap the
/// prompt, whatever the profile made it, to say how the last command
/// ended and to mark where the prompt starts (OSC
/// 133; PowerShell does not draw a prompt again when the terminal is
/// resized, and says so) and to report the directory first.
/// Written without double quotes, so it can sit inside a pair of them,
/// and with `[char]27` since Windows PowerShell knows no escape for it.
const POWERSHELL: &str = "$global:__beacon_prompt=$function:prompt;function global:prompt{$c=if($?){0}elseif($global:LASTEXITCODE){$global:LASTEXITCODE}else{1};[Console]::Write([char]27+']133;D;'+$c+[char]7+[char]27+']133;A;redraw=0'+[char]7);$l=$executionContext.SessionState.Path.CurrentLocation;if($l.Provider.Name -eq 'FileSystem'){[Console]::Write([char]27+']7;file://localhost/'+$l.ProviderPath+[char]7)};& $global:__beacon_prompt}";

/// The prompt for cmd.exe: the mark of where it starts, the report, the
/// prompt it has by default, and the mark of where it ends.
const CMD: &str = "$E]133;A;redraw=0$E\\$E]7;file://localhost/$P$E\\$P$G$E]133;B$E\\";

/// How the file bash reads in place of `~/.bashrc` starts: with that file.
const BASH_RC: &str = r#"# Beacon's shell integration for bash. Beacon writes this file again
# whenever it starts a shell; change ~/.bashrc, not this.
if [ -r ~/.bashrc ]; then . ~/.bashrc; fi
"#;

/// How the file starts that a bash asked to be a login shell reads: with
/// what a login bash reads, and with what it reads when it ends set up.
/// The shell itself is not a login shell: `shopt login_shell` says no.
const BASH_LOGIN: &str = r#"# Beacon's shell integration for a login bash. Beacon writes this file
# again whenever it starts a shell; change your own profile, not this.
if [ -r /etc/profile ]; then . /etc/profile; fi
for __beacon_file in ~/.bash_profile ~/.bash_login ~/.profile; do
    if [ -r "$__beacon_file" ]; then
        . "$__beacon_file"
        break
    fi
done
unset __beacon_file
[[ $(trap -p EXIT) ]] || trap 'if [ -r ~/.bash_logout ]; then . ~/.bash_logout; fi' EXIT
"#;

/// The rest of both: the report, before each prompt. Each byte of the
/// directory that an address cannot hold as it is goes as `%xx`.
const BASH: &str = r#"
__beacon_cwd() {
    local dir=$PWD url= c i
    # On Windows the directory is told the way Windows names it, which is
    # asked for once for each directory.
    if [[ $OSTYPE == msys* || $OSTYPE == cygwin* ]]; then
        if [[ $PWD != "${__beacon_pwd-}" ]]; then
            __beacon_pwd=$PWD
            __beacon_dir=$(cygpath -m -- "$PWD" 2>/dev/null)
        fi
        [[ ${__beacon_dir-} ]] && dir=/$__beacon_dir
    fi
    local LC_ALL=C
    for ((i = 0; i < ${#dir}; i++)); do
        c=${dir:i:1}
        case $c in
            [a-zA-Z0-9/._~-]) ;;
            *) builtin printf -v c '%%%02X' "'$c" ;;
        esac
        url+=$c
    done
    builtin printf '\e]7;file://%s%s\a' "$HOSTNAME" "$url"
}

# The prompt is marked for the terminal (OSC 133), so that it can go from
# one to the next: where it starts, where it ends, in PS1, which a theme
# may make anew for each prompt, and where a command's output starts, in
# PS0, which bash has from 4.4 on. Bash draws only the last line of its
# prompt again when the terminal is resized, and says so. ble.sh keeps
# count of where the cursor is, so there the start is marked without
# asking for a line of its own.
# How the last command ended is told first. What runs before a prompt
# finds that in $? in turn, so it is taken note of ahead of the rest, and
# left as it was.
__beacon_ended() {
    __beacon_code=$?
    return $__beacon_code
}

__beacon_precmd() {
    [[ ${__beacon_code-} ]] && builtin printf '\e]133;D;%s\a' "$__beacon_code"
    __beacon_cwd
    if ((BASH_VERSINFO[0] > 4 || (BASH_VERSINFO[0] == 4 && BASH_VERSINFO[1] >= 4))); then
        [[ $PS1 == *'\e]133;B\a'* ]] || PS1+='\[\e]133;B\a\]'
        [[ ${PS0-} == *$'\e]133;C\a'* ]] || PS0+=$'\e]133;C\a'
        if [[ ${BLE_VERSION-} ]]; then
            builtin printf '\e]133;P;k=i\a'
        else
            builtin printf '\e]133;A;redraw=last\a'
        fi
    fi
}

# Once now, for a prompt that is drawn already, and then before each.
# ble.sh keeps PROMPT_COMMAND to itself, and has hooks of its own.
__beacon_precmd
if [[ ${BLE_VERSION-} && $(type -t blehook) == function ]]; then
    blehook PRECMD+=__beacon_precmd
elif [[ $(declare -p PROMPT_COMMAND 2>/dev/null) == 'declare -a'* ]]; then
    PROMPT_COMMAND=(__beacon_ended "${PROMPT_COMMAND[@]}" __beacon_precmd)
else
    PROMPT_COMMAND=__beacon_ended$'\n'${PROMPT_COMMAND:+$PROMPT_COMMAND$'\n'}__beacon_precmd
fi
"#;

/// The `.zshenv` zsh reads first when `ZDOTDIR` is the directory this is
/// in: it puts `ZDOTDIR` back as the user had it, so that every file
/// after this one is theirs, reads their `.zshenv`, and adds the report.
const ZSH: &str = r#"# Beacon's shell integration for zsh. Beacon writes this file again
# whenever it starts a shell; change your own .zshenv, not this.
if [[ -n ${BEACON_ZDOTDIR+set} ]]; then
    export ZDOTDIR=$BEACON_ZDOTDIR
    unset BEACON_ZDOTDIR
else
    unset ZDOTDIR
fi
if [[ -r ${ZDOTDIR-$HOME}/.zshenv ]]; then
    builtin source -- ${ZDOTDIR-$HOME}/.zshenv
fi

if [[ -o interactive ]]; then
    __beacon_cwd() {
        emulate -L zsh
        setopt no_multibyte
        local dir=$PWD url= c i
        for ((i = 1; i <= $#dir; i++)); do
            c=$dir[i]
            if [[ $c != [a-zA-Z0-9/._~-] ]]; then
                c=%${(l:2::0:)$(([##16] #c))}
            fi
            url+=$c
        done
        builtin printf '\e]7;file://%s%s\a' $HOST $url
    }
    # The prompt is marked for the terminal (OSC 133), so that it can go
    # from one to the next: where it starts and ends, in PS1, and where a
    # command's output starts. A theme may make PS1 anew before each
    # prompt, so this is kept the last thing to run before one.
    __beacon_precmd() {
        local code=$?
        emulate -L zsh
        builtin printf '\e]133;D;%s\a' $code
        __beacon_cwd
        [[ $PS1 == *$'\e]133;A\a'* ]] || PS1=$'%{\e]133;A\a%}'$PS1$'%{\e]133;B\a%}'
        if [[ $precmd_functions[-1] != __beacon_precmd ]]; then
            precmd_functions=(${precmd_functions:#__beacon_precmd} __beacon_precmd)
        fi
    }
    __beacon_preexec() {
        builtin print -n '\e]133;C\a'
    }
    autoload -Uz add-zsh-hook && add-zsh-hook precmd __beacon_precmd && add-zsh-hook preexec __beacon_preexec
fi
"#;

/// What fish runs once it has read the user's configuration: report the
/// directory now, and each time it changes. Fish marks its prompts for
/// the terminal (OSC 133) by itself from version 4 on; before that it is
/// asked to mark where a prompt starts, where a command's output does,
/// and how the command ended.
const FISH: &str = r"function __beacon_cwd --on-variable PWD; printf '\e]7;file://%s%s\a' $hostname (string escape --style=url -- $PWD); end; __beacon_cwd; if string match -qr '^[0-3]\.' -- $version; function __beacon_prompt --on-event fish_prompt; printf '\e]133;A\a'; end; function __beacon_output --on-event fish_preexec; printf '\e]133;C\a'; end; function __beacon_ended --on-event fish_postexec; printf '\e]133;D;%s\a' $status; end; end";

/// What nushell runs once it has read the user's configuration. It
/// reports its directory and marks its prompts by itself when its
/// settings say so, and here they are made to say so.
const NU: &str = "$env.config.shell_integration.osc7 = true; $env.config.shell_integration.osc133 = true";

/// Beacon's startup files for bash and zsh, by their place under the
/// directory they are kept in.
fn files() -> [(&'static str, String); 3] {
    [("bash/bashrc", format!("{BASH_RC}{BASH}")), ("bash/profile", format!("{BASH_LOGIN}{BASH}")), ("zsh/.zshenv", ZSH.to_string())]
}

/// Where the startup files are kept on this system.
fn home() -> Option<PathBuf> {
    if cfg!(test) {
        return Some(std::env::temp_dir().join("beacon-integration-test"));
    }
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    if cfg!(windows) {
        Some(var("LOCALAPPDATA")?.join("Beacon").join("shell-integration"))
    } else if cfg!(target_os = "macos") {
        Some(var("HOME")?.join("Library/Application Support/Beacon/shell-integration"))
    } else {
        Some(var("XDG_DATA_HOME").or_else(|| var("HOME").map(|h| h.join(".local/share")))?.join("beacon/shell-integration"))
    }
}

/// Write the startup files under `dir`, where they are not there already.
/// A file is put in place whole, since a shell may be starting from it.
fn install(dir: &Path) -> std::io::Result<()> {
    // One at a time, as two tabs may be opening at once.
    static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _writing = WRITING.lock();
    for (name, text) in files() {
        let path = dir.join(name);
        if std::fs::read(&path).is_ok_and(|now| now == text.as_bytes()) {
            continue;
        }
        std::fs::create_dir_all(path.parent().unwrap_or(dir))?;
        let fresh = path.with_extension(format!("{}.new", std::process::id()));
        std::fs::write(&fresh, text)?;
        std::fs::rename(&fresh, &path)?;
    }
    Ok(())
}

/// `word` as one word of a command line for a Unix system.
fn quote(word: &str) -> String {
    if !word.is_empty() && word.chars().all(|c| c.is_ascii_alphanumeric() || "/._-=:+,@%~".contains(c)) {
        return word.to_string();
    }
    format!("\"{}\"", word.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The program a command line starts, and the words after it.
fn split(line: &str) -> (&str, &str) {
    let line = line.trim();
    match line.strip_prefix('"') {
        Some(rest) => rest.split_once('"').unwrap_or((rest, "")),
        None => line.split_once(char::is_whitespace).unwrap_or((line, "")),
    }
}

/// `line` with what makes its shell report its directory, when it starts
/// a shell known here and nothing in it says what to run.
pub fn integrate(line: &str) -> String {
    let files = home().and_then(|dir| match install(&dir) {
        Ok(()) => Some(dir),
        Err(e) => {
            eprintln!("beacon: could not write the shell startup files in {}: {e}", dir.display());
            None
        }
    });
    let zdotdir = std::env::var("ZDOTDIR").ok();
    integrate_with(line, files.as_deref(), zdotdir.as_deref())
}

/// [`integrate`] where the startup files are under `files` and the
/// user's `ZDOTDIR` is `zdotdir`. On Windows only bash, as Git and MSYS2
/// bring it, starts from such a file.
fn integrate_with(line: &str, files: Option<&Path>, zdotdir: Option<&str>) -> String {
    let (program, rest) = split(line);
    let name = program.rsplit(['\\', '/']).next().unwrap_or(program).to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    let only = |allowed: &[&str]| rest.split_whitespace().all(|word| allowed.contains(&word.to_ascii_lowercase().as_str()));
    // The flags of the Unix shells are told apart by case.
    let just = |allowed: &[&str]| rest.split_whitespace().all(|word| allowed.contains(&word));
    // Bash on Windows reads a path with slashes, and a backslash is no escape there.
    let file = |name: &str| files.and_then(|dir| dir.join(name).to_str().map(|path| if cfg!(windows) { quote(&path.replace('\\', "/")) } else { quote(path) }));
    // The program as the line has it, quotes and all.
    let head = line.trim()[..line.trim().len() - rest.len()].trim_end();
    match name {
        "pwsh" | "powershell" if only(&["-nologo", "-nol", "-noprofile", "-nop"]) => format!("{} -NoExit -Command \"{POWERSHELL}\"", line.trim()),
        "cmd" if only(&["/d", "/q"]) => format!("{} /k prompt {CMD}", line.trim()),
        // A login shell does not read the file `--rcfile` names: it is
        // started as one that is not, from the file that reads what a
        // login shell does. A long option has to come before the short ones.
        "bash" if just(&["-i", "-l", "--login"]) => {
            let login = rest.split_whitespace().any(|word| word != "-i");
            match file(if login { "bash/profile" } else { "bash/bashrc" }) {
                Some(rc) if rest.contains("-i") => format!("{head} --rcfile {rc} -i"),
                Some(rc) => format!("{head} --rcfile {rc}"),
                None => line.to_string(),
            }
        }
        "zsh" if cfg!(unix) && just(&["-i", "-l", "--login"]) => match file("zsh") {
            Some(dir) => {
                let theirs = zdotdir.map(|dir| format!(" {}", quote(&format!("BEACON_ZDOTDIR={dir}")))).unwrap_or_default();
                format!("env ZDOTDIR={dir}{theirs} {}", line.trim())
            }
            None => line.to_string(),
        },
        "nu" if just(&["-i", "--interactive", "-l", "--login"]) => format!("{} --execute {}", line.trim(), quote(NU)),
        "fish" if cfg!(unix) && files.is_some() && just(&["-i", "--interactive", "-l", "--login"]) => format!("{} -C {}", line.trim(), quote(FISH)),
        _ => line.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_shells_are_asked_to_report_their_directory() {
        assert!(integrate("pwsh.exe").starts_with("pwsh.exe -NoExit -Command \"$global:__beacon_prompt="));
        assert!(integrate("pwsh.exe -NoLogo").starts_with("pwsh.exe -NoLogo -NoExit -Command \""));
        assert!(integrate(r#""C:\Program Files\PowerShell\7\pwsh.exe" -NoLogo"#).contains("pwsh.exe\" -NoLogo -NoExit -Command"));
        assert!(integrate("PowerShell").ends_with('"'));
        assert_eq!(integrate("cmd.exe"), "cmd.exe /k prompt $E]133;A;redraw=0$E\\$E]7;file://localhost/$P$E\\$P$G$E]133;B$E\\");
        assert_eq!(integrate(r"C:\Windows\System32\cmd.exe /d"), r"C:\Windows\System32\cmd.exe /d /k prompt $E]133;A;redraw=0$E\$E]7;file://localhost/$P$E\$P$G$E]133;B$E\");
        assert_eq!(integrate("nu"), format!("nu --execute \"{NU}\""));
        assert_eq!(integrate(r#""C:\Program Files\nu\bin\nu.exe" -l"#), format!(r#""C:\Program Files\nu\bin\nu.exe" -l --execute "{NU}""#));
        assert!(POWERSHELL.contains("]133;A"), "it marks its prompts");
        assert!(!POWERSHELL.contains('"'), "it sits inside double quotes");
    }

    #[test]
    fn unix_shells_are_asked_to_report_their_directory() {
        // The files' paths are joined the system's way, so the lines read
        // as below only where that way is a slash.
        if cfg!(unix) {
            let on = |line: &str| integrate_with(line, Some(Path::new("/data/beacon")), None);
            assert_eq!(on("bash"), "bash --rcfile /data/beacon/bash/bashrc");
            assert_eq!(on("/usr/bin/bash -i"), "/usr/bin/bash --rcfile /data/beacon/bash/bashrc -i");
            assert_eq!(on("bash -l"), "bash --rcfile /data/beacon/bash/profile");
            assert_eq!(on("bash --login -i"), "bash --rcfile /data/beacon/bash/profile -i");
            assert_eq!(on("zsh"), "env ZDOTDIR=/data/beacon/zsh zsh");
            assert_eq!(on("/bin/zsh -l"), "env ZDOTDIR=/data/beacon/zsh /bin/zsh -l");
            assert_eq!(on("fish --login"), format!("fish --login -C {}", quote(FISH)));
            assert_eq!(integrate_with("zsh", Some(Path::new("/my data")), Some("/home/me/.config/zsh")), r#"env ZDOTDIR="/my data/zsh" BEACON_ZDOTDIR=/home/me/.config/zsh zsh"#);
            assert_eq!(integrate_with(r#""/opt/my tools/bash""#, Some(Path::new("/my data")), None), r#""/opt/my tools/bash" --rcfile "/my data/bash/bashrc""#);
        }
        // Bash alone on Windows, where Git and MSYS2 bring it.
        if cfg!(windows) {
            let on = |line: &str| integrate_with(line, Some(Path::new(r"C:\Users\me\AppData\Local\Beacon\shell-integration")), None);
            assert_eq!(on(r#""C:\Program Files\Git\bin\bash.exe" --login -i"#), r#""C:\Program Files\Git\bin\bash.exe" --rcfile C:/Users/me/AppData/Local/Beacon/shell-integration/bash/profile -i"#);
            assert_eq!(on("bash.exe"), "bash.exe --rcfile C:/Users/me/AppData/Local/Beacon/shell-integration/bash/bashrc");
            assert_eq!((on("zsh"), on("fish")), ("zsh".to_string(), "fish".to_string()));
        }
        // Not where there is nowhere to keep the files.
        for line in ["bash", "zsh", "fish"] {
            assert_eq!(integrate_with(line, None, None), line);
        }
    }

    #[test]
    fn words_are_quoted_for_a_unix_command_line() {
        assert_eq!(quote("/home/me/.local/share/beacon"), "/home/me/.local/share/beacon");
        assert_eq!(quote("a b"), "\"a b\"");
        assert_eq!(quote(r#"it's a "\e""#), r#""it's a \"\\e\"""#);
        assert_eq!(quote(""), "\"\"");
    }

    #[test]
    fn startup_files_are_written_once() {
        let dir = std::env::temp_dir().join(format!("beacon-integration-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        install(&dir).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("bash/bashrc")).unwrap(), format!("{BASH_RC}{BASH}"));
        assert!(std::fs::read_to_string(dir.join("bash/profile")).unwrap().starts_with(BASH_LOGIN));
        std::fs::write(dir.join("zsh/.zshenv"), "changed").unwrap();
        install(&dir).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("zsh/.zshenv")).unwrap(), ZSH);
        assert_eq!(std::fs::read_dir(dir.join("zsh")).unwrap().count(), 1, "nothing is left beside it");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_command_line_that_says_what_to_run_is_left_alone() {
        for line in ["pwsh.exe -Command Get-Date", "pwsh -File build.ps1", "powershell -NoExit -c ls", "cmd.exe /d /q /k prompt $G", "cmd /c dir", "wsl.exe -d Ubuntu", "claude", "nu -c ls", "nu script.nu", "nu -e date", ""] {
            assert_eq!(integrate(line), line);
        }
        for line in ["bash --norc", "bash -c ls", "bash build.sh", "zsh -f", "zsh -c ls", "fish -c ls", "fish -N", "fish -C date", "sh", "dash"] {
            assert_eq!(integrate_with(line, Some(Path::new("/data/beacon")), None), line);
        }
    }
}
