//! platform/terminal/node/terminalEnvironment.ts `getShellIntegrationInjection`: the arguments and environment
//! that make bash, zsh, fish and pwsh (PowerShell and Git Bash on Windows) load the shell integration scripts.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) const SCRIPTS_DIR: &str = "src/vs/workbench/contrib/terminal/common/scripts";

/// What to change in the launch, as `IShellIntegrationConfigInjection`.
#[derive(Debug, PartialEq)]
pub struct Injection {
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    /// Files to copy before the spawn (`filesToCopy`): the zsh dotfiles into `ZDOTDIR`.
    pub files_to_copy: Vec<(PathBuf, PathBuf)>,
}

/// `None` where upstream answers `IShellIntegrationInjectionFailure`. `path_prefix` is the PATH the extensions
/// prepend (`addEnvMixinPathPrefix`), `zdotdir` the temp folder for zsh and `user_zdotdir` the user's own.
pub fn injection(executable: &Path, args: &[String], nonce: &str, scripts: &Path, path_prefix: &str, zdotdir: &Path, user_zdotdir: &str) -> Option<Injection> {
    let shell = executable.file_name()?.to_string_lossy().into_owned();
    let mut env = HashMap::from([("VSCODE_INJECTION".to_owned(), "1".to_owned())]);
    if !nonce.is_empty() {
        env.insert("VSCODE_NONCE".into(), nonce.into());
    }
    let add_path_prefix = |env: &mut HashMap<String, String>| {
        if !path_prefix.is_empty() {
            env.insert("VSCODE_PATH_PREFIX".into(), path_prefix.into());
        }
    };
    let scripts = scripts.to_string_lossy();
    let stable = ("VSCODE_STABLE".to_owned(), if crate::product::is_stable() { "1" } else { "0" }.to_owned());
    // Windows: only PowerShell and Git Bash, by the lowercased file name.
    if cfg!(windows) {
        let new_args = match shell.to_lowercase().as_str() {
            "pwsh.exe" | "powershell.exe" => {
                let command = format!("try {{ . \"{scripts}\\shellIntegration.ps1\" }} catch {{}}");
                if args.is_empty() || are_pwsh_implied_args(args) {
                    vec!["-noexit".into(), "-command".into(), command]
                } else if are_pwsh_login_args(args) {
                    vec!["-l".into(), "-noexit".into(), "-command".into(), command]
                } else {
                    return None;
                }
            }
            "bash.exe" => {
                if !args.is_empty() {
                    if !are_login_args(args) {
                        return None;
                    }
                    env.insert("VSCODE_SHELL_LOGIN".into(), "1".into());
                    add_path_prefix(&mut env);
                }
                vec!["--init-file".into(), format!("{scripts}/shellIntegration-bash.sh")]
            }
            _ => return None,
        };
        env.extend([stable]);
        return Some(Injection { args: new_args, env, files_to_copy: Vec::new() });
    }
    let mut files_to_copy = Vec::new();
    let new_args = match shell.as_str() {
        "bash" => {
            if !args.is_empty() {
                if !are_login_args(args) {
                    return None;
                }
                env.insert("VSCODE_SHELL_LOGIN".into(), "1".into());
                add_path_prefix(&mut env);
            }
            env.extend([stable]);
            vec!["--init-file".into(), format!("{scripts}/shellIntegration-bash.sh")]
        }
        "fish" => {
            let source = format!("source \"{scripts}/shellIntegration.fish\"");
            let new_args = if args.is_empty() {
                vec!["--init-command".into(), source]
            } else if are_login_args(args) {
                vec!["-l".into(), "--init-command".into(), source]
            } else {
                return None;
            };
            // On fish, '$fish_user_paths' is always prepended to the PATH, for both login and non-login shells.
            add_path_prefix(&mut env);
            new_args
        }
        "pwsh" => {
            let new_args = if args.is_empty() || are_pwsh_implied_args(args) {
                vec!["-noexit".into(), "-command".into(), format!(". \"{scripts}/shellIntegration.ps1\"")]
            } else if are_pwsh_login_args(args) {
                vec!["-l".into(), "-noexit".into(), "-command".into(), format!(". \"{scripts}/shellIntegration.ps1\"")]
            } else {
                return None;
            };
            env.extend([stable]);
            new_args
        }
        "zsh" => {
            let new_args = if args.is_empty() {
                vec!["-i".into()]
            } else if are_login_args(args) {
                add_path_prefix(&mut env);
                vec!["-il".into()]
            } else {
                return None;
            };
            env.insert("ZDOTDIR".into(), zdotdir.to_string_lossy().into_owned());
            env.insert("USER_ZDOTDIR".into(), user_zdotdir.into());
            for (source, dest) in [("shellIntegration-rc.zsh", ".zshrc"), ("shellIntegration-profile.zsh", ".zprofile"), ("shellIntegration-env.zsh", ".zshenv"), ("shellIntegration-login.zsh", ".zlogin")] {
                files_to_copy.push((Path::new(scripts.as_ref()).join(source), zdotdir.join(dest)));
            }
            new_args
        }
        _ => return None,
    };
    Some(Injection { args: new_args, env, files_to_copy })
}

/// terminalProcess.ts: `${tmpdir}/${username}-${applicationName}-zsh`. The path is absolute, as zsh starts in the
/// terminal's folder and `temp` is relative with a relative `VSCODE_PORTABLE`, and has its links resolved.
pub fn zsh_folder(temp: &Path, user: &str) -> PathBuf {
    let temp = std::fs::canonicalize(temp).or_else(|_| std::path::absolute(temp)).unwrap_or_else(|_| temp.to_path_buf());
    temp.join(format!("{user}-rscode-zsh"))
}

/// terminalEnvironment.ts `getShellIntegrationInjection`: the zsh folder is private to the user, so nobody
/// else can put dotfiles in it. Refused when another user owns it or can replace a folder on the way to it.
pub fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    // `ZDOTDIR` is passed on as text.
    if dir.to_str().is_none() {
        return Err(std::io::Error::other("the path is not valid UTF-8"));
    }
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        // SAFETY: geteuid takes no arguments, touches no memory of ours and cannot fail.
        make_private(dir, unsafe { libc::geteuid() })?;
    }
    Ok(())
}

#[cfg(unix)]
fn make_private(dir: &Path, user: u32) -> std::io::Result<()> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
    for parent in dir.ancestors().skip(1) {
        let metadata = std::fs::metadata(parent)?;
        if others_can_replace_in(metadata.mode(), metadata.uid(), metadata.gid(), user) {
            return Err(std::io::Error::other(format!("another user can replace the folders in {}", parent.display())));
        }
    }
    // The owner is checked and the mode set on the opened folder: a link is refused, also one put there in between.
    let folder = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY).open(dir)?;
    // Setting the mode of another user's folder fails, except for root.
    if folder.metadata()?.uid() != user {
        return Err(std::io::Error::other("it belongs to another user"));
    }
    folder.set_permissions(std::fs::Permissions::from_mode(0o1700))
}

/// Whether someone other than `user` and root can replace an entry of a folder: its owner always can, and whoever
/// can write to it can without the sticky bit, which `/tmp` has. A group with the user's own number is the private
/// one many Linux systems give each user, and make the user's folders writable by.
#[cfg(unix)]
fn others_can_replace_in(mode: u32, owner: u32, group: u32, user: u32) -> bool {
    let written_by_others = if group == 0 || group == user { 0o002 } else { 0o022 };
    owner != 0 && owner != user || mode & 0o1000 == 0 && mode & written_by_others != 0
}

/// Copies a dotfile beside `dest` and renames it into place: a link at `dest` is replaced, not written through,
/// a read-only `dest` is no obstacle, and a zsh that is starting never finds the file missing. A compiled `.zwc` of
/// `dest` is removed, as zsh runs that one when it is newer.
pub fn replace_file(source: &Path, dest: &Path) -> std::io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let staged = dest.with_extension(format!("{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    let compiled = PathBuf::from(format!("{}.zwc", dest.display()));
    for stale in [&staged, &compiled] {
        if let Err(error) = std::fs::remove_file(stale)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(error);
        }
    }
    std::fs::copy(source, &staged).and_then(|_| std::fs::rename(&staged, dest)).inspect_err(|_| {
        _ = std::fs::remove_file(&staged);
    })
}

/// `areZshBashFishLoginArgs`: `--login` or `-l`, interactive flags aside.
fn are_login_args(args: &[String]) -> bool {
    let rest: Vec<&String> = args.iter().filter(|arg| !["-i", "--interactive"].contains(&arg.to_lowercase().as_str())).collect();
    rest.len() == 1 && ["--login", "-l"].contains(&rest[0].to_lowercase().as_str())
}

fn are_pwsh_login_args(args: &[String]) -> bool {
    let login = |arg: &String| ["-login", "-l"].contains(&arg.to_lowercase().as_str());
    let implied = |arg: &String| ["-nol", "-nologo"].contains(&arg.to_lowercase().as_str());
    match args {
        [arg] => login(arg),
        [a, b] => (login(a) || login(b)) && (implied(a) || implied(b)),
        _ => false,
    }
}

fn are_pwsh_implied_args(args: &[String]) -> bool {
    args.is_empty() || args.len() == 1 && ["-nol", "-nologo"].contains(&args[0].to_lowercase().as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn inject(executable: &str, args: &[&str]) -> Option<Injection> {
        let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
        injection(Path::new(executable), &args, "n", Path::new("/scripts"), "/prefix:", Path::new("/tmp/z"), "/home")
    }

    /// terminalEnvironment.test.ts `getShellIntegrationInjection` cases for bash and zsh on macOS.
    #[cfg(unix)]
    #[test]
    fn bash_gets_the_init_file_and_a_login_flag() {
        let plain = inject("/bin/bash", &[]).unwrap();
        assert_eq!(plain.args, ["--init-file", "/scripts/shellIntegration-bash.sh"]);
        assert_eq!(plain.env.get("VSCODE_SHELL_LOGIN"), None);
        assert_eq!(plain.env["VSCODE_NONCE"], "n");
        let login = inject("/bin/bash", &["-l"]).unwrap();
        assert_eq!(login.args, plain.args);
        assert_eq!(login.env["VSCODE_SHELL_LOGIN"], "1");
        assert_eq!(login.env["VSCODE_PATH_PREFIX"], "/prefix:");
        assert_eq!(inject("/bin/bash", &["-c", "echo"]), None);
        assert_eq!(inject("/bin/csh", &[]), None);
    }

    #[cfg(unix)]
    #[test]
    fn the_zsh_folder_is_private_to_its_user() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("rscode-zdotdir-{}", std::process::id()));
        let dir = root.join("zsh");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        std::os::unix::fs::symlink(&dir, root.join("link")).unwrap();
        assert!(create_private_dir(&root.join("link")).is_err());
        assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o7777, 0o777);
        create_private_dir(&dir).unwrap();
        assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o7777, 0o1700);
        std::fs::write(root.join("file"), "").unwrap();
        assert!(create_private_dir(&root.join("file/zsh")).is_err());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_zsh_folder_of_a_relative_temp_folder_is_absolute() {
        let expected = std::fs::canonicalize("src").unwrap().join("me-rscode-zsh");
        assert!(expected.is_absolute());
        assert_eq!(zsh_folder(Path::new("src"), "me"), expected);
    }

    #[cfg(unix)]
    #[test]
    fn the_zsh_folder_is_refused_where_every_user_can_replace_it() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("rscode-zsh-parent-{}", std::process::id()));
        let dir = root.join("tmp/zsh");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(root.join("tmp"), std::fs::Permissions::from_mode(0o755)).unwrap();
        for (mode, accepted) in [(0o777, false), (0o1777, true), (0o755, true)] {
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(mode)).unwrap();
            assert_eq!(create_private_dir(&dir).is_ok(), accepted, "{mode:o}");
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn the_zsh_folder_is_refused_to_another_user() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        for (mode, owner, replaceable) in [(0o755, 0, false), (0o1777, 0, false), (0o777, 0, true), (0o700, 501, false), (0o777, 501, true), (0o755, 502, true), (0o1777, 502, true)] {
            assert_eq!(others_can_replace_in(mode, owner, owner, 501), replaceable, "{mode:o} of {owner}");
        }
        for (mode, group, replaceable) in [(0o770, 20, true), (0o1770, 20, false), (0o750, 20, false), (0o770, 501, false), (0o770, 0, false)] {
            for owner in [0, 501] {
                assert_eq!(others_can_replace_in(mode, owner, group, 501), replaceable, "{mode:o} of {owner} and group {group}");
            }
        }
        assert!(others_can_replace_in(0o1777, 502, 502, 0), "root is not safe in another user's folder");
        let dir = std::env::temp_dir().join(format!("rscode-zsh-owner-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let owner = std::fs::metadata(&dir).unwrap().uid();
        assert!(make_private(&dir, owner + 1).is_err());
        assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o7777, 0o755);
        make_private(&dir, owner).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_zsh_folder_that_is_not_utf_8_is_refused() {
        use std::os::unix::ffi::OsStrExt;
        let name = format!("rscode-zsh-bytes-{}-", std::process::id());
        let dir = std::env::temp_dir().join(std::ffi::OsStr::from_bytes(&[name.as_bytes(), b"\xff"].concat()));
        assert!(create_private_dir(&dir).is_err());
        assert!(!dir.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_zsh_dotfile_replaces_a_link_and_a_read_only_file() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("rscode-dotfile-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let (source, other, dest) = (root.join("source"), root.join("other"), root.join(".zshrc"));
        std::fs::write(&source, "script").unwrap();
        std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o444)).unwrap();
        std::fs::write(&other, "mine").unwrap();
        std::os::unix::fs::symlink(&other, &dest).unwrap();
        std::fs::write(root.join(".zshrc.zwc"), "compiled").unwrap();
        for _ in 0..2 {
            replace_file(&source, &dest).unwrap();
            assert!(std::fs::symlink_metadata(&dest).unwrap().is_file());
            assert_eq!(std::fs::read_to_string(&dest).unwrap(), "script");
        }
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "mine");
        assert!(replace_file(&root.join("missing"), &dest).is_err());
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 3, "no staged or compiled copy is left behind");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn zsh_moves_its_dotfiles_into_zdotdir() {
        let login = inject("/bin/zsh", &["-l"]).unwrap();
        assert_eq!(login.args, ["-il"]);
        assert_eq!(login.env["ZDOTDIR"], "/tmp/z");
        assert_eq!(login.env["USER_ZDOTDIR"], "/home");
        assert_eq!(login.files_to_copy[0], (PathBuf::from("/scripts/shellIntegration-rc.zsh"), PathBuf::from("/tmp/z/.zshrc")));
        assert_eq!(inject("/bin/zsh", &[]).unwrap().args, ["-i"]);
        assert_eq!(inject("/bin/zsh", &["-i"]), None, "upstream only keeps its own argument arrays, by identity");
    }

    #[cfg(unix)]
    #[test]
    fn only_a_stable_build_tells_the_scripts_it_is_stable() {
        for (quality, stable) in [(Some("stable"), "1"), (Some("insider"), "0"), (None, "0")] {
            let _quality = crate::product::test_quality::set(quality);
            assert_eq!(inject("/bin/bash", &[]).unwrap().env["VSCODE_STABLE"], stable, "{quality:?}");
        }
    }

    /// terminalEnvironment.ts on Windows: PowerShell gets the script under `try`, Git Bash its init file, others none.
    #[cfg(windows)]
    #[test]
    fn windows_injects_powershell_and_git_bash() {
        let inject = |executable: &str, args: &[&str]| {
            let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
            injection(Path::new(executable), &args, "n", Path::new(r"C:\scripts"), "", Path::new(r"C:\z"), "")
        };
        let pwsh = inject(r"C:\Program Files\PowerShell\7\pwsh.exe", &[]).unwrap();
        assert_eq!(pwsh.args, ["-noexit", "-command", r#"try { . "C:\scripts\shellIntegration.ps1" } catch {}"#]);
        assert_eq!(inject(r"C:\Windows\System32\WindowsPowerShell\v1.0\PowerShell.exe", &["-l", "-nologo"]).unwrap().args[0], "-l");
        assert_eq!(inject(r"C:\Program Files\Git\bin\bash.exe", &["--login", "-i"]).unwrap().args, ["--init-file", r"C:\scripts/shellIntegration-bash.sh"]);
        assert_eq!(inject(r"C:\Windows\System32\cmd.exe", &[]), None);
    }
}
